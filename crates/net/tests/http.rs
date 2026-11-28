//! Integration tests against an in-process HTTP/1.1 server on 127.0.0.1 (no
//! internet access needed).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use lumen_common::net::{CacheMode, Destination, Fetcher, Method, Request};
use lumen_common::{Error, Url};
use lumen_net::{BODY_LIMIT, NetFetcher, USER_AGENT};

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
    Request::get(url, Destination::Document)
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
    assert_eq!(seen.header("user-agent"), Some(USER_AGENT));
    assert!(seen.header("accept").unwrap().starts_with("text/html"));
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

#[test]
fn gzip_and_brotli_bodies_are_decoded() {
    let text = b"Hello, compressed world! Hello, compressed world!";
    let gz = gzip_stored(text);
    let br = brotli_uncompressed(text);
    let server = Server::start(move |req| match req.path.as_str() {
        "/gz" => reply(
            200,
            &[("Content-Type", "text/plain"), ("Content-Encoding", "gzip")],
            &gz,
        ),
        _ => reply(
            200,
            &[("Content-Type", "text/plain"), ("Content-Encoding", "br")],
            &br,
        ),
    });
    let fetcher = NetFetcher::new();
    for path in ["/gz", "/br"] {
        let res = fetcher.fetch(&get(server.url(path))).unwrap();
        assert_eq!(res.body, text, "{path}");
        assert_eq!(res.header("content-encoding"), None, "{path}");
    }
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
        Err(Error::Network(_))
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
    let host = server.base.trim_start_matches("http://").to_owned();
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
        },
    ]);
    assert_eq!(n, 2);

    let req = Request::get(server.url("/set"), Destination::Document);
    fetcher.fetch(&req).unwrap();
    let sent = server.last("/set").header("cookie").unwrap_or_default().to_owned();
    assert!(sent.contains("session=abc"), "{sent}");
    assert!(sent.contains("temp=x"), "{sent}");

    fetcher.save_cookies();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("session\tabc"), "{saved}");
    assert!(!saved.contains("temp"), "{saved}");

    // A fresh fetcher on the same file sends the persisted cookie.
    let again = NetFetcher::with_cookie_file(path.clone());
    again.fetch(&req).unwrap();
    let sent = server.last("/set").header("cookie").unwrap_or_default().to_owned();
    assert!(sent.contains("session=abc"), "{sent}");
    assert!(!sent.contains("temp=x"), "{sent}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn imported_domain_cookie_is_intercepted_by_a_sibling_host() {
    use lumen_net::CookieIn;
    // localhost reaches 127.0.0.1, so a Domain=localhost cookie must travel.
    let server = Server::start(|_| b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".to_vec());
    let fetcher = NetFetcher::new();
    let n = fetcher.import_cookies(&[CookieIn {
        domain: "localhost".into(),
        domain_suffixed: true,
        path: "/".into(),
        name: "shared".into(),
        value: "v".into(),
        expires: None,
        secure: false,
        http_only: false,
    }]);
    assert_eq!(n, 1);
    let url = server.url("/").as_str().replace("127.0.0.1", "localhost");
    let req = Request::get(Url::parse(&url).unwrap(), Destination::Document);
    fetcher.fetch(&req).unwrap();
    assert_eq!(server.last("/").header("cookie"), Some("shared=v"));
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
        },
    ]);

    let url = |s: &str| Url::parse(s).unwrap();
    assert_eq!(
        fetcher.document_cookies(&url("http://example.test/app/page")),
        "scoped=1"
    );
    assert_eq!(
        fetcher.document_cookies(&url("https://example.test/app")),
        "scoped=1; tls=4"
    );
    assert_eq!(
        fetcher.document_cookies(&url("http://example.test/other")),
        ""
    );
}

#[test]
fn script_written_cookie_reaches_the_jar() {
    let fetcher = NetFetcher::new();
    let url = Url::parse("https://example.test/deep/page").unwrap();
    // No Path attribute: the document's directory becomes the default path.
    fetcher.set_document_cookie(&url, "theme=dark");
    assert_eq!(fetcher.document_cookies(&url), "theme=dark");
    let other = Url::parse("https://example.test/elsewhere").unwrap();
    assert_eq!(fetcher.document_cookies(&other), "");
    // A set with the same name replaces in place, and Max-Age makes it expire.
    fetcher.set_document_cookie(&url, "theme=light");
    assert_eq!(fetcher.document_cookies(&url), "theme=light");
    fetcher.set_document_cookie(&url, "theme=gone; Max-Age=0");
    assert_eq!(fetcher.document_cookies(&url), "");
}
