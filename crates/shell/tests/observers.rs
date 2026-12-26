//! Resize and intersection observers tell pages what they tell them in
//! Chromium: `tests/observers/observers.html` writes a line per case, and
//! `chromium.txt` holds those of Chromium 159 at 800x600.
#![cfg(windows)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const TOOLBARS: u32 = 76;

struct Browser {
    child: Child,
    lines: std::sync::mpsc::Receiver<String>,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Browser {
    fn open(url: &str, profile: &std::path::Path) -> Browser {
        let mut child = Command::new(env!("CARGO_BIN_EXE_lumen"))
            .args(["--headless", &format!("--size=800x{}", 600 + TOOLBARS), url])
            .env("LUMEN_AUTOMATION", "1")
            .env("LUMEN_AUDIO_NULL", "1")
            .env("APPDATA", profile)
            .env("LOCALAPPDATA", profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the browser starts");
        let log = BufReader::new(child.stderr.take().expect("piped"));
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in log.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Browser { child, lines }
    }

    /// What the page says `script`, which gives a string, comes to.
    fn eval(&mut self, script: &str) -> Option<String> {
        let input = self.child.stdin.as_mut().expect("piped");
        writeln!(input, "eval {script}").expect("the browser runs");
        let end = Instant::now() + Duration::from_secs(20);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let line = self.lines.recv_timeout(left).ok()?;
            if let Some(answer) = line.strip_prefix("lumen-eval:") {
                return Some(answer.trim().trim_matches('"').to_owned());
            }
        }
        None
    }
}

/// Serve the files of `root`.
fn serve(root: PathBuf) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("bound").port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = vec![0; 8192];
            let n = stream.read(&mut request).unwrap_or(0);
            let head = String::from_utf8_lossy(&request[..n]);
            let path = head.split(' ').nth(1).unwrap_or("/");
            let name = path.split('?').next().unwrap_or("").trim_start_matches('/');
            let file = std::fs::read(root.join(name)).ok();
            let status = if file.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = file.unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(&body);
        }
    });
    port
}

#[test]
fn observers_report_as_in_chromium() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/observers");
    let wanted = std::fs::read_to_string(root.join("chromium.txt")).expect("the answers");
    let profile = std::env::temp_dir().join(format!("lumen-observers-{}", std::process::id()));
    std::fs::create_dir_all(&profile).expect("a profile");
    let port = serve(root);
    let url = format!("http://127.0.0.1:{port}/observers.html");
    let mut browser = Browser::open(&url, &profile);
    let end = Instant::now() + Duration::from_secs(150);
    loop {
        let title = browser.eval("document.title").unwrap_or_default();
        if title.starts_with("done") {
            break;
        }
        assert!(Instant::now() < end, "still at {title:?}");
        std::thread::sleep(Duration::from_millis(300));
    }
    assert_eq!(
        browser.eval("innerWidth + ' ' + innerHeight").as_deref(),
        Some("800 600")
    );
    let count: usize = browser
        .eval("'' + lines.length")
        .expect("an answer")
        .parse()
        .expect("a number");
    let name = |line: &str| line.split(':').next().unwrap_or("").to_owned();
    let wanted: HashMap<String, &str> = wanted.lines().map(|l| (name(l), l)).collect();
    assert_eq!(count, wanted.len());
    let mut wrong = Vec::new();
    for i in 0..count {
        // (As the characters' numbers: nothing to unescape.)
        let codes = browser
            .eval(&format!(
                "[...lines[{i}]].map(c => c.codePointAt(0)).join(' ')"
            ))
            .expect("a line");
        let line: String = codes
            .split(' ')
            .filter_map(|c| char::from_u32(c.parse().ok()?))
            .collect();
        if wanted.get(&name(&line)) != Some(&&*line) {
            wrong.push(format!(
                "{line}\n  Chromium: {:?}",
                wanted.get(&name(&line))
            ));
        }
    }
    // A root sees the targets in its shadow tree.
    browser.eval(
        "(() => { const host = document.body.appendChild(document.createElement('div')); \
         host.style.cssText = 'width:50px;height:50px;overflow:auto'; \
         const t = host.attachShadow({ mode: 'open' }).appendChild(document.createElement('div')); \
         t.textContent = 'x'; \
         new IntersectionObserver(l => { document.title = 'within ' + l[0].isIntersecting; }, { root: host }).observe(t); return 'ok'; })()",
    );
    let end = Instant::now() + Duration::from_secs(20);
    let within = loop {
        let title = browser.eval("document.title").unwrap_or_default();
        if title.starts_with("within") || Instant::now() > end {
            break title;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    drop(browser);
    let _ = std::fs::remove_dir_all(&profile);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert_eq!(within, "within true");
}
