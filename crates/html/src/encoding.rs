//! Character encoding determination (WHATWG HTML "determining the character
//! encoding", reduced to what a non-streaming parser needs):
//! BOM → transport hint → `<meta>` prescan of the first 1024 bytes → UTF-8.

use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252, X_USER_DEFINED};

/// How many bytes the `<meta>` prescan looks at.
const PRESCAN_LIMIT: usize = 1024;

/// The encoding to decode `bytes` with, and how many leading BOM bytes to skip.
pub(crate) fn sniff(bytes: &[u8], charset_hint: Option<&str>) -> (&'static Encoding, usize) {
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        return (enc, bom_len);
    }
    if let Some(enc) = charset_hint.and_then(|h| Encoding::for_label(h.trim().as_bytes())) {
        return (enc, 0);
    }
    if let Some(enc) = prescan(&bytes[..bytes.len().min(PRESCAN_LIMIT)]) {
        return (enc, 0);
    }
    (UTF_8, 0)
}

fn is_space(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn starts_with_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Encoding found by a `<meta>` tag, with the prescan's fix-ups applied.
fn meta_encoding(enc: &'static Encoding) -> &'static Encoding {
    if enc == UTF_16BE || enc == UTF_16LE {
        UTF_8
    } else if enc == X_USER_DEFINED {
        WINDOWS_1252
    } else {
        enc
    }
}

/// WHATWG "prescan a byte stream to determine its encoding". `None` when no
/// usable `<meta>` declaration is found (or the input ends mid-construct).
pub(crate) fn prescan(b: &[u8]) -> Option<&'static Encoding> {
    let mut pos = 0;
    while pos < b.len() {
        let rest = &b[pos..];
        if rest.starts_with(b"<!--") {
            // `<!-->` closes immediately: the `-->` search may overlap `<!--`.
            pos += 2 + find(&rest[2..], b"-->")? + 3;
            continue;
        }
        if starts_with_ci(rest, b"<meta") && rest.get(5).is_some_and(|&c| is_space(c) || c == b'/')
        {
            pos += 6;
            if let Some(enc) = prescan_meta(b, &mut pos)? {
                return Some(enc);
            }
        } else if rest.len() >= 2
            && rest[0] == b'<'
            && (rest[1].is_ascii_alphabetic()
                || (rest[1] == b'/' && rest.get(2).is_some_and(u8::is_ascii_alphabetic)))
        {
            pos += rest.iter().position(|&c| is_space(c) || c == b'>')?;
            while let Got::Attr(..) = get_attribute(b, &mut pos)? {}
        } else if rest.starts_with(b"<!") || rest.starts_with(b"</") || rest.starts_with(b"<?") {
            pos += rest.iter().position(|&c| c == b'>')?;
        }
        pos += 1;
    }
    None
}

/// Attributes of one `<meta>` tag. Outer `None`: input ended (abort the
/// prescan). Inner `None`: this tag declares no usable encoding.
fn prescan_meta(b: &[u8], pos: &mut usize) -> Option<Option<&'static Encoding>> {
    let mut seen: Vec<Vec<u8>> = Vec::new();
    let mut got_pragma = false;
    let mut need_pragma: Option<bool> = None;
    // `Some(None)` = a charset was declared but its label is unknown.
    let mut charset: Option<Option<&'static Encoding>> = None;
    while let Got::Attr(name, value) = get_attribute(b, pos)? {
        if seen.contains(&name) {
            continue;
        }
        match name.as_slice() {
            b"http-equiv" if value == b"content-type" => got_pragma = true,
            b"content" if charset.is_none() => {
                if let Some(enc) = extract_from_content(&value) {
                    charset = Some(Some(enc));
                    need_pragma = Some(true);
                }
            }
            b"charset" => {
                charset = Some(Encoding::for_label(&value));
                need_pragma = Some(false);
            }
            _ => {}
        }
        seen.push(name);
    }
    let found = match need_pragma {
        None => None,
        Some(true) if !got_pragma => None,
        _ => charset.flatten().map(meta_encoding),
    };
    Some(found)
}

enum Got {
    Attr(Vec<u8>, Vec<u8>),
    None,
}

/// WHATWG "get an attribute". Names and values come out ASCII-lowercased.
/// Returns `None` when the input runs out.
fn get_attribute(b: &[u8], pos: &mut usize) -> Option<Got> {
    let at = |p: usize| b.get(p).copied();
    while is_space(at(*pos)?) || at(*pos)? == b'/' {
        *pos += 1;
    }
    if at(*pos)? == b'>' {
        return Some(Got::None);
    }
    let mut name = Vec::new();
    let mut value = Vec::new();
    // Name.
    loop {
        let c = at(*pos)?;
        if c == b'=' && !name.is_empty() {
            *pos += 1;
            break;
        }
        if is_space(c) {
            while is_space(at(*pos)?) {
                *pos += 1;
            }
            if at(*pos)? != b'=' {
                return Some(Got::Attr(name, value));
            }
            *pos += 1;
            break;
        }
        if c == b'/' || c == b'>' {
            return Some(Got::Attr(name, value));
        }
        name.push(c.to_ascii_lowercase());
        *pos += 1;
    }
    // Value.
    while is_space(at(*pos)?) {
        *pos += 1;
    }
    let c = at(*pos)?;
    if c == b'"' || c == b'\'' {
        loop {
            *pos += 1;
            let d = at(*pos)?;
            if d == c {
                *pos += 1;
                return Some(Got::Attr(name, value));
            }
            value.push(d.to_ascii_lowercase());
        }
    }
    if c == b'>' {
        return Some(Got::Attr(name, value));
    }
    loop {
        let d = at(*pos)?;
        if is_space(d) || d == b'>' {
            return Some(Got::Attr(name, value));
        }
        value.push(d.to_ascii_lowercase());
        *pos += 1;
    }
}

/// WHATWG "extracting a character encoding from a meta element" (the
/// `content` attribute of `http-equiv=content-type`).
fn extract_from_content(s: &[u8]) -> Option<&'static Encoding> {
    let mut pos = 0;
    loop {
        pos += find_ci(&s[pos..], b"charset")? + b"charset".len();
        let mut p = pos;
        while s.get(p).copied().is_some_and(is_space) {
            p += 1;
        }
        if s.get(p) != Some(&b'=') {
            continue;
        }
        p += 1;
        while s.get(p).copied().is_some_and(is_space) {
            p += 1;
        }
        let rest = &s[p..];
        let label = match rest.first() {
            Some(&q @ (b'"' | b'\'')) => {
                let end = rest[1..].iter().position(|&c| c == q)?;
                &rest[1..1 + end]
            }
            _ => {
                let end = rest
                    .iter()
                    .position(|&c| is_space(c) || c == b';')
                    .unwrap_or(rest.len());
                &rest[..end]
            }
        };
        return Encoding::for_label(label);
    }
}

fn find_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{SHIFT_JIS, UTF_8, WINDOWS_1252};

    fn scan(s: &str) -> Option<&'static str> {
        prescan(s.as_bytes()).map(Encoding::name)
    }

    #[test]
    fn meta_charset() {
        assert_eq!(scan("<meta charset=windows-1252>"), Some("windows-1252"));
        assert_eq!(scan("<META CHARSET='Shift_JIS'>"), Some("Shift_JIS"));
        assert_eq!(scan("<meta/charset=\"latin1\"/>"), Some("windows-1252"));
        assert_eq!(
            scan("<!doctype html><html><head><meta charset=utf-8>"),
            Some("UTF-8")
        );
    }

    #[test]
    fn meta_http_equiv() {
        let html = "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=shift_jis\">";
        assert_eq!(scan(html), Some("Shift_JIS"));
        let reversed =
            "<meta content='text/html;charset = \"iso-8859-1\"' http-equiv=content-type>";
        assert_eq!(scan(reversed), Some("windows-1252"));
        // `content` without the pragma is ignored.
        assert_eq!(
            scan("<meta content=\"text/html; charset=shift_jis\">"),
            None
        );
    }

    #[test]
    fn meta_fixups_and_failures() {
        assert_eq!(scan("<meta charset=utf-16le>"), Some("UTF-8"));
        assert_eq!(scan("<meta charset=x-user-defined>"), Some("windows-1252"));
        assert_eq!(
            scan("<meta charset=bogus><meta charset=koi8-r>"),
            Some("KOI8-R")
        );
        assert_eq!(
            scan("<meta name=viewport content=width=device-width>"),
            None
        );
    }

    #[test]
    fn skips_comments_and_other_tags() {
        assert_eq!(
            scan("<!-- <meta charset=koi8-r> --><meta charset=windows-1252>"),
            Some("windows-1252")
        );
        assert_eq!(scan("<!--><meta charset=koi8-r>"), Some("KOI8-R"));
        assert_eq!(
            scan("<div title='<meta charset=koi8-r>'><meta charset=gbk>"),
            Some("GBK")
        );
        assert_eq!(
            scan("<!doctype html><?pi?></x><meta charset=gbk>"),
            Some("GBK")
        );
        assert_eq!(scan("<!-- unterminated <meta charset=gbk>"), None);
        assert_eq!(scan("<meta charset=\"gbk"), None);
    }

    #[test]
    fn sniff_order() {
        let bom = b"\xEF\xBB\xBF<meta charset=windows-1252>";
        assert_eq!(sniff(bom, Some("shift_jis")), (UTF_8, 3));
        assert_eq!(sniff(b"\xFF\xFEx\0", None), (UTF_16LE, 2));
        assert_eq!(
            sniff(b"<meta charset=windows-1252>", Some("Shift_JIS")),
            (SHIFT_JIS, 0)
        );
        assert_eq!(
            sniff(b"<meta charset=windows-1252>", Some("no-such")),
            (WINDOWS_1252, 0)
        );
        assert_eq!(sniff(b"<p>hi", None), (UTF_8, 0));
        let mut late = vec![b' '; PRESCAN_LIMIT];
        late.extend_from_slice(b"<meta charset=windows-1252>");
        assert_eq!(sniff(&late, None), (UTF_8, 0));
    }
}
