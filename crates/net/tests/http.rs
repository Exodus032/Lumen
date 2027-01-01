//! Integration tests against an in-process HTTP/1.1 server on 127.0.0.1 (no
//! internet access needed).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use lumen_common::net::LUMEN_USER_AGENT;
use lumen_common::net::{CacheMode, Client, Destination, Fetcher, Initiator, Method, Request};
use lumen_common::net_error::NetCode;
use lumen_common::permissions::{PermissionName, PermissionStore, Setting};
use lumen_common::prefs::EnginePrefs;
use lumen_common::{Error, Url};
use lumen_net::{ACCEPT_LANGUAGE, BODY_LIMIT, NetFetcher};

/// One request as seen by the test server.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

type Handler = dyn Fn(&Seen) -> Vec<u8> + Send + Sync;

struct Server {
    base: String,
    log: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    /// Start a keep-alive capable HTTP/1.1 server; `handler` returns the raw
    /// response bytes for each request.
    fn start(handler: impl Fn(&Seen) -> Vec<u8> + Send + Sync + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let server_log = Arc::clone(&log);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let handler = Arc::clone(&handler);
                let log = Arc::clone(&server_log);
                thread::spawn(move || serve(stream, &*handler, &log));
            }
        });
        Server { base, log }
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&format!("{}{path}", self.base)).unwrap()
    }

    fn hits(&self, path: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == path)
            .count()
    }

    fn last(&self, path: &str) -> Seen {
        self.log
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|s| s.path == path)
            .cloned()
            .unwrap()
    }
}

fn serve(stream: TcpStream, handler: &Handler, log: &Mutex<Vec<Seen>>) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let path = parts.next().unwrap_or_default().to_owned();
        let mut headers = Vec::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        let len = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        let seen = Seen {
            method,
            path,
            headers,
            body,
        };
        log.lock().unwrap().push(seen.clone());
        let response = handler(&seen);
        if writer
            .write_all(&response)
            .and_then(|()| writer.flush())
            .is_err()
        {
            return;
        }
    }
}

/// Raw response with a correct `Content-Length`.
fn reply(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n", body.len()).into_bytes();
    for (k, v) in headers {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(body);
    out
}

fn get(url: Url) -> Request {
    Request::from_browser(url, Destination::Document)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A valid gzip member using one stored (uncompressed) deflate block.
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).unwrap();
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// A valid brotli stream: one uncompressed meta-block plus an empty last one.
fn brotli_uncompressed(data: &[u8]) -> Vec<u8> {
    assert!(!data.is_empty() && data.len() <= 65536);
    // bit 0: WBITS=16, bit 1: ISLAST=0, bits 2-3: MNIBBLES=4, bits 4-19: MLEN-1,
    // bit 20: ISUNCOMPRESSED=1, then pad to a byte boundary.
    let header = (((data.len() - 1) as u32) << 4) | (1 << 20);
    let mut out = header.to_le_bytes()[..3].to_vec();
    out.extend_from_slice(data);
    out.push(0b11); // ISLAST=1, ISLASTEMPTY=1
    out
}

#[test]
fn ok_with_body_and_default_headers() {
    let server = Server::start(|_| {
        reply(
            200,
            &[("Content-Type", "text/html; charset=utf-8")],
            b"<p>hi</p>",
        )
    });
    let fetcher = NetFetcher::new();
    let res = fetcher.fetch(&get(server.url("/hello"))).unwrap();
    assert_eq!(res.status, 200);
    assert!(res.is_success());
    assert_eq!(res.body, b"<p>hi</p>");
    assert_eq!(res.mime_type().as_deref(), Some("text/html"));
    assert_eq!(res.charset(), Some("utf-8"));
    assert_eq!(res.url, server.url("/hello"));

    let seen = server.last("/hello");
    assert_eq!(seen.method, "GET");
    assert_eq!(seen.header("user-agent"), Some(LUMEN_USER_AGENT));
    assert!(seen.header("accept").unwrap().starts_with("text/html"));
    // Akamai bot walls reject requests without it (text.npr.org, microsoft.com).
    assert_eq!(seen.header("accept-language"), Some(ACCEPT_LANGUAGE));
    let encodings = seen.header("accept-encoding").unwrap();
    assert!(
        encodings.contains("gzip") && encodings.contains("br"),
        "{encodings}"
    );

    let css = fetcher
        .fetch(&Request::get(server.url("/s.css"), Destination::Style))
        .unwrap();
    assert_eq!(css.status, 200);
    assert!(
        server
            .last("/s.css")
            .header("accept")
            .unwrap()
            .starts_with("text/css")
    );
    assert_eq!(
        server.last("/s.css").header("accept-language"),
        Some(ACCEPT_LANGUAGE)
    );
}

#[test]
fn not_found_is_ok_response() {
    let server = Server::start(|_| reply(404, &[("Content-Type", "text/plain")], b"nope"));
    let res = NetFetcher::new()
        .fetch(&get(server.url("/missing")))
        .unwrap();
    assert_eq!(res.status, 404);
    assert!(!res.is_success());
    assert_eq!(res.body, b"nope");
}

#[test]
fn redirect_updates_response_url() {
    let server = Server::start(|req| match req.path.as_str() {
        "/old" => reply(301, &[("Location", "/new")], b""),
        "/hop" => reply(302, &[("Location", "/old")], b""),
        _ => reply(200, &[("Content-Type", "text/plain")], b"arrived"),
    });
    let fetcher = NetFetcher::new();
    let res = fetcher.fetch(&get(server.url("/old"))).unwrap();
    assert_eq!(res.status, 200);
    assert_eq!(res.body, b"arrived");
    assert_eq!(res.url, server.url("/new"));

    // Two hops; the request fragment carries over to the final URL.
    let res = fetcher.fetch(&get(server.url("/hop#section"))).unwrap();
    assert_eq!(res.url, server.url("/new#section"));
    assert_eq!(server.hits("/new"), 2);
}

#[test]
fn redirect_loop_is_an_error() {
    let server = Server::start(|_| reply(302, &[("Location", "/loop")], b""));
    let err = NetFetcher::new()
        .fetch(&get(server.url("/loop")))
        .unwrap_err();
    assert!(matches!(err, Error::Network(_)), "{err:?}");
    // The initial request plus at most 10 redirects.
    assert_eq!(server.hits("/loop"), 11);
}

/// A zlib stream (`Content-Encoding: deflate`) with one stored block.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).unwrap();
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

/// A zstd frame (RFC 8878) holding one raw block: magic, a single-segment
/// frame header with a one-byte content size, a last raw block.
fn zstd_raw(data: &[u8]) -> Vec<u8> {
    let len = u8::try_from(data.len()).unwrap();
    let mut out = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, len];
    out.extend_from_slice(&(1 | u32::from(len) << 3).to_le_bytes()[..3]);
    out.extend_from_slice(data);
    out
}

/// Every coding of Chrome's `Accept-Encoding` (`gzip, deflate, br, zstd`)
/// is decoded on HTTP/1.1.
#[test]
fn every_advertised_content_coding_is_decoded() {
    let text = b"Hello, compressed world! Hello, compressed world!";
    let bodies = [
        ("gzip", gzip_stored(text)),
        ("br", brotli_uncompressed(text)),
        ("deflate", zlib_stored(text)),
        ("zstd", zstd_raw(text)),
    ];
    let served = bodies.clone();
    let server = Server::start(move |req| {
        let (coding, body) = served
            .iter()
            .find(|(c, _)| req.path == format!("/{c}"))
            .unwrap();
        reply(
            200,
            &[("Content-Type", "text/plain"), ("Content-Encoding", coding)],
            body,
        )
    });
    let fetcher = NetFetcher::new();
    for (coding, _) in &bodies {
        let res = fetcher
            .fetch(&get(server.url(&format!("/{coding}"))))
            .unwrap();
        assert_eq!(res.body, text, "{coding}");
        assert_eq!(res.header("content-encoding"), None, "{coding}");
    }
    assert_eq!(
        server.last("/zstd").header("accept-encoding"),
        Some("gzip, deflate, br, zstd")
    );
}

/// An empty or cut-off body labelled gzip keeps what decodes (Chrome); a
/// corrupt one is still an error.
#[test]
fn truncated_gzip_bodies_keep_the_decoded_part() {
    let gz = gzip_stored(b"partial body");
    let cut = gz[..gz.len() - 8].to_vec();
    let server = Server::start(move |req| {
        let body: &[u8] = match req.path.as_str() {
            "/empty" => b"",
            "/cut" => &cut,
            _ => b"\x1f\x8b garbage that is not deflate",
        };
        reply(
            200,
            &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
            body,
        )
    });
    let fetcher = NetFetcher::new();
    assert_eq!(fetcher.fetch(&get(server.url("/empty"))).unwrap().body, b"");
    assert_eq!(
        fetcher.fetch(&get(server.url("/cut"))).unwrap().body,
        b"partial body"
    );
    assert!(fetcher.fetch(&get(server.url("/bad"))).is_err());
}

#[test]
fn cookies_are_sent_back() {
    let server = Server::start(|req| match req.path.as_str() {
        "/login" => reply(
            200,
            &[
                ("Set-Cookie", "session=abc123; Path=/"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        _ => reply(200, &[("Content-Type", "text/plain")], b"ok"),
    });
    let fetcher = NetFetcher::new();
    fetcher.fetch(&get(server.url("/before"))).unwrap();
    assert_eq!(server.last("/before").header("cookie"), None);
    fetcher.fetch(&get(server.url("/login"))).unwrap();
    fetcher.fetch(&get(server.url("/after"))).unwrap();
    let cookie = server.last("/after").header("cookie").map(str::to_owned);
    assert!(
        cookie
            .as_deref()
            .is_some_and(|c| c.contains("session=abc123")),
        "{cookie:?}"
    );
}

#[test]
fn oversize_bodies_are_rejected() {
    let server = Server::start(|req| {
        let big = vec![b'a'; BODY_LIMIT + 1];
        match req.path.as_str() {
            "/declared" => reply(200, &[("Content-Type", "text/plain")], &big),
            _ => {
                // Chunked: no length known up front, the streaming limit must trip.
                let mut out = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                for chunk in big.chunks(1 << 20) {
                    out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                    out.extend_from_slice(chunk);
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(b"0\r\n\r\n");
                out
            }
        }
    });
    let fetcher = NetFetcher::new();
    assert_eq!(
        fetcher.fetch(&get(server.url("/declared"))),
        Err(Error::TooLarge)
    );
    assert_eq!(
        fetcher.fetch(&get(server.url("/chunked"))),
        Err(Error::TooLarge)
    );
}

#[test]
fn cache_hits_and_reload_bypass() {
    let counter = Arc::new(Mutex::new(0u32));
    let c = Arc::clone(&counter);
    let server = Server::start(move |req| {
        let mut n = c.lock().unwrap();
        *n += 1;
        let body = format!("version {n}");
        match req.path.as_str() {
            "/fresh" => reply(
                200,
                &[
                    ("Cache-Control", "max-age=600"),
                    ("Content-Type", "text/plain"),
                ],
                body.as_bytes(),
            ),
            "/nostore" => reply(
                200,
                &[("Cache-Control", "no-store, max-age=600")],
                body.as_bytes(),
            ),
            "/stale" => reply(
                200,
                &[("Expires", "Thu, 01 Jan 1970 00:00:00 GMT")],
                body.as_bytes(),
            ),
            _ => reply(404, &[("Cache-Control", "max-age=600")], body.as_bytes()),
        }
    });
    let fetcher = NetFetcher::new();

    let first = fetcher.fetch(&get(server.url("/fresh"))).unwrap();
    let second = fetcher.fetch(&get(server.url("/fresh#frag"))).unwrap();
    assert_eq!(
        server.hits("/fresh"),
        1,
        "second fetch must come from the cache"
    );
    assert_eq!(first.body, second.body);
    assert_eq!(second.url, server.url("/fresh#frag"));

    // Reload bypasses the lookup but stores the fresh copy.
    let reloaded = fetcher
        .fetch(&Request {
            cache: CacheMode::Reload,
            ..get(server.url("/fresh"))
        })
        .unwrap();
    assert_eq!(server.hits("/fresh"), 2);
    assert_ne!(reloaded.body, first.body);
    let again = fetcher.fetch(&get(server.url("/fresh"))).unwrap();
    assert_eq!(server.hits("/fresh"), 2);
    assert_eq!(again.body, reloaded.body);

    // NoStore neither reads nor writes.
    let fetched = fetcher
        .fetch(&Request {
            cache: CacheMode::NoStore,
            ..get(server.url("/fresh"))
        })
        .unwrap();
    assert_eq!(server.hits("/fresh"), 3);
    assert_eq!(
        fetcher.fetch(&get(server.url("/fresh"))).unwrap().body,
        again.body
    );
    assert_ne!(fetched.body, again.body);

    // Uncacheable responses always hit the server.
    for path in ["/nostore", "/stale", "/notfound"] {
        fetcher.fetch(&get(server.url(path))).unwrap();
        fetcher.fetch(&get(server.url(path))).unwrap();
        assert_eq!(server.hits(path), 2, "{path}");
    }

    // A POST to the URL invalidates its entry.
    let post = Request {
        method: Method::Post,
        body: Some(b"x=1".to_vec()),
        ..get(server.url("/fresh"))
    };
    fetcher.fetch(&post).unwrap();
    fetcher.fetch(&get(server.url("/fresh"))).unwrap();
    assert_eq!(server.hits("/fresh"), 5);
}

#[test]
fn post_head_headers_and_referrer() {
    let server = Server::start(|req| match req.method.as_str() {
        "POST" => reply(
            200,
            &[("Content-Type", "application/octet-stream")],
            &req.body,
        ),
        _ => reply(200, &[("Content-Type", "text/plain")], b"body"),
    });
    let fetcher = NetFetcher::new();

    let post = Request {
        method: Method::Post,
        body: Some(b"a=1&b=2".to_vec()),
        headers: vec![(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        )],
        ..get(server.url("/form"))
    };
    assert_eq!(fetcher.fetch(&post).unwrap().body, b"a=1&b=2");
    let seen = server.last("/form");
    assert_eq!(seen.method, "POST");
    assert_eq!(
        seen.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );

    let head = Request {
        method: Method::Head,
        ..get(server.url("/head"))
    };
    let res = fetcher.fetch(&head).unwrap();
    assert_eq!(res.status, 200);
    assert!(res.body.is_empty());
    assert_eq!(server.last("/head").method, "HEAD");

    let with_ref = Request {
        referrer: Some(server.url("/page?q=1#frag")),
        headers: vec![
            ("Accept".into(), "custom/type".into()),
            ("Accept-Language".into(), "de".into()),
            ("X-Test".into(), "yes".into()),
        ],
        ..Request::get(server.url("/img"), Destination::Image)
    };
    fetcher.fetch(&with_ref).unwrap();
    let seen = server.last("/img");
    assert_eq!(
        seen.header("referer"),
        Some(server.url("/page?q=1").as_str())
    );
    assert_eq!(seen.header("accept"), Some("custom/type"));
    assert_eq!(seen.header("x-test"), Some("yes"));
    let languages: Vec<_> = seen
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("accept-language"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(languages, ["de"]);
}

#[test]
fn content_type_is_sniffed_only_when_missing() {
    let server = Server::start(|req| match req.path.as_str() {
        "/png" => reply(200, &[], b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
        "/html" => reply(200, &[], b"\n<!DOCTYPE html><title>x</title>"),
        "/text" => reply(200, &[], b"just words"),
        _ => reply(200, &[("Content-Type", "text/css")], b"<html>"),
    });
    let fetcher = NetFetcher::new();
    let mime = |path: &str| fetcher.fetch(&get(server.url(path))).unwrap().mime_type();
    assert_eq!(mime("/png").as_deref(), Some("image/png"));
    assert_eq!(mime("/html").as_deref(), Some("text/html"));
    assert_eq!(mime("/text").as_deref(), Some("text/plain"));
    assert_eq!(mime("/declared").as_deref(), Some("text/css"));
}

#[test]
fn connection_refused_is_network_error() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
    assert!(matches!(
        NetFetcher::new().fetch(&get(url)),
        Err(Error::Connection(NetCode::ConnectionRefused))
    ));
}

#[test]
fn local_schemes_through_fetcher() {
    let fetcher = NetFetcher::new();
    let res = fetcher
        .fetch(&get(Url::parse("data:text/plain;base64,aGk=").unwrap()))
        .unwrap();
    assert_eq!(res.body, b"hi");
    let res = fetcher
        .fetch(&get(Url::parse("about:blank").unwrap()))
        .unwrap();
    assert_eq!((res.status, res.body.len()), (200, 0));
    let res = fetcher
        .fetch(&get(Url::parse("about:newtab").unwrap()))
        .unwrap();
    assert_eq!(res.mime_type().as_deref(), Some("text/html"));

    let path = std::env::temp_dir().join(format!("lumen-net-it-{}.txt", std::process::id()));
    std::fs::write(&path, b"from disk").unwrap();
    let res = fetcher
        .fetch(&get(Url::from_file_path(&path).unwrap()))
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(res.body, b"from disk");
    assert_eq!(res.mime_type().as_deref(), Some("text/plain"));
}

#[test]
fn imported_cookies_are_sent_and_persisted() {
    use lumen_net::CookieIn;
    let server = Server::start(|s| {
        if s.path == "/set" {
            b"HTTP/1.1 200 OK\r\nSet-Cookie: live=1; Path=/\r\nContent-Length: 0\r\n\r\n".to_vec()
        } else {
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec()
        }
    });
    let dir = std::env::temp_dir().join(format!("lumen-cookies-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("cookies.tsv");
    let _ = std::fs::remove_file(&path);

    let fetcher = NetFetcher::with_cookie_file(path.clone());
    let host = "127.0.0.1".to_owned();
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    let n = fetcher.import_cookies(&[
        CookieIn {
            domain: host.clone(),
            domain_suffixed: false,
            path: "/".into(),
            name: "session".into(),
            value: "abc".into(),
            expires: Some(expires),
            secure: false,
            http_only: true,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
        // Session cookie: sent, but not written to disk.
        CookieIn {
            domain: host.clone(),
            domain_suffixed: false,
            path: "/".into(),
            name: "temp".into(),
            value: "x".into(),
            expires: None,
            secure: false,
            http_only: false,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
    ]);
    assert_eq!(n, 2);

    let req = Request::get(server.url("/set"), Destination::Document);
    fetcher.fetch(&req).unwrap();
    let sent = server
        .last("/set")
        .header("cookie")
        .unwrap_or_default()
        .to_owned();
    assert!(sent.contains("session=abc"), "{sent}");
    assert!(sent.contains("temp=x"), "{sent}");

    fetcher.save_cookies();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("session\tabc"), "{saved}");
    assert!(!saved.contains("temp"), "{saved}");

    // A fresh fetcher on the same file sends the persisted cookie.
    let again = NetFetcher::with_cookie_file(path.clone());
    again.fetch(&req).unwrap();
    let sent = server
        .last("/set")
        .header("cookie")
        .unwrap_or_default()
        .to_owned();
    assert!(sent.contains("session=abc"), "{sent}");
    assert!(!sent.contains("temp=x"), "{sent}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn web_cookies_with_an_expiry_survive_a_restart() {
    let server = Server::start(|s| match s.path.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "consent=yes; Path=/; Max-Age=3600; HttpOnly"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        "/session" => reply(
            200,
            &[
                ("Set-Cookie", "temp=1; Path=/"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        "/delete" => reply(200, &[("Set-Cookie", "consent=; Path=/; Max-Age=0")], b"ok"),
        _ => reply(200, &[("Content-Type", "text/plain")], b"ok"),
    });
    let dir = std::env::temp_dir().join(format!("lumen-web-cookies-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("cookies.tsv");
    let _ = std::fs::remove_file(&path);

    let fetcher = NetFetcher::with_cookie_file(path.clone());
    fetcher.fetch(&get(server.url("/set"))).unwrap();
    fetcher.fetch(&get(server.url("/session"))).unwrap();
    fetcher.set_document_cookie(
        &Client::top(server.url("/")),
        "pref=dark; Path=/; Max-Age=3600",
    );
    fetcher.save_cookies();

    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("consent\tyes"), "{saved}");
    assert!(saved.contains("pref\tdark"), "{saved}");
    assert!(!saved.contains("temp"), "{saved}");

    // A fresh fetcher on the same file sends the persisted web cookies.
    let again = NetFetcher::with_cookie_file(path.clone());
    again.fetch(&get(server.url("/check"))).unwrap();
    let sent = server
        .last("/check")
        .header("cookie")
        .unwrap_or_default()
        .to_owned();
    assert_eq!(sent, "consent=yes; pref=dark");

    // A deletion removes the persisted copy (no ghost cookie after restart).
    again.fetch(&get(server.url("/delete"))).unwrap();
    again.save_cookies();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("consent"), "{saved}");
    let third = NetFetcher::with_cookie_file(path.clone());
    third.fetch(&get(server.url("/check"))).unwrap();
    let sent = server
        .last("/check")
        .header("cookie")
        .unwrap_or_default()
        .to_owned();
    assert_eq!(sent, "pref=dark");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn expired_imported_cookie_is_not_persisted() {
    use lumen_net::CookieIn;
    let dir = std::env::temp_dir().join(format!("lumen-cookies-exp-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("cookies.tsv");
    let fetcher = NetFetcher::with_cookie_file(path.clone());
    fetcher.import_cookies(&[CookieIn {
        domain: "example.test".into(),
        domain_suffixed: false,
        path: "/".into(),
        name: "old".into(),
        value: "1".into(),
        expires: Some(1),
        secure: true,
        http_only: false,
        same_site: lumen_common::net::SameSite::Unspecified,
    }]);
    fetcher.save_cookies();
    // Expiry passed: the jar drops it, and so does the file.
    let saved = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(saved.is_empty(), "{saved}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn document_cookie_hides_httponly_and_respects_scope() {
    use lumen_net::CookieIn;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let fetcher = NetFetcher::new();
    fetcher.import_cookies(&[
        CookieIn {
            domain: "example.test".into(),
            domain_suffixed: false,
            path: "/app".into(),
            name: "scoped".into(),
            value: "1".into(),
            expires: Some(now + 600),
            secure: false,
            http_only: false,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
        CookieIn {
            domain: "example.test".into(),
            domain_suffixed: false,
            path: "/".into(),
            name: "hidden".into(),
            value: "2".into(),
            expires: Some(now + 600),
            secure: false,
            http_only: true,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
        CookieIn {
            domain: "example.test".into(),
            domain_suffixed: false,
            path: "/".into(),
            name: "stale".into(),
            value: "3".into(),
            expires: Some(1),
            secure: false,
            http_only: false,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
        CookieIn {
            domain: "example.test".into(),
            domain_suffixed: false,
            path: "/".into(),
            name: "tls".into(),
            value: "4".into(),
            expires: None,
            secure: true,
            http_only: false,
            same_site: lumen_common::net::SameSite::Unspecified,
        },
    ]);

    let url = |s: &str| Url::parse(s).unwrap();
    assert_eq!(
        fetcher.document_cookies(&Client::top(url("http://example.test/app/page"))),
        "scoped=1"
    );
    assert_eq!(
        fetcher.document_cookies(&Client::top(url("https://example.test/app"))),
        "scoped=1; tls=4"
    );
    assert_eq!(
        fetcher.document_cookies(&Client::top(url("http://example.test/other"))),
        ""
    );
}

#[test]
fn script_written_cookie_reaches_the_jar() {
    let fetcher = NetFetcher::new();
    let url = Url::parse("https://example.test/deep/page").unwrap();
    // No Path attribute: the document's directory becomes the default path.
    fetcher.set_document_cookie(&Client::top(url.clone()), "theme=dark");
    assert_eq!(
        fetcher.document_cookies(&Client::top(url.clone())),
        "theme=dark"
    );
    let other = Url::parse("https://example.test/elsewhere").unwrap();
    assert_eq!(fetcher.document_cookies(&Client::top(other.clone())), "");
    // A set with the same name replaces in place, and Max-Age makes it expire.
    fetcher.set_document_cookie(&Client::top(url.clone()), "theme=light");
    assert_eq!(
        fetcher.document_cookies(&Client::top(url.clone())),
        "theme=light"
    );
    fetcher.set_document_cookie(&Client::top(url.clone()), "theme=gone; Max-Age=0");
    assert_eq!(fetcher.document_cookies(&Client::top(url.clone())), "");
}

#[test]
fn server_cookies_reach_document_cookie_unless_httponly() {
    let server = Server::start(|req| match req.path.as_str() {
        "/login" => {
            let mut out =
                b"HTTP/1.1 200 X\r\nContent-Length: 2\r\nContent-Type: text/plain\r\n".to_vec();
            out.extend_from_slice(b"Set-Cookie: visible=1; Path=/\r\n");
            out.extend_from_slice(b"Set-Cookie: secret=2; Path=/; HttpOnly\r\n\r\nok");
            out
        }
        _ => reply(200, &[("Content-Type", "text/plain")], b"ok"),
    });
    let fetcher = NetFetcher::new();
    fetcher.fetch(&get(server.url("/login"))).unwrap();
    let page = server.url("/page");
    assert_eq!(
        fetcher.document_cookies(&Client::top(page.clone())),
        "visible=1"
    );

    // Script cannot overwrite (or create) an HttpOnly cookie.
    fetcher.set_document_cookie(&Client::top(page.clone()), "secret=forged; Path=/");
    fetcher.set_document_cookie(&Client::top(page.clone()), "other=3; Path=/; HttpOnly");
    // A script cookie is sent on the next request.
    fetcher.set_document_cookie(&Client::top(page.clone()), "script=4; Path=/");
    assert_eq!(
        fetcher.document_cookies(&Client::top(page.clone())),
        "visible=1; script=4"
    );
    fetcher.fetch(&get(server.url("/next"))).unwrap();
    let sent = server.last("/next").header("cookie").unwrap().to_owned();
    let mut pairs: Vec<&str> = sent.split("; ").collect();
    pairs.sort_unstable();
    assert_eq!(pairs, ["script=4", "secret=2", "visible=1"], "{sent}");
}

#[test]
fn credentials_omit_sends_and_stores_no_cookies() {
    use lumen_common::net::Credentials;
    let server = Server::start(|req| match req.path.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "anon=1; Path=/"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        _ => reply(200, &[("Content-Type", "text/plain")], b"ok"),
    });
    let fetcher = NetFetcher::new();
    fetcher.set_document_cookie(&Client::top(server.url("/")), "ambient=1; Path=/");
    let omit = |path: &str| Request {
        credentials: Credentials::Omit,
        ..get(server.url(path))
    };

    fetcher.fetch(&omit("/omit")).unwrap();
    assert_eq!(server.last("/omit").header("cookie"), None);
    fetcher.fetch(&omit("/set")).unwrap();
    fetcher.fetch(&omit("/omit")).unwrap();
    assert_eq!(server.last("/omit").header("cookie"), None);
    assert_eq!(
        fetcher.document_cookies(&Client::top(server.url("/"))),
        "ambient=1"
    );

    // The same requests with credentials carry the jar.
    fetcher.fetch(&get(server.url("/with"))).unwrap();
    assert_eq!(server.last("/with").header("cookie"), Some("ambient=1"));
}

#[test]
fn put_delete_patch_options_reach_the_server() {
    let server = Server::start(|req| {
        let body = format!("{} {}", req.method, String::from_utf8_lossy(&req.body));
        reply(200, &[("Content-Type", "text/plain")], body.as_bytes())
    });
    let fetcher = NetFetcher::new();
    for (method, name, body) in [
        (Method::Put, "PUT", Some(b"put-body".to_vec())),
        (Method::Delete, "DELETE", None),
        (Method::Patch, "PATCH", Some(b"patch-body".to_vec())),
        (Method::Options, "OPTIONS", None),
    ] {
        let request = Request {
            method,
            body: body.clone(),
            ..get(server.url("/res"))
        };
        let res = fetcher.fetch(&request).unwrap();
        let seen = server.last("/res");
        assert_eq!(seen.method, name);
        assert_eq!(seen.body, body.clone().unwrap_or_default(), "{name}");
        let expected = format!(
            "{name} {}",
            String::from_utf8_lossy(&body.unwrap_or_default())
        );
        assert_eq!(res.body, expected.as_bytes(), "{name}");
    }
}

/// A frame of another site (`localhost`) in a page of the server's.
fn foreign_frame(server: &Server) -> Client {
    let page = server.url("/page");
    let mut frame = page.clone();
    frame.set_host(Some("localhost")).unwrap();
    Client {
        top_level: page,
        ..Client::top(frame)
    }
}

/// A page and a frame of another site in it share no cache entries: neither
/// reads what the other's cookies produced, nor chooses what it gets. The
/// site's own pages share them.
#[test]
fn cache_entries_belong_to_the_site_that_asks() {
    let server = Server::start(|req| match req.path.as_str() {
        "/login" => reply(200, &[("Set-Cookie", "sid=1; SameSite=Lax; Path=/")], b""),
        _ => reply(
            200,
            &[("Cache-Control", "private, max-age=600")],
            req.header("cookie").unwrap_or("nobody").as_bytes(),
        ),
    });
    let fetcher = NetFetcher::new();
    fetcher.fetch(&get(server.url("/login"))).unwrap();
    let load = |client: &Client, path: &str| {
        let request = Request::from_client(server.url(path), Destination::Script, client);
        String::from_utf8(fetcher.fetch(&request).unwrap().body).unwrap()
    };
    let page = Client::top(server.url("/page"));
    let frame = foreign_frame(&server);

    assert_eq!(load(&page, "/me.js"), "sid=1");
    assert_eq!(load(&frame, "/me.js"), "nobody");
    assert_eq!(load(&frame, "/lib.js"), "nobody");
    assert_eq!(load(&page, "/lib.js"), "sid=1");

    // From now on both are cached for both, also for the site's other pages
    // and a frame of its own.
    let other_page = Client::top(server.url("/other"));
    let own_frame = Client {
        top_level: server.url("/page"),
        ..Client::top(server.url("/frame"))
    };
    for client in [&page, &frame, &other_page, &own_frame] {
        load(client, "/me.js");
        load(client, "/lib.js");
    }
    assert_eq!((server.hits("/me.js"), server.hits("/lib.js")), (2, 2));
}

#[test]
fn responses_to_authorized_requests_are_not_cached() {
    let server = Server::start(|req| {
        reply(
            200,
            &[("Cache-Control", "max-age=600")],
            req.header("authorization").unwrap_or("nobody").as_bytes(),
        )
    });
    let fetcher = NetFetcher::new();
    let mut authorized = get(server.url("/api"));
    authorized.headers = vec![("Authorization".into(), "secret".into())];
    assert_eq!(fetcher.fetch(&authorized).unwrap().body, b"secret");
    let plain = get(server.url("/api"));
    assert_eq!(fetcher.fetch(&plain).unwrap().body, b"nobody");
    assert_eq!(fetcher.fetch(&authorized).unwrap().body, b"secret");
    assert_eq!(server.hits("/api"), 3);
}

/// The largest `max-age` there is (it overflowed) is only a long one.
#[test]
fn a_huge_max_age_is_cached() {
    let server = Server::start(|_| {
        let header = [("Cache-Control", "max-age=18446744073709551615")];
        reply(200, &header, b"v")
    });
    let fetcher = NetFetcher::new();
    for _ in 0..2 {
        assert_eq!(fetcher.fetch(&get(server.url("/"))).unwrap().body, b"v");
    }
    assert_eq!(server.hits("/"), 1);
}

#[test]
fn bad_ports_are_not_fetched() {
    let fetcher = NetFetcher::new();
    for port in [25, 6667] {
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        assert!(matches!(
            fetcher.fetch(&get(url)),
            Err(lumen_common::Error::Blocked(_))
        ));
    }
}

#[test]
fn unsafe_methods_invalidate_the_cache() {
    let server = Server::start(|_| {
        reply(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Cache-Control", "max-age=600"),
            ],
            b"v",
        )
    });
    let fetcher = NetFetcher::new();
    for method in [Method::Put, Method::Delete, Method::Patch] {
        let before = server.hits("/c");
        fetcher.fetch(&get(server.url("/c"))).unwrap();
        fetcher.fetch(&get(server.url("/c"))).unwrap();
        assert!(server.hits("/c") <= before + 1, "{method:?}: cached GET");
        let unsafe_request = Request {
            method,
            ..get(server.url("/c"))
        };
        fetcher.fetch(&unsafe_request).unwrap();
        let after = server.hits("/c");
        fetcher.fetch(&get(server.url("/c"))).unwrap();
        assert_eq!(server.hits("/c"), after + 1, "{method:?}: GET after write");
    }
}

#[test]
fn redirect_hop_cookies_keep_their_attributes() {
    let server = Server::start(|req| match req.path.as_str() {
        "/login" => {
            let mut out = b"HTTP/1.1 303 X\r\nContent-Length: 0\r\nLocation: /home\r\n".to_vec();
            out.extend_from_slice(b"Set-Cookie: sid=1; Path=/; HttpOnly\r\n");
            out.extend_from_slice(b"Set-Cookie: ui=2; Path=/\r\n\r\n");
            out
        }
        _ => reply(200, &[("Content-Type", "text/plain")], b"home"),
    });
    let fetcher = NetFetcher::new();
    let login = Request {
        method: Method::Post,
        body: Some(b"user=a".to_vec()),
        headers: vec![(
            "Content-Type".into(),
            "application/x-www-form-urlencoded".into(),
        )],
        ..get(server.url("/login"))
    };
    let res = fetcher.fetch(&login).unwrap();
    assert_eq!(res.url, server.url("/home"));
    let home = server.last("/home");
    assert_eq!(home.method, "GET");
    assert_eq!(home.header("content-type"), None);
    assert!(home.header("cookie").is_some_and(|c| c.contains("sid=1")));
    assert_eq!(
        fetcher.document_cookies(&Client::top(server.url("/"))),
        "ui=2"
    );
}

#[test]
fn post_navigation_semantics() {
    let server = Server::start(|req| match req.path.as_str() {
        "/see-other" => reply(303, &[("Location", "/result")], b""),
        "/found" => reply(302, &[("Location", "/result")], b""),
        "/temp" => reply(307, &[("Location", "/echo")], b""),
        "/perm" => reply(308, &[("Location", "/echo")], b""),
        "/echo" | "/cached" => reply(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Cache-Control", "max-age=3600"),
            ],
            format!("{} {}", req.method, String::from_utf8_lossy(&req.body)).as_bytes(),
        ),
        _ => reply(
            200,
            &[("Content-Type", "text/plain")],
            req.method.as_bytes(),
        ),
    });
    let fetcher = NetFetcher::new();
    let body: Vec<u8> = b"a=%C3%A9&b=\xff\x00\r\n".to_vec();
    let post = |path: &str| Request {
        method: Method::Post,
        body: Some(body.clone()),
        referrer: Some(server.url("/form.html#x")),
        headers: vec![
            (
                "Content-Type".into(),
                "multipart/form-data; boundary=--X".into(),
            ),
            (
                "Origin".into(),
                server.url("/").origin().ascii_serialization(),
            ),
        ],
        ..get(server.url(path))
    };

    // Body and headers arrive byte-exact.
    fetcher.fetch(&post("/plain")).unwrap();
    let seen = server.last("/plain");
    assert_eq!((seen.method.as_str(), &seen.body), ("POST", &body));
    assert_eq!(
        seen.header("content-type"),
        Some("multipart/form-data; boundary=--X")
    );
    assert_eq!(seen.header("origin"), Some(server.base.as_str()));
    assert_eq!(
        seen.header("referer"),
        Some(server.url("/form.html").as_str())
    );

    // 303 and 302-after-POST become body-less GETs.
    for path in ["/see-other", "/found"] {
        let res = fetcher.fetch(&post(path)).unwrap();
        assert_eq!(res.body, b"GET");
        let seen = server.last("/result");
        assert_eq!(seen.method, "GET");
        assert!(seen.body.is_empty());
        assert_eq!(seen.header("content-type"), None);
        assert_eq!(seen.header("content-length").unwrap_or("0"), "0");
    }

    // 307/308 resend method and body.
    for path in ["/temp", "/perm"] {
        fetcher.fetch(&post(path)).unwrap();
        let seen = server.last("/echo");
        assert_eq!((seen.method.as_str(), &seen.body), ("POST", &body));
        assert_eq!(
            seen.header("content-type"),
            Some("multipart/form-data; boundary=--X")
        );
    }

    // A (cacheable-looking) POST response is never served for a later GET,
    // and the POST invalidates the GET cached before it.
    let hits = server.hits("/echo");
    let res = fetcher.fetch(&get(server.url("/echo"))).unwrap();
    assert_eq!(res.body, b"GET ");
    assert_eq!(server.hits("/echo"), hits + 1);
    fetcher.fetch(&get(server.url("/cached"))).unwrap();
    fetcher.fetch(&get(server.url("/cached"))).unwrap();
    assert_eq!(server.hits("/cached"), 1);
    assert!(
        fetcher
            .fetch(&post("/cached"))
            .unwrap()
            .body
            .starts_with(b"POST ")
    );
    assert_eq!(
        fetcher.fetch(&get(server.url("/cached"))).unwrap().body,
        b"GET "
    );
    assert_eq!(server.hits("/cached"), 3);

    // Local schemes treat POST as GET.
    let as_post = |url: &str| Request {
        method: Method::Post,
        body: Some(b"x=1".to_vec()),
        headers: vec![("Content-Type".into(), "text/plain".into())],
        ..get(Url::parse(url).unwrap())
    };
    assert_eq!(
        fetcher.fetch(&as_post("data:text/plain,hi")).unwrap().body,
        b"hi"
    );
    assert_eq!(fetcher.fetch(&as_post("about:blank")).unwrap().status, 200);
    let path = std::env::temp_dir().join(format!("lumen-net-post-{}.txt", std::process::id()));
    std::fs::write(&path, b"disk").unwrap();
    let res = fetcher.fetch(&as_post(Url::from_file_path(&path).unwrap().as_str()));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(res.unwrap().body, b"disk");
}

/// Phase 4 (§10.8): fetchers sharing one live `EnginePrefs`.
fn fetcher_with(prefs: lumen_common::prefs::Prefs) -> (NetFetcher, Arc<EnginePrefs>) {
    let shared = Arc::new(EnginePrefs::new(prefs));
    (NetFetcher::new().with_prefs(Arc::clone(&shared)), shared)
}

fn cookie_server() -> Server {
    Server::start(|req| match req.path.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "first=1; Path=/; SameSite=None; Secure"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        "/set-tracker" => reply(
            200,
            &[
                ("Set-Cookie", "tracker=1; Path=/; SameSite=None; Secure"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        "/hop" => reply(
            302,
            &[("Location", req.header("x-next").unwrap_or("/check"))],
            b"",
        ),
        _ => reply(200, &[("Content-Type", "text/plain")], b"ok"),
    })
}

#[test]
fn third_party_cookies_are_blocked_per_request() {
    let server = cookie_server();
    let (fetcher, prefs) = fetcher_with(lumen_common::prefs::Prefs {
        block_third_party_cookies: true,
        ..Default::default()
    });
    let with_top = |path: &str, top: &str| {
        let page = Client::top(Url::parse(top).unwrap());
        Request::from_client(server.url(path), Destination::Image, &page)
    };
    // Same site (127.0.0.1, any port): cookies are stored and sent.
    let first_party = server.url("/page").to_string();
    fetcher.fetch(&with_top("/set", &first_party)).unwrap();
    fetcher.fetch(&with_top("/check", &first_party)).unwrap();
    assert_eq!(server.last("/check").header("cookie"), Some("first=1"));
    let other_port = first_party.replace(&server.base, "http://127.0.0.1:1");
    fetcher.fetch(&with_top("/check", &other_port)).unwrap();
    assert_eq!(server.last("/check").header("cookie"), Some("first=1"));
    // Navigations (no top-level document) are first-party.
    fetcher.fetch(&get(server.url("/check"))).unwrap();
    assert_eq!(server.last("/check").header("cookie"), Some("first=1"));

    // Third party: nothing sent, nothing stored.
    let third = "https://news.example.com/article";
    fetcher.fetch(&with_top("/check", third)).unwrap();
    assert_eq!(server.last("/check").header("cookie"), None);
    fetcher.fetch(&with_top("/set-tracker", third)).unwrap();
    assert_eq!(server.last("/set-tracker").header("cookie"), None);
    assert_eq!(
        fetcher.document_cookies(&Client::top(server.url("/"))),
        "first=1"
    );
    // About pages have no site: their network requests are third-party.
    fetcher.fetch(&with_top("/check", "about:blank")).unwrap();
    assert_eq!(server.last("/check").header("cookie"), None);

    // A first-party request redirected to another site loses its cookies
    // on that hop (localhost and 127.0.0.1 are different sites).
    let localhost = server.url("/").as_str().replace("127.0.0.1", "localhost");
    fetcher.set_document_cookie(
        &Client::top(Url::parse(&localhost).unwrap()),
        "local=1; Path=/",
    );
    let hop = Request {
        url: Url::parse(&format!("{localhost}hop")).unwrap(),
        headers: vec![("X-Next".into(), server.url("/after-hop").to_string())],
        ..with_top("/hop", &localhost)
    };
    fetcher.fetch(&hop).unwrap();
    assert_eq!(server.last("/hop").header("cookie"), Some("local=1"));
    assert_eq!(server.last("/after-hop").header("cookie"), None);

    // The pref is read per request: switching it off sends cookies again.
    prefs.set(lumen_common::prefs::Prefs::default());
    fetcher.fetch(&with_top("/check", third)).unwrap();
    assert_eq!(server.last("/check").header("cookie"), Some("first=1"));
    fetcher.fetch(&with_top("/set-tracker", third)).unwrap();
    let mut stored: Vec<String> = fetcher
        .document_cookies(&Client::top(server.url("/")))
        .split("; ")
        .map(str::to_owned)
        .collect();
    stored.sort_unstable();
    assert_eq!(stored, ["first=1", "tracker=1"]);
}

#[test]
fn privacy_headers_follow_prefs() {
    let server = Server::start(|_| reply(200, &[("Content-Type", "text/plain")], b"ok"));
    let (fetcher, prefs) = fetcher_with(lumen_common::prefs::Prefs::default());
    let check = |dnt: Option<&str>, gpc: Option<&str>| {
        fetcher.fetch(&get(server.url("/p"))).unwrap();
        let seen = server.last("/p");
        assert_eq!(seen.header("dnt"), dnt);
        assert_eq!(seen.header("sec-gpc"), gpc);
    };
    check(None, None);
    prefs.set(lumen_common::prefs::Prefs {
        do_not_track: true,
        ..Default::default()
    });
    check(Some("1"), None);
    prefs.set(lumen_common::prefs::Prefs {
        global_privacy_control: true,
        ..Default::default()
    });
    check(None, Some("1"));
    prefs.set(lumen_common::prefs::Prefs {
        do_not_track: true,
        global_privacy_control: true,
        ..Default::default()
    });
    check(Some("1"), Some("1"));
    // A fetcher without `with_prefs` sends neither.
    NetFetcher::new().fetch(&get(server.url("/p"))).unwrap();
    assert_eq!(server.last("/p").header("dnt"), None);
    assert_eq!(server.last("/p").header("sec-gpc"), None);
}

/// A site that asks for the colour scheme gets it, the first page at once when
/// the user wants dark ones (google.com is dark only then); only the documents
/// of tabs say it, and only to who asked.
#[test]
fn sites_that_ask_are_told_the_color_scheme() {
    let server = Server::start(|req| match req.path.as_str() {
        "/plain" => reply(200, &[("Content-Type", "text/html")], b"-"),
        _ => {
            let said = req.header("sec-ch-prefers-color-scheme").unwrap_or("none");
            let asks = ("Accept-CH", "Sec-CH-Prefers-Color-Scheme, Width");
            reply(200, &[("Content-Type", "text/html"), asks], said.as_bytes())
        }
    });
    let dark = lumen_common::prefs::Prefs {
        dark: true,
        ..Default::default()
    };
    let (fetcher, prefs) = fetcher_with(dark);
    let document = |path: &str| {
        let mut request = get(server.url(path));
        request.destination = Destination::Document;
        request.cache = CacheMode::Reload;
        String::from_utf8(fetcher.fetch(&request).unwrap().body.to_vec()).unwrap()
    };
    document("/plain");
    assert_eq!(server.hits("/") + server.hits("/plain"), 1);
    assert_eq!(document("/"), "dark");
    assert_eq!(server.hits("/") + server.hits("/plain"), 3);
    assert_eq!(document("/"), "dark");
    assert_eq!(server.hits("/") + server.hits("/plain"), 4);
    let image = Request::from_browser(server.url("/image"), Destination::Image);
    assert_eq!(&fetcher.fetch(&image).unwrap().body[..], b"none");
    prefs.set(Default::default());
    assert_eq!(document("/"), "light");
}

#[test]
fn redirects_to_local_schemes_are_refused() {
    let server = cookie_server();
    let fetcher = NetFetcher::new();
    let file = Url::from_file_path(std::env::temp_dir())
        .unwrap()
        .to_string();
    for target in [
        "about:settings?theme=dark",
        "about:blank",
        &file,
        "data:text/html,hi",
        "javascript:alert(1)",
    ] {
        let request = Request {
            headers: vec![("X-Next".into(), target.into())],
            ..get(server.url("/hop"))
        };
        match fetcher.fetch(&request) {
            Err(Error::Network(message)) => assert!(message.contains("refused"), "{message}"),
            other => panic!("{target}: {other:?}"),
        }
    }
    // http(s) redirects still work.
    let request = Request {
        headers: vec![("X-Next".into(), "/check".into())],
        ..get(server.url("/hop"))
    };
    assert_eq!(fetcher.fetch(&request).unwrap().url, server.url("/check"));
}

#[test]
fn clear_cache_and_cookies() {
    use lumen_net::CookieIn;
    let server = Server::start(|req| match req.path.as_str() {
        "/set" => reply(
            200,
            &[
                ("Set-Cookie", "live=1; Path=/"),
                ("Content-Type", "text/plain"),
            ],
            b"ok",
        ),
        _ => reply(
            200,
            &[
                ("Cache-Control", "max-age=600"),
                ("Content-Type", "text/plain"),
            ],
            b"cached body",
        ),
    });
    let dir = std::env::temp_dir().join(format!("lumen-clear-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("cookies.tsv");
    let _ = std::fs::remove_file(&path);
    let fetcher = NetFetcher::with_cookie_file(path.clone());

    // Cache.
    assert_eq!(fetcher.cache_bytes(), 0);
    fetcher.fetch(&get(server.url("/res"))).unwrap();
    fetcher.fetch(&get(server.url("/res"))).unwrap();
    assert_eq!(server.hits("/res"), 1);
    assert!(fetcher.cache_bytes() > 0);
    fetcher.clear_cache();
    assert_eq!(fetcher.cache_bytes(), 0);
    fetcher.fetch(&get(server.url("/res"))).unwrap();
    assert_eq!(server.hits("/res"), 2);

    // Cookies: server-set, script-set and imported (persisted) ones.
    fetcher.fetch(&get(server.url("/set"))).unwrap();
    fetcher.set_document_cookie(&Client::top(server.url("/")), "script=1; Path=/");
    let imported = fetcher.import_cookies(&[CookieIn {
        domain: "127.0.0.1".into(),
        domain_suffixed: false,
        path: "/".into(),
        name: "kept".into(),
        value: "v".into(),
        expires: Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 3600,
        ),
        secure: false,
        http_only: false,
        same_site: lumen_common::net::SameSite::Unspecified,
    }]);
    assert_eq!(imported, 1);
    fetcher.save_cookies();
    assert!(std::fs::read_to_string(&path).unwrap().contains("kept\tv"));
    fetcher.fetch(&get(server.url("/before-clear"))).unwrap();
    let sent = server
        .last("/before-clear")
        .header("cookie")
        .unwrap()
        .to_owned();
    let mut pairs: Vec<&str> = sent.split("; ").collect();
    pairs.sort_unstable();
    assert_eq!(pairs, ["kept=v", "live=1", "script=1"], "{sent}");

    fetcher.clear_cookies();
    assert_eq!(fetcher.document_cookies(&Client::top(server.url("/"))), "");
    // (A path not cached yet: the responses here are cacheable.)
    fetcher.fetch(&get(server.url("/after-clear"))).unwrap();
    assert_eq!(server.last("/after-clear").header("cookie"), None);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    // Nothing comes back from the file either.
    let reopened = NetFetcher::with_cookie_file(path.clone());
    assert_eq!(reopened.document_cookies(&Client::top(server.url("/"))), "");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A page's cookie cannot become other cookies when the file it is saved in
/// is read again, and such a file does not install any.
#[test]
fn cookies_do_not_forge_lines_of_the_cookie_file() {
    let dir = std::env::temp_dir().join(format!("lumen-cookie-lines-{}", std::process::id()));
    let path = dir.join("cookies.tsv");
    let _ = std::fs::remove_dir_all(&dir);
    let evil = Client::top(Url::parse("https://evil.test/").unwrap());
    let bank = Client::top(Url::parse("https://bank.test/").unwrap());
    let line = "bank.test\t/\tsession\tEVIL\t4102444800\t1\t0\tnone";
    {
        let fetcher = NetFetcher::with_cookie_file(path.clone());
        for set in [
            format!("a=x\n{line}; Max-Age=99999"),
            format!("a=x\r{line}; Max-Age=99999"),
            format!("a\n{line}\n=x; Max-Age=99999"),
            format!("a=x; Path=/\n{line}; Max-Age=99999"),
            format!("a=x; Max-Age=99999; Other=\n{line}"),
            "a=x\ty; Max-Age=99999".to_owned(),
        ] {
            fetcher.set_document_cookie(&evil, &set);
            assert_eq!(fetcher.document_cookies(&evil), "", "{set:?}");
        }
        fetcher.set_document_cookie(&evil, "\tb\t=\t1\t; Max-Age=99999");
        let mut imported = lumen_net::CookieIn {
            domain: "evil.test".to_owned(),
            domain_suffixed: false,
            path: "/".to_owned(),
            name: "c".to_owned(),
            value: format!("x\n{line}"),
            expires: Some(4_102_444_800),
            secure: false,
            http_only: false,
            same_site: Default::default(),
        };
        assert_eq!(fetcher.import_cookies(&[imported.clone()]), 0);
        imported.value = "2".to_owned();
        for domain in ["", "evil.test/x", "EVIL.test", "a b.test", "evil.test\t"] {
            let cookie = lumen_net::CookieIn {
                domain: domain.to_owned(),
                ..imported.clone()
            };
            assert_eq!(fetcher.import_cookies(&[cookie]), 0, "{domain:?}");
        }
        assert_eq!(fetcher.import_cookies(&[imported]), 1);
        fetcher.save_cookies();
    }
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 2, "{text}");
    // Lines that no version wrote: extra or missing columns, bad flags.
    std::fs::write(
        &path,
        format!(
            "{text}{line}\textra\nbank.test\t/\ts1\tx\t4102444800\n\
             bank.test\t/\ts2\tx\tnever\t0\t0\t\nbank.test\t/\ts3\tx\t4102444800\tyes\t0\t\n\
             bank.test\tq\ts4\tx\t4102444800\t0\t0\t\n.test\t/\ts5\tx\t4102444800\t0\t0\t\n\
             bank.test\t/\told\t1\t4102444800\t0\t0\n"
        ),
    )
    .unwrap();
    let again = NetFetcher::with_cookie_file(path);
    assert_eq!(again.document_cookies(&evil), "b=1; c=2");
    assert_eq!(again.document_cookies(&bank), "old=1");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A navigation whose response becomes a file hands its body over at once,
/// however long it is; what is stored of it is the receiver's.
#[test]
fn a_navigation_can_hand_its_body_over() {
    let len = BODY_LIMIT + 4096;
    let server = Server::start(move |_| {
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: {len}\r\n\r\n"
        );
        let mut response = head.into_bytes();
        response.resize(response.len() + len, 7);
        response
    });
    // What script asks for may be as long.
    let mut asked = Request::from_browser(server.url("/game.data"), Destination::Other);
    asked.unsafe_request = true;
    let whole = NetFetcher::new().fetch(&asked).map(|r| r.body.len());
    assert_eq!(whole, Ok(len));
    let (sender, parts) = std::sync::mpsc::sync_channel(2);
    let sender = Mutex::new(Some(sender));
    let mut request = Request::from_browser(server.url("/big.zip"), Destination::Document);
    request.divert = Some(lumen_common::net::Divert(Arc::new(move |head| {
        assert_eq!(head.length(), Some(len as u64));
        sender.lock().unwrap().take()
    })));
    assert_eq!(NetFetcher::new().fetch(&request), Err(Error::Diverted));
    let got: usize = parts.iter().map(|part| part.unwrap().len()).sum();
    assert_eq!(got, len);
}

/// `Strict-Transport-Security` over plain HTTP says nothing.
#[test]
fn only_secure_answers_ask_for_https() {
    let server = Server::start(|_| {
        b"HTTP/1.1 200 OK\r\nStrict-Transport-Security: max-age=1000\r\n\
          Content-Length: 2\r\n\r\nok"
            .to_vec()
    });
    let fetcher = NetFetcher::new();
    for _ in 0..2 {
        let request = Request::from_browser(server.url("/"), Destination::Document);
        assert_eq!(fetcher.fetch(&request).unwrap().url.scheme(), "http");
    }
}

/// The last response's timing and headers, by the URL requested.
#[test]
fn responses_leave_their_timing() {
    let server = Server::start(|req| match req.path.as_str() {
        "/moved" => reply(302, &[("Location", "/end")], b""),
        _ => reply(
            200,
            &[
                ("Content-Type", "text/plain"),
                ("Server-Timing", "db;dur=5"),
                ("Timing-Allow-Origin", "*"),
            ],
            b"ok",
        ),
    });
    let fetcher = NetFetcher::new();
    let url = server.url("/moved");
    let request = get(url);
    assert_eq!(fetcher.timing(&request), None);
    fetcher.fetch(&request).unwrap();
    let t = fetcher.timing(&request).expect("the response was seen");
    assert_eq!((t.protocol, t.status, t.redirects), ("http/1.1", 200, 1));
    assert_eq!(t.content_type.as_deref(), Some("text/plain"));
    assert_eq!(t.server_timing.as_deref(), Some("db;dur=5"));
    assert!(t.request <= t.response);
    // Another page may not see it: no response named its origin.
    let mut other = Request::from_browser(request.url.clone(), Destination::Other);
    other.initiator = Initiator::of(&Url::parse("http://other.test/").unwrap());
    assert_eq!(fetcher.timing(&other), None, "another origin's request");
    fetcher.fetch(&other).unwrap();
    assert!(!fetcher.timing(&other).expect("just fetched").allowed);
    let mut own = Request::from_browser(request.url.clone(), Destination::Other);
    own.initiator = Initiator::of(&request.url);
    fetcher.fetch(&own).unwrap();
    assert!(fetcher.timing(&own).expect("just fetched").allowed);
}

/// A stale response with a validator is asked about, and used when it did not
/// change; so is what script reads as a stream.
#[test]
fn stale_responses_are_validated() {
    let server = Server::start(|req| {
        let tag = req.headers.iter().find(|(k, _)| k == "if-none-match");
        match tag.map(|(_, v)| v.as_str()) {
            Some("\"1\"") => reply(304, &[("ETag", "\"1\""), ("X-New", "yes")], b""),
            _ => reply(
                200,
                &[
                    ("Cache-Control", "no-cache"),
                    ("ETag", "\"1\""),
                    ("Content-Type", "text/plain"),
                ],
                b"body",
            ),
        }
    });
    let fetcher = NetFetcher::new();
    let first = fetcher.fetch(&get(server.url("/a"))).unwrap();
    let second = fetcher.fetch(&get(server.url("/a"))).unwrap();
    assert_eq!(server.hits("/a"), 2);
    assert_eq!((second.status, &second.body), (200, &first.body));
    assert_eq!(second.header("x-new"), Some("yes"));
    assert_eq!(second.header("content-type"), Some("text/plain"));
    // Going back does not ask.
    let back = Request {
        cache: CacheMode::Stored,
        ..get(server.url("/a"))
    };
    assert_eq!(fetcher.fetch(&back).unwrap().body, b"body");
    assert_eq!(server.hits("/a"), 2);
    // Script that asks itself gets the server's answer.
    let mut own = get(server.url("/a"));
    own.headers.push(("If-None-Match".into(), "\"1\"".into()));
    assert_eq!(fetcher.fetch(&own).unwrap().status, 304);
}

/// A profile's cache outlives the process, belongs to the site at the top,
/// and holds nothing of a private window or of who had to log in.
#[test]
fn the_disk_cache_keeps_to_its_owner() {
    let server = Server::start(|req| {
        let headers = [("Cache-Control", "max-age=600"), ("Content-Type", "a/b")];
        match req.path.as_str() {
            "/cookie" => {
                let headers = [&headers[..], &[("Set-Cookie", "id=secret; Path=/")]].concat();
                reply(200, &headers, b"cookie")
            }
            _ => reply(200, &headers, b"body"),
        }
    });
    let dir = std::env::temp_dir().join(format!("lumen-cache-owner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let profile = || NetFetcher::new().with_cache_dir(dir.clone());
    let files = |kind: &str| {
        let files = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        let paths = files.map(|file| file.path());
        let of_kind = paths.filter(|path| path.extension().is_some_and(|e| e == kind));
        of_kind
            .map(|path| std::fs::read(path).unwrap_or_default())
            .collect::<Vec<_>>()
    };
    // (An index has 60 bytes for each.)
    let entries = || files("index").iter().map(|f| f.len() / 60).sum::<usize>();
    let wait_for = |n: usize| {
        for _ in 0..2000 {
            if entries() == n {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("{} entries instead of {n}", entries());
    };
    let under = |top: &str| Request {
        top_level: Some(Url::parse(top).unwrap()),
        ..Request::from_browser(server.url("/a"), Destination::Image)
    };
    // (No folder: a private window.)
    NetFetcher::new()
        .fetch(&under("https://one.test/"))
        .unwrap();
    let mut secret = under("https://one.test/");
    secret
        .headers
        .push(("Authorization".into(), "Basic eDp5".into()));
    let first = profile();
    first.fetch(&secret).unwrap();
    assert_eq!(server.hits("/a"), 2);
    assert!(!dir.exists());

    first.fetch(&under("https://one.test/")).unwrap();
    wait_for(1);
    assert_eq!(server.hits("/a"), 3);
    let later = profile();
    later.fetch(&under("https://one.test/page")).unwrap();
    assert_eq!(server.hits("/a"), 3);
    later.fetch(&under("https://two.test/")).unwrap();
    assert_eq!(server.hits("/a"), 4);
    wait_for(2);
    // Who logs in is not given what others got.
    later.fetch(&secret).unwrap();
    assert_eq!(server.hits("/a"), 5);

    later.fetch(&get(server.url("/cookie"))).unwrap();
    wait_for(3);
    let packs = files("pack");
    assert!(packs.iter().any(|f| f.windows(6).any(|w| w == b"cookie")));
    assert!(!packs.iter().any(|f| f.windows(6).any(|w| w == b"secret")));
    later.clear_cache();
    assert!(!dir.exists());
    profile().fetch(&under("https://one.test/")).unwrap();
    assert_eq!(server.hits("/a"), 6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Cache-Control` of a request, `only-if-cached`, and a stream script reads.
#[test]
fn requests_say_how_they_use_the_cache() {
    let server = Server::start(|_| {
        let headers = [
            ("Cache-Control", "max-age=600"),
            ("ETag", "\"1\""),
            ("Content-Type", "a/b"),
        ];
        reply(200, &headers, b"body")
    });
    let fetcher = NetFetcher::new();
    let ask = |mode: CacheMode, control: &str| {
        let mut request = Request {
            cache: mode,
            ..get(server.url("/a"))
        };
        if !control.is_empty() {
            request
                .headers
                .push(("Cache-Control".into(), control.into()));
        }
        let ok = fetcher.fetch(&request).is_ok();
        (ok, server.hits("/a"))
    };
    use CacheMode::{Default, NoStore, OnlyStored, Reload, Stored, Validate};
    assert_eq!(ask(OnlyStored, ""), (false, 0));
    assert_eq!(ask(Default, "no-store"), (true, 1));
    assert_eq!(ask(OnlyStored, ""), (false, 1));
    assert_eq!(ask(Default, ""), (true, 2));
    assert_eq!(ask(OnlyStored, ""), (true, 2));
    assert_eq!(ask(Stored, ""), (true, 2));
    assert_eq!(ask(Default, "max-age=9"), (true, 2));
    assert_eq!(ask(Default, "max-age=0"), (true, 3));
    assert_eq!(ask(Default, "No-Cache"), (true, 4));
    assert_eq!(ask(Validate, ""), (true, 5));
    assert_eq!(ask(Reload, ""), (true, 6));
    assert_eq!(ask(NoStore, ""), (true, 7));
    assert_eq!(ask(Default, ""), (true, 7));
}

/// A server that speaks HTTP/1.1 is not flooded, however many files a page
/// wants from it at once.
#[test]
fn http11_servers_get_six_connections() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NOW: AtomicUsize = AtomicUsize::new(0);
    static MOST: AtomicUsize = AtomicUsize::new(0);
    let server = Server::start(|_| {
        MOST.fetch_max(NOW.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(30));
        NOW.fetch_sub(1, Ordering::SeqCst);
        reply(200, &[("Cache-Control", "no-store")], b"body")
    });
    let fetcher = NetFetcher::new();
    thread::scope(|scope| {
        for i in 0..24 {
            let request = get(server.url(&format!("/{i}")));
            let fetcher = &fetcher;
            scope.spawn(move || assert_eq!(fetcher.fetch(&request).unwrap().body, b"body"));
        }
    });
    let most = MOST.load(Ordering::SeqCst);
    assert!((2..=6).contains(&most), "{most} at once");
}

/// Who wants a file that is on its way waits for that one, if it may be kept.
#[test]
fn files_asked_for_at_once_come_once() {
    let server = Server::start(|req| {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let control = match req.path.as_str() {
            "/kept" => "max-age=60",
            _ => "no-store",
        };
        reply(200, &[("Cache-Control", control)], b"body")
    });
    let fetcher = NetFetcher::new();
    let ask = |path: &str, destination| {
        thread::scope(|scope| {
            for _ in 0..5 {
                let request = Request::from_browser(server.url(path), destination);
                let fetcher = &fetcher;
                scope.spawn(move || assert_eq!(fetcher.fetch(&request).unwrap().body, b"body"));
            }
        });
        server.hits(path)
    };
    assert_eq!(ask("/kept", Destination::Script), 1);
    assert_eq!(ask("/not-kept", Destination::Image), 5);
}

/// Films that are paused do not keep a page from its files.
#[test]
fn open_ended_bodies_take_no_place() {
    struct Paused(
        std::sync::mpsc::Sender<()>,
        Arc<(Mutex<bool>, std::sync::Condvar)>,
    );
    impl lumen_common::net::FetchStream for Paused {
        fn head(&mut self, _: lumen_common::net::ResponseHead) -> bool {
            self.0.send(()).unwrap();
            let goes_on = self.1.0.lock().unwrap();
            drop(self.1.1.wait_while(goes_on, |goes_on| !*goes_on));
            false
        }
        fn chunk(&mut self, _: &[u8]) -> bool {
            false
        }
    }
    let server = Server::start(|_| reply(200, &[("Cache-Control", "no-store")], b"body"));
    let fetcher = NetFetcher::new();
    let play = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let (paused, films) = std::sync::mpsc::channel();
    let took = thread::scope(|scope| {
        for i in 0..6 {
            let mut film = get(server.url(&format!("/film{i}")));
            film.unbounded = true;
            let mut out = Paused(paused.clone(), play.clone());
            let fetcher = &fetcher;
            scope.spawn(move || fetcher.fetch_stream(&film, &mut out));
        }
        (0..6).for_each(|_| films.recv().unwrap());
        let started = std::time::Instant::now();
        fetcher.fetch(&get(server.url("/style"))).unwrap();
        let took = started.elapsed();
        *play.0.lock().unwrap() = true;
        play.1.notify_all();
        took
    });
    // (A place would be given after half a minute at the latest.)
    assert!(took < std::time::Duration::from_secs(20), "{took:?}");
}

/// A fetcher with a list, whose user may switch it off.
fn shielded(rules: &str) -> (NetFetcher, Arc<PermissionStore>) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("lumen-net-{}-{n}.bin", std::process::id()));
    std::fs::write(&path, lumen_blocker::compile(&[rules]).0).unwrap();
    let blocker = lumen_blocker::Blocker::with_list(lumen_blocker::List::open(&path).unwrap());
    let sites = PermissionStore::in_memory();
    let prefs = Arc::new(EnginePrefs::new(lumen_common::prefs::Prefs {
        block_ads: true,
        ..Default::default()
    }));
    let fetcher = NetFetcher::new()
        .with_prefs(prefs)
        .with_blocker(blocker, Arc::clone(&sites));
    (fetcher, sites)
}

#[test]
fn blocked_requests_never_leave() {
    let server = Server::start(|seen| match seen.path.as_str() {
        "/go" => {
            b"HTTP/1.1 302 Found\r\nLocation: /ads/sent-on\r\nContent-Length: 0\r\n\r\n".to_vec()
        }
        _ => b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 2\r\n\r\nok".to_vec(),
    });
    let (fetcher, sites) = shielded(
        "/ads/*\n/stub.js$script,redirect=noopjs\n/page$csp=frame-src 'none'\n@@/ads/fine^\n/socket$websocket\n/pop$popup",
    );
    let top = server.url("/page");
    let page = Client::top(top.clone());
    let ask = |path: &str, destination| {
        let request = Request::from_client(server.url(path), destination, &page);
        fetcher.fetch(&request)
    };
    let refused = Err(Error::Blocked(lumen_common::blocking::REFUSAL.to_owned()));
    let document = fetcher
        .fetch(&Request::from_browser(top.clone(), Destination::Document))
        .unwrap();
    assert_eq!(
        document.header("content-security-policy"),
        Some("frame-src 'none'")
    );

    assert_eq!(ask("/ads/a.js", Destination::Script), refused);
    assert_eq!(server.hits("/ads/a.js"), 0);
    // Not by a detour either.
    assert_eq!(ask("/go", Destination::Image), refused);
    assert_eq!(server.hits("/ads/sent-on"), 0);
    assert!(ask("/ads/fine", Destination::Image).is_ok());
    let stub = ask("/stub.js", Destination::Script).unwrap();
    assert!(stub.status == 200 && stub.content_type().unwrap().starts_with("text/javascript"));
    assert_eq!(server.hits("/stub.js"), 0);
    assert_eq!(fetcher.blocked_on(&top), 3);
    let mut socket = server.url("/socket");
    socket.set_scheme("ws").unwrap();
    let request = lumen_common::net::WebSocketRequest {
        url: socket,
        protocols: Vec::new(),
        client: page.clone(),
        waker: None,
    };
    assert!(matches!(fetcher.websocket(request), Err(Error::Blocked(_))));
    assert!(fetcher.blocks_popup(&server.url("/pop"), &top));
    assert!(!fetcher.blocks_popup(&server.url("/other"), &top));
    assert_eq!(fetcher.blocked_on(&top), 5);

    // What the user opens goes, and a new visit counts from nothing.
    let own = Request::from_browser(server.url("/ads/mine"), Destination::Document);
    assert!(fetcher.fetch(&own).is_ok());
    let again = Request::from_browser(top.clone(), Destination::Document);
    fetcher.fetch(&again).unwrap();
    assert_eq!(fetcher.blocked_on(&top), 0);

    // Off for this site.
    let origin = top.origin().ascii_serialization();
    sites.set(&origin, PermissionName::Ads, Setting::Block);
    assert!(ask("/ads/a.js", Destination::Script).is_ok());
    assert!(fetcher.hidden(&top, &top).is_none());
    sites.set(&origin, PermissionName::Ads, Setting::Ask);
    assert_eq!(ask("/ads/b.js", Destination::Script), refused);
}
