//! `RTCPeerConnection` in a page, with the real engine on loopback. The
//! `fixtures/rtc` scripts ran in Chrome 159 too; its answers are recorded
//! next to them.

mod support;

use std::sync::{Arc, Once};
use std::time::Duration;

use lumen_common::net::{Fetcher, Request, Response};
use lumen_common::permissions::{Answer, PermissionStore};
use lumen_common::script::ScriptService;
use lumen_script::ScriptEngine;
use support::*;

#[derive(Default)]
struct WithRtc(lumen_rtc::Rtc);

impl Fetcher for WithRtc {
    fn fetch(&self, _: &Request) -> lumen_common::Result<Response> {
        Err(lumen_common::Error::Network("not used".to_owned()))
    }

    fn rtc(&self) -> Option<&dyn lumen_common::rtc::RtcService> {
        Some(&self.0)
    }
}

fn page() -> Fixture {
    static ONCE: Once = Once::new();
    // SAFETY: runs before any connection (and its threads) exists.
    ONCE.call_once(|| unsafe { std::env::set_var("LUMEN_RTC_LOOPBACK", "1") });
    page_with(&ScriptEngine::new())
}

fn page_with(engine: &ScriptEngine) -> Fixture {
    let mut f = fixture_with(engine, doc(), lumen_common::fakes::MapFetcher::new());
    f.services.fetcher = Arc::new(WithRtc::default());
    f.ctx = engine.create_context(f.host.clone(), &f.services);
    f
}

/// The JSON of what the promise `js` resolves with (long texts are cut: use
/// `out` in the page for those).
fn result(f: &mut Fixture, js: &str) -> String {
    f.run(&format!(
        "globalThis.out = undefined; ({js}).then(v => {{ out = JSON.stringify(v); }}, \
         e => {{ out = 'failed: ' + e + e.stack; }}).then(() => console.log('finished'));"
    ));
    // (Only a hang takes this long.)
    f.pump_until(Duration::from_secs(120), |f| {
        f.host
            .borrow()
            .logs()
            .last()
            .is_some_and(|l| l == "finished")
    });
    assert_eq!(f.errors(), [""; 0]);
    f.eval("String(globalThis.out)")
}

#[test]
fn argument_checks_and_errors_match_chrome() {
    let mut f = page();
    result(&mut f, include_str!("fixtures/rtc/api.js").trim());
    let chrome = include_str!("fixtures/rtc/api_chrome.json");
    // What stays different: the engine's word for a missing `new`, random
    // values, RSA certificates, two newer members of the configuration, and answers of a Chrome connection that an
    // earlier step of the script had broken for good.
    let different = [
        "noNew",
        "cert",
        "certcfg",
        "certrsa",
        "empty",
        "sld2",
        "srdanswer",
        "srdrb",
        "sldrb",
        "aic0",
        "aicu",
        "aicnull",
        "closed7",
        "stats",
        "urls11",
    ];
    f.run(&format!(
        "globalThis.a = JSON.parse(out); globalThis.b = {chrome};"
    ));
    let diff = f.eval(&format!(
        "Object.keys(b).filter(k => !{different:?}.includes(k) && \
         JSON.stringify(a[k]) !== JSON.stringify(b[k])) \
         .map(k => k + ': ' + JSON.stringify(a[k]) + ' for ' + JSON.stringify(b[k])).join('\\n')"
    ));
    assert_eq!(diff, "");
}

#[test]
fn two_connections_run_the_same_events_as_chrome() {
    let mut f = page();
    result(&mut f, include_str!("fixtures/rtc/flow.js").trim());
    let ours = f.eval("JSON.parse(out).join('\\n')");
    let chrome = include_str!("fixtures/rtc/flow_chrome.txt");
    // The events of each object, in order. (When ICE settles depends on the
    // network, and so does what overtakes what between objects.)
    for of in ["a", "b", "a>", "a<", "b>", "b<"] {
        let lines = |log: &str| -> Vec<String> {
            log.lines()
                .filter(|l| l.split(' ').next() == Some(of))
                .filter(|l| !l.contains(" ice ") && !l.contains("gathering"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(lines(&ours), lines(chrome), "{ours}");
    }
    let own = |l: &&str| !l.starts_with(['a', 'b', 'u']) && !l.starts_with("stable");
    for line in chrome.lines().filter(own) {
        assert!(ours.lines().any(|l| l == line), "{line} in {ours}");
    }
}

#[test]
fn transceivers_negotiate_like_chrome() {
    let mut f = page();
    f.services.canvas = f.canvas.clone();
    result(&mut f, include_str!("fixtures/rtc/media.js").trim());
    let ours: String = (0..)
        .map(|i| {
            f.eval(&format!(
                "JSON.parse(out).slice({i} * 20, {i} * 20 + 20).join('\\n')"
            ))
        })
        .take_while(|part| !part.is_empty())
        .map(|part| part + "\n")
        .collect();
    // Left out: a second `removetrack` and a `track` event for the ended
    // track, which only Chrome fires when a transceiver is stopped, and
    // two objects that name codecs or differ in their members' order.
    let skip = |l: &&str| {
        !l.starts_with("= caps")
            && !l.starts_with("= setparams3")
            && !l.contains(" ended ")
            && !l.contains("track video ended")
    };
    let chrome = include_str!("fixtures/rtc/media_chrome.txt");
    // (When the first packet unmutes a track is up to the network.)
    let lines = |log: &str| -> Vec<String> {
        let muted = |l: &str| {
            ["live", "ended"].iter().fold(l.to_owned(), |l, state| {
                l.replace(&format!("/true/{state}/"), &format!("/_/{state}/"))
                    .replace(&format!("/false/{state}/"), &format!("/_/{state}/"))
            })
        };
        log.lines().filter(skip).map(muted).collect()
    };
    let (a, b) = (lines(&ours), lines(chrome));
    for (i, line) in a.iter().enumerate() {
        assert_eq!(Some(line), b.get(i), "{ours}");
    }
    assert_eq!(a.len(), b.len(), "{ours}");
}

#[test]
fn colliding_offers_settle_with_the_perfect_negotiation_pattern() {
    let mut f = page();
    let got = result(
        &mut f,
        "(async () => {
           const pcs = [new RTCPeerConnection(), new RTCPeerConnection()], got = [], wait = [];
           pcs.forEach((pc, i) => {
             const other = () => pcs[1 - i], polite = i === 0;
             let making = false, ignore = false;
             pc.onnegotiationneeded = async () => {
               making = true;
               await pc.setLocalDescription();
               making = false;
               other().signal({ description: pc.localDescription });
             };
             pc.onicecandidate = ({ candidate }) => other().signal({ candidate });
             pc.signal = async ({ description, candidate }) => {
               if (description) {
                 ignore = !polite && description.type === 'offer' && (making || pc.signalingState !== 'stable');
                 if (ignore) return;
                 await pc.setRemoteDescription(description);
                 if (description.type === 'offer') {
                   await pc.setLocalDescription();
                   other().signal({ description: pc.localDescription });
                 }
               } else { try { await pc.addIceCandidate(candidate); } catch (e) { if (!ignore) got.push('error ' + e.message); } }
             };
             wait.push(new Promise(done => { pc.ondatachannel = e => { e.channel.onmessage = m => { got.push(i + m.data); done(); }; }; }));
             const c = pc.createDataChannel('x');
             c.onopen = () => c.send('from ' + i);
           });
           await Promise.all(wait);
           return got.sort();
         })()",
    );
    assert_eq!(got, r#"["0from 1","1from 0"]"#);
}

#[test]
fn addresses_show_only_with_capture_permission() {
    let gather = "(async () => {
        const pc = new RTCPeerConnection(); pc.createDataChannel('');
        const seen = [];
        const done = new Promise(r => { pc.onicecandidate = e => e.candidate ? seen.push(e.candidate.address) : r(); });
        await pc.setLocalDescription(); await done;
        const own = pc.localDescription.sdp.includes(' 127.0.0.1 ') || JSON.stringify([...(await pc.getStats()).values()]).includes('127.0.0.1');
        pc.close();
        return [seen.map(a => a.replace(/^[0-9a-f]{8}-[0-9a-f-]{27}\\.local$/, 'NAME')), own];
      })()";
    let mut f = page();
    assert_eq!(result(&mut f, gather), r#"[["NAME"],false]"#);

    let store = PermissionStore::in_memory();
    let mut f = page_with(&ScriptEngine::new().with_permissions(Arc::clone(&store)));
    store.answer(
        "https://example.com",
        &[lumen_common::permissions::PermissionName::Microphone],
        Answer::Allow,
        0,
    );
    assert_eq!(result(&mut f, gather), r#"[["127.0.0.1"],true]"#);
}

#[test]
fn a_connection_without_a_transport_is_collected() {
    let mut f = page();
    f.run(
        "globalThis.refs = []; \
         for (let i = 0; i < 600; i++) { try { refs.push(new WeakRef(new RTCPeerConnection())); } catch (e) { refs.push(e); break; } }",
    );
    // Chrome's limit, unless the garbage collector was faster.
    let last = f.eval("refs.at(-1) instanceof DOMException ? refs.at(-1).name : 'fine'");
    assert!(last == "UnknownError" || last == "fine", "{last}");
}

/// `jitterBufferTarget` with the range and messages of Chrome.
#[test]
fn a_receiver_takes_a_jitter_buffer_target() {
    let mut f = page();
    let what = "Failed to set the 'jitterBufferTarget' property on 'RTCRtpReceiver': ";
    let got = f.eval(
        "(r => [r.jitterBufferTarget, ...[5, 4000, 4001, -1, NaN, '7', 1.5, null].map(v => { try { r.jitterBufferTarget = v; return r.jitterBufferTarget; } catch (e) { return e.name + ' ' + e.message; } })].map(String).join('|'))\
         (new RTCPeerConnection().addTransceiver('video').receiver)",
    );
    let range =
        format!("RangeError {what}jitterBufferTarget is out of expected range 0 to 4000 ms");
    let nan = format!("TypeError {what}The provided double value is non-finite.");
    assert_eq!(got, format!("null|5|4000|{range}|{range}|{nan}|7|1.5|null"));
}
