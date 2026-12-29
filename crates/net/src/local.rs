//! Synthetic responses for `data:`, `file:` and `about:` URLs (status 200).

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use lumen_common::net::{
    Method, Request, Response, ResponseHead, Tainting, mime_from_extension,
};
use lumen_common::{Error, Result, Url};

use crate::sniff::sniff;
use crate::{BODY_LIMIT, without_fragment};

/// Built-in `about:newtab` page.
const NEWTAB_HTML: &str = "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>New Tab</title>\n\
<style>body{font-family:sans-serif;background:#f4f5f7;color:#333;margin:0}\
main{max-width:40em;margin:20vh auto 0;text-align:center}\
h1{font-weight:300;font-size:3em;margin:0 0 .3em}p{color:#777}</style></head>\n\
<body><main><h1>Lumen</h1><p>Type an address in the bar above to start browsing.</p></main></body></html>\n";

fn synthetic(url: &Url, content_type: &str, body: Vec<u8>) -> Response {
    let headers = vec![
        ("Content-Type".to_owned(), content_type.to_owned()),
        ("Content-Length".to_owned(), body.len().to_string()),
    ];
    Response {
        url: url.clone(),
        status: 200,
        headers,
        body,
        tainting: Tainting::Basic,
    }
}

/// Strip the body for `HEAD` requests (headers stay as for `GET`).
fn finish(request: &Request, mut response: Response) -> Response {
    if request.method == Method::Head {
        response.body = Vec::new();
    }
    response
}

/// `about:blank` (empty HTML document) and `about:newtab`.
pub(crate) fn fetch_about(request: &Request) -> Result<Response> {
    let url = &request.url;
    let body = match url.path() {
        "blank" => Vec::new(),
        "newtab" => NEWTAB_HTML.as_bytes().to_vec(),
        _ => return Err(Error::UnsupportedScheme(without_fragment(url).to_owned())),
    };
    Ok(finish(
        request,
        synthetic(url, "text/html; charset=utf-8", body),
    ))
}

/// `data:[<mediatype>][;base64],<data>` per the WHATWG Fetch "data: URL
/// processor" (percent-decoding, forgiving base64, default
/// `text/plain;charset=US-ASCII`).
pub(crate) fn fetch_data(request: &Request) -> Result<Response> {
    let url = &request.url;
    let input = &without_fragment(url)["data:".len()..];
    let (meta, data) = input
        .split_once(',')
        .ok_or_else(|| Error::InvalidUrl("data: URL without ','".to_owned()))?;
    let meta = meta.trim_matches(|c: char| c.is_ascii_whitespace());

    let mut body = percent_decode(data.as_bytes());
    let mut mime = meta;
    if let Some(semi) = meta.rfind(';') {
        let param = meta[semi + 1..].trim_matches(|c: char| c.is_ascii_whitespace());
        if param.eq_ignore_ascii_case("base64") {
            body = forgiving_base64(&body)
                .ok_or_else(|| Error::Decode("invalid base64 in data: URL".to_owned()))?;
            mime = meta[..semi].trim_end_matches(|c: char| c.is_ascii_whitespace());
        }
    }
    if body.len() > BODY_LIMIT {
        return Err(Error::TooLarge);
    }
    let mime = if mime.starts_with(';') {
        format!("text/plain{mime}")
    } else if mime.is_empty() || !mime.contains('/') {
        "text/plain;charset=US-ASCII".to_owned()
    } else {
        mime.to_owned()
    };
    Ok(finish(request, synthetic(url, &mime, body)))
}

pub(crate) use lumen_common::net::percent_decode;

/// WHATWG forgiving-base64 decode.
fn forgiving_base64(input: &[u8]) -> Option<Vec<u8>> {
    let mut data: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();
    if data.len().is_multiple_of(4) {
        if data.ends_with(b"==") {
            data.truncate(data.len() - 2);
        } else if data.ends_with(b"=") {
            data.truncate(data.len() - 1);
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for b in data {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `file:` URLs: file contents with a MIME type from the extension (sniffed
/// when unknown); directories produce a simple HTML listing.
pub(crate) fn fetch_file(request: &Request) -> Result<Response> {
    let url = &request.url;
    let path = url
        .to_file_path()
        .map_err(|()| Error::InvalidUrl(format!("not a local file path: {url}")))?;
    let meta = fs::metadata(&path)?;
    if meta.is_dir() {
        let html = directory_listing(&path)?;
        return Ok(finish(
            request,
            synthetic(url, "text/html; charset=utf-8", html.into_bytes()),
        ));
    }
    let known = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(mime_from_extension);
    // The player of a film's own document reads the file itself.
    if let Some(divert) = &request.divert
        && let Some(mime) = known.filter(|m| m.starts_with("video/") || m.starts_with("audio/"))
    {
        let mut response = synthetic(url, mime, Vec::new());
        response.headers[1].1 = meta.len().to_string();
        let head = ResponseHead {
            url: response.url,
            status: response.status,
            headers: response.headers,
            tainting: response.tainting,
        };
        if (divert.0)(&head).is_some() {
            return Err(Error::Diverted);
        }
    }
    if let Some(range) = asked_range(request, meta.len()) {
        let mime = known.unwrap_or("application/octet-stream");
        let Some((from, len)) = range else {
            return Ok(unsatisfiable(url, meta.len()));
        };
        let mut body = Vec::with_capacity(len);
        let mut file = fs::File::open(&path)?;
        file.seek(SeekFrom::Start(from))?;
        file.take(len as u64).read_to_end(&mut body)?;
        if body.is_empty() {
            return Ok(unsatisfiable(url, from));
        }
        return Ok(finish(request, partial(url, mime, body, from, meta.len())));
    }
    if meta.len() > BODY_LIMIT as u64 {
        return Err(Error::TooLarge);
    }
    let mut body = Vec::with_capacity(meta.len() as usize);
    fs::File::open(&path)?
        .take(BODY_LIMIT as u64 + 1)
        .read_to_end(&mut body)?;
    if body.len() > BODY_LIMIT {
        return Err(Error::TooLarge);
    }
    let mime = known.unwrap_or_else(|| sniff(&body));
    Ok(finish(request, synthetic(url, mime, body)))
}

/// Bytes kept in memory under a `blob:` address.
pub(crate) fn fetch_bytes(request: &Request, mime: &str, bytes: &[u8]) -> Response {
    let url = &request.url;
    let total = bytes.len() as u64;
    let response = match asked_range(request, total) {
        None => synthetic(url, mime, bytes.to_vec()),
        Some(None) => unsatisfiable(url, total),
        Some(Some((from, len))) => {
            let start = from as usize;
            partial(url, mime, bytes[start..start + len].to_vec(), from, total)
        }
    };
    finish(request, response)
}

/// Where the one range `request` asks for starts and how long it is, at most
/// what a body may have; `Some(None)`: there is nothing at it.
fn asked_range(request: &Request, total: u64) -> Option<Option<(u64, usize)>> {
    let (_, value) = (request.headers.iter()).find(|(n, _)| n.eq_ignore_ascii_case("range"))?;
    let (from, to) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    let (from, end) = match (from.parse::<u64>(), to.parse::<u64>()) {
        (Ok(from), Ok(to)) if to >= from => (from, to.saturating_add(1).min(total)),
        (Ok(from), Err(_)) if to.is_empty() => (from, total),
        (Err(_), Ok(last)) if from.is_empty() => (total.saturating_sub(last), total),
        _ => return None,
    };
    Some((from < end).then(|| (from, (end - from).min(BODY_LIMIT as u64) as usize)))
}

fn partial(url: &Url, mime: &str, body: Vec<u8>, from: u64, total: u64) -> Response {
    let range = format!("bytes {from}-{}/{total}", from + body.len() as u64 - 1);
    let mut response = synthetic(url, mime, body);
    response.status = 206;
    (response.headers).push(("Content-Range".to_owned(), range));
    response
}

fn unsatisfiable(url: &Url, total: u64) -> Response {
    let mut response = synthetic(url, "text/plain", Vec::new());
    response.status = 416;
    (response.headers).push(("Content-Range".to_owned(), format!("bytes */{total}")));
    response
}

fn directory_listing(dir: &Path) -> Result<String> {
    let mut entries: Vec<(bool, String, String)> = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(href) = Url::from_file_path(entry.path()) else {
            continue;
        };
        let mut href = String::from(href);
        if is_dir {
            href.push('/');
        }
        entries.push((is_dir, name, href));
    }
    // Directories first, then case-insensitive by name.
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });

    let title = escape_html(&dir.to_string_lossy());
    let mut html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>Index of {title}</title></head>\n\
         <body><h1>Index of {title}</h1>\n<ul>\n"
    );
    if let Some(parent) = dir.parent()
        && let Ok(href) = Url::from_file_path(parent)
    {
        html.push_str(&format!(
            "<li><a href=\"{}/\">..</a></li>\n",
            escape_html(href.as_str().trim_end_matches('/'))
        ));
    }
    for (is_dir, name, href) in &entries {
        let slash = if *is_dir { "/" } else { "" };
        html.push_str(&format!(
            "<li><a href=\"{}\">{}{slash}</a></li>\n",
            escape_html(href),
            escape_html(name)
        ));
    }
    html.push_str("</ul></body></html>\n");
    Ok(html)
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::net::Destination;

    fn get(url: &str) -> Request {
        Request::get(Url::parse(url).unwrap(), Destination::Document)
    }

    #[test]
    fn base64_variants() {
        assert_eq!(forgiving_base64(b"aGVsbG8=").unwrap(), b"hello");
        assert_eq!(forgiving_base64(b"aGVsbG8").unwrap(), b"hello");
        assert_eq!(forgiving_base64(b"aGVs bG8=\n").unwrap(), b"hello");
        assert_eq!(forgiving_base64(b"").unwrap(), b"");
        assert!(forgiving_base64(b"a").is_none());
        assert!(forgiving_base64(b"aGV*").is_none());
    }

    #[test]
    fn percent_decoding_keeps_malformed_escapes() {
        assert_eq!(percent_decode(b"a%20b%zz%4"), b"a b%zz%4");
    }

    /// Codex icons on Wikipedia: unencoded markup with `%23` for `#`.
    #[test]
    fn svg_data_url_with_raw_markup() {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="%23000"><path d="m16.7 8-6 6H9.3l-6-6 1.4-1.4 5.3 5.3 5.3-5.3z"/></svg>"#;
        let r = fetch_data(&get(&format!("data:image/svg+xml;utf8,{svg}"))).unwrap();
        assert_eq!(r.mime_type().as_deref(), Some("image/svg+xml"));
        assert_eq!(r.body, svg.replace("%23", "#").as_bytes());
    }

    /// Films are read in ranges, whatever the size of the file.
    #[test]
    fn ranges_of_large_files() {
        let path = std::env::temp_dir().join(format!("lumen-range-{}.mp4", std::process::id()));
        let total = BODY_LIMIT as u64 + 100;
        let mut file = fs::File::create(&path).unwrap();
        file.set_len(total).unwrap();
        file.seek(SeekFrom::Start(total - 4)).unwrap();
        std::io::Write::write_all(&mut file, b"last").unwrap();
        drop(file);
        let mut request = get(Url::from_file_path(&path).unwrap().as_str());
        assert!(matches!(fetch_file(&request), Err(Error::TooLarge)));
        let mut ask = |range: String| {
            request.headers = vec![("Range".to_owned(), range)];
            fetch_file(&request).unwrap()
        };
        let end = ask(format!("bytes={}-", total - 4));
        assert_eq!((end.status, &end.body[..]), (206, &b"last"[..]));
        assert_eq!(
            end.header("content-range"),
            Some(format!("bytes {}-{}/{total}", total - 4, total - 1).as_str())
        );
        assert_eq!(ask("bytes=0-1".to_owned()).body, [0, 0]);
        assert_eq!(ask("bytes=-4".to_owned()).body, b"last");
        assert_eq!(ask(format!("bytes={total}-")).status, 416);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn data_urls() {
        let r = fetch_data(&get("data:,Hello%2C%20World%21")).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"Hello, World!");
        assert_eq!(r.content_type(), Some("text/plain;charset=US-ASCII"));

        let r = fetch_data(&get("data:text/html;base64,PGI+aGk8L2I+#frag")).unwrap();
        assert_eq!(r.body, b"<b>hi</b>");
        assert_eq!(r.mime_type().as_deref(), Some("text/html"));
        assert_eq!(r.url.fragment(), Some("frag"));

        let r = fetch_data(&get("data:text/css;charset=utf-8,p%7Bcolor:red%7D")).unwrap();
        assert_eq!(r.body, b"p{color:red}");
        assert_eq!(r.charset(), Some("utf-8"));

        let r = fetch_data(&get("data:;charset=utf-8,x")).unwrap();
        assert_eq!(r.content_type(), Some("text/plain;charset=utf-8"));

        let r = fetch_data(&get("data:image/png ; base64 ,iVBORw0KGgo=")).unwrap();
        assert_eq!(r.body, b"\x89PNG\r\n\x1a\n");
        assert_eq!(r.mime_type().as_deref(), Some("image/png"));

        assert!(matches!(
            fetch_data(&get("data:text/plain")),
            Err(Error::InvalidUrl(_))
        ));
        assert!(matches!(
            fetch_data(&get("data:;base64,a")),
            Err(Error::Decode(_))
        ));
    }

    #[test]
    fn about_urls() {
        let r = fetch_about(&get("about:blank")).unwrap();
        assert_eq!(r.status, 200);
        assert!(r.body.is_empty());
        assert_eq!(r.mime_type().as_deref(), Some("text/html"));

        let r = fetch_about(&get("about:newtab")).unwrap();
        assert!(
            String::from_utf8(r.body)
                .unwrap()
                .contains("<title>New Tab</title>")
        );

        assert!(matches!(
            fetch_about(&get("about:config")),
            Err(Error::UnsupportedScheme(_))
        ));
    }

    #[test]
    fn file_urls() {
        let dir = std::env::temp_dir().join(format!("lumen-net-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub dir")).unwrap();
        fs::write(dir.join("index.html"), b"<p>hello</p>").unwrap();
        fs::write(dir.join("style.CSS"), b"p{}").unwrap();
        fs::write(dir.join("noext"), b"\x89PNG\r\n\x1a\nrest").unwrap();

        let file_url = |name: &str| Url::from_file_path(dir.join(name)).unwrap();
        let fetch = |url: Url| fetch_file(&Request::get(url, Destination::Document));

        let r = fetch(file_url("index.html")).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"<p>hello</p>");
        assert_eq!(r.mime_type().as_deref(), Some("text/html"));

        assert_eq!(
            fetch(file_url("style.CSS")).unwrap().mime_type().as_deref(),
            Some("text/css")
        );
        assert_eq!(
            fetch(file_url("noext")).unwrap().mime_type().as_deref(),
            Some("image/png")
        );

        let listing = fetch(Url::from_directory_path(&dir).unwrap()).unwrap();
        assert_eq!(listing.mime_type().as_deref(), Some("text/html"));
        let html = String::from_utf8(listing.body).unwrap();
        assert!(html.contains(">index.html</a>"), "{html}");
        assert!(html.contains(">sub dir/</a>"), "{html}");
        assert!(html.contains("sub%20dir/\""), "{html}");
        assert!(
            html.find("sub dir/").unwrap() < html.find("index.html").unwrap(),
            "directories first"
        );
        assert!(html.contains(">..</a>"));

        let head = Request {
            method: Method::Head,
            ..Request::get(file_url("index.html"), Destination::Document)
        };
        let r = fetch_file(&head).unwrap();
        assert!(r.body.is_empty());
        assert_eq!(r.header("content-length"), Some("12"));

        assert!(matches!(fetch(file_url("missing.html")), Err(Error::Io(_))));
        fs::remove_dir_all(&dir).unwrap();
    }
}
