//! Proxy setup scripts (PAC). One runs on a thread and in a QuickJS runtime of
//! its own, with nothing of a page or the browser in it: only what the
//! language has and the functions such scripts know, which can look up host
//! names.

use std::cell::Cell;
use std::net::{IpAddr, UdpSocket};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::dns;
use lumen_common::proxy_script::ProxyScript;
use rquickjs::allocator::RustAllocator;
use rquickjs::{Context, Function, Persistent, Runtime};

/// Longest time for one answer, looking up names included.
const LIMIT: Duration = Duration::from_secs(5);
const MEMORY: usize = 32 << 20;
const STACK: usize = 512 << 10;

/// What scripts may call (`N`: the names we look up).
const HELPERS: &str = r#"(N => {
  const ip = s => { const m = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(s); if (!m) return null;
    const p = m.slice(1).map(Number); return p.some(n => n > 255) ? null : ((p[0] << 24) | (p[1] << 16) | (p[2] << 8) | p[3]) >>> 0; };
  const DAYS = ['SUN', 'MON', 'TUE', 'WED', 'THU', 'FRI', 'SAT'];
  const MONTHS = ['JAN', 'FEB', 'MAR', 'APR', 'MAY', 'JUN', 'JUL', 'AUG', 'SEP', 'OCT', 'NOV', 'DEC'];
  // (The last argument may be 'GMT'.)
  const clock = args => { const gmt = args[args.length - 1] === 'GMT'; if (gmt) args.pop(); const d = new Date();
    return gmt ? [d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(), d.getUTCDay(), d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds()]
      : [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds()]; };
  const between = (a, x, b) => a <= b ? a <= x && x <= b : x >= a || x <= b;
  const fns = {
    isPlainHostName: host => !/[.:]/.test(host),
    dnsDomainIs: (host, domain) => { host = String(host).toLowerCase(); domain = String(domain).toLowerCase(); return host.endsWith(domain); },
    localHostOrDomainIs: (host, full) => host === full || (!host.includes('.') && full.startsWith(host + '.')),
    isResolvable: host => N.resolve(String(host)) !== null,
    dnsResolve: host => N.resolve(String(host)),
    myIpAddress: () => N.own(),
    dnsDomainLevels: host => String(host).split('.').length - 1,
    convert_addr: s => (ip(String(s)) ?? 0) | 0,
    isInNet: (host, net, mask) => { const a = ip(String(host)) ?? ip(N.resolve(String(host)) ?? ''), b = ip(String(net)), m = ip(String(mask));
      return a !== null && b !== null && m !== null && (a & m) === (b & m); },
    shExpMatch: (s, pattern) => new RegExp('^' + String(pattern).replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*').replace(/\?/g, '.') + '$').test(String(s)),
    weekdayRange: (...args) => { const day = clock(args)[3], a = DAYS.indexOf(args[0]), b = args.length > 1 ? DAYS.indexOf(args[1]) : a;
      return a >= 0 && b >= 0 && between(a, day, b); },
    dateRange: (...args) => { const now = clock(args), half = args.length / 2;
      const read = list => { const o = {}; for (const v of list) { if (typeof v === 'string') o.m = MONTHS.indexOf(v); else if (v > 31) o.y = v; else o.d = v; } return o; };
      const key = (o, like) => ('y' in like ? (o.y ?? 0) * 10000 : 0) + ('m' in like ? (o.m ?? 0) * 100 : 0) + ('d' in like ? o.d ?? 0 : 0);
      const today = { y: now[0], m: now[1], d: now[2] };
      if (args.length === 1) { const o = read(args); return key(o, o) === key(today, o); }
      const a = read(args.slice(0, half)), b = read(args.slice(half));
      return between(key(a, a), key(today, a), key(b, a)); },
    timeRange: (...args) => { const [, , , , h, m, s] = clock(args), now = h * 3600 + m * 60 + s, n = args.map(Number);
      if (n.length === 1) return h === n[0];
      if (n.length === 2) return between(n[0] * 3600, now, n[1] * 3600 - (n[1] > n[0] ? 1 : 0));
      if (n.length === 4) return between(n[0] * 3600 + n[1] * 60, now, n[2] * 3600 + n[3] * 60);
      return n.length === 6 && between(n[0] * 3600 + n[1] * 60 + n[2], now, n[3] * 3600 + n[4] * 60 + n[5]); },
    alert: () => {},
  };
  for (const k of Object.keys(fns)) Object.defineProperty(globalThis, k, { value: fns[k], writable: true, configurable: true });
})"#;

type Question = (String, String, Sender<Option<String>>);

struct Pac(Mutex<Sender<Question>>);

impl ProxyScript for Pac {
    fn find(&self, url: &str, host: &str) -> Option<String> {
        let (reply, answer) = channel();
        let asks = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        asks.send((url.to_owned(), host.to_owned(), reply)).ok()?;
        drop(asks);
        answer.recv_timeout(LIMIT * 2).ok()?
    }
}

/// The setup script `source`; `None`: it does not run or has no
/// `FindProxyForURL`.
pub fn proxy_script(source: &str) -> Option<Arc<dyn ProxyScript>> {
    let source = source.to_owned();
    let (asks, questions) = channel();
    let (ready, started) = channel();
    std::thread::Builder::new()
        .name("lumen-proxy-script".to_owned())
        .stack_size(2 << 20)
        .spawn(move || serve(&source, &questions, &ready))
        .ok()?;
    let good = started.recv_timeout(LIMIT * 2).unwrap_or(false);
    good.then(|| Arc::new(Pac(Mutex::new(asks))) as _)
}

fn look_up(host: &str) -> Option<String> {
    let all = dns::resolve(host, 0).ok()?;
    // (IPv4 only: scripts compare it with IPv4 networks.)
    all.iter().find(|a| a.is_ipv4()).map(|a| a.ip().to_string())
}

/// This computer's address towards the internet. (Nothing is sent.)
fn own_address() -> String {
    let own = UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| s.connect("192.0.2.1:9").and_then(|()| s.local_addr()));
    let ip = own.map_or(IpAddr::from([127, 0, 0, 1]), |a| a.ip());
    ip.to_string()
}

fn serve(source: &str, questions: &Receiver<Question>, ready: &Sender<bool>) {
    let Ok(runtime) = Runtime::new_with_alloc(RustAllocator) else {
        return;
    };
    runtime.set_memory_limit(MEMORY);
    runtime.set_max_stack_size(STACK);
    let until = Rc::new(Cell::new(Instant::now() + LIMIT));
    let due = until.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= due.get())));
    let Ok(context) = Context::full(&runtime) else {
        return;
    };
    let find = context.with(|ctx| -> rquickjs::Result<Persistent<Function<'static>>> {
        let names = rquickjs::Object::new(ctx.clone())?;
        names.set(
            "resolve",
            Function::new(ctx.clone(), |host: String| look_up(&host))?,
        )?;
        names.set("own", Function::new(ctx.clone(), own_address)?)?;
        let helpers: Function = ctx.eval(HELPERS)?;
        helpers.call::<_, ()>((names,))?;
        let mut options = rquickjs::context::EvalOptions::default();
        options.strict = false;
        ctx.eval_with_options::<(), _>(source, options)?;
        // (`function` or `const`.)
        let find: Function = ctx.eval("FindProxyForURL")?;
        Ok(Persistent::save(&ctx, find))
    });
    let _ = ready.send(find.is_ok());
    let Ok(find) = find else { return };
    for (url, host, reply) in questions {
        until.set(Instant::now() + LIMIT);
        let answer = context.with(|ctx| {
            let find = find.clone().restore(&ctx).ok()?;
            let answer = find.call::<_, String>((url, host));
            if answer.is_err() {
                let _ = ctx.catch();
            }
            answer.ok()
        });
        let _ = reply.send(answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(body: &str) -> Option<String> {
        let source = format!("function FindProxyForURL(url, host) {{ {body} }}");
        proxy_script(&source)
            .unwrap()
            .find("http://www.a.test/x", "www.a.test")
    }

    #[test]
    fn scripts_know_the_usual_functions_and_nothing_else() {
        for (what, expected) in [
            ("dnsDomainIs(host, '.a.test')", "true"),
            (
                "isPlainHostName(host) + '' + isPlainHostName('intranet')",
                "falsetrue",
            ),
            ("localHostOrDomainIs('www', 'www.a.test')", "true"),
            ("shExpMatch(url, 'http://*.a.test/?')", "true"),
            ("shExpMatch(url, '*.b.test*')", "false"),
            ("isInNet('10.1.2.3', '10.1.0.0', '255.255.0.0')", "true"),
            ("isInNet('10.2.2.3', '10.1.0.0', '255.255.0.0')", "false"),
            ("dnsDomainLevels(host)", "2"),
            ("dnsResolve('127.0.0.1')", "127.0.0.1"),
            ("dnsResolve('nobody.knows.localhost')", "127.0.0.1"),
            (
                "weekdayRange('SUN', 'SAT') && dateRange(1, 31) && dateRange('JAN', 'DEC')",
                "true",
            ),
            ("timeRange(0, 0, 0, 23, 59, 59)", "true"),
            ("dateRange(1970, 1980)", "false"),
            (
                "[typeof fetch, typeof document, typeof WebAssembly, typeof require].join()",
                "undefined,undefined,undefined,undefined",
            ),
        ] {
            assert_eq!(
                find(&format!("return String({what})")).as_deref(),
                Some(expected),
                "{what}"
            );
        }
    }

    #[test]
    fn bad_scripts_have_no_answer_and_end() {
        assert!(proxy_script("let x = 1;").is_none());
        assert!(proxy_script("function (").is_none());
        assert_eq!(find("throw 1"), None);
        let start = Instant::now();
        assert_eq!(find("for (;;);"), None);
        assert!(start.elapsed() < LIMIT * 3);
    }
}
