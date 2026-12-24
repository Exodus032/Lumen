//! A minimal content sniffer used only when no `Content-Type` (or file
//! extension, `lumen_common::net::mime_from_extension`) is known.

/// Sniff a MIME type from the first bytes of a body: image magic numbers,
/// then HTML (WHATWG "text/html" signatures after leading whitespace), then
/// `text/plain` unless the bytes look binary (`application/octet-stream`).
pub(crate) fn sniff(body: &[u8]) -> &'static str {
    const IMAGES: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"BM", "image/bmp"),
        (b"\x00\x00\x01\x00", "image/x-icon"),
        (b"\x00\x00\x02\x00", "image/x-icon"),
    ];
    for (magic, mime) in IMAGES {
        if body.starts_with(magic) {
            return mime;
        }
    }
    if body.len() >= 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP" {
        return "image/webp";
    }
    if body.len() >= 12 && matches!(&body[4..12], b"ftypavif" | b"ftypavis") {
        return "image/avif";
    }

    let head = &body[..body.len().min(1445)];
    let head = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    let start = head
        .iter()
        .position(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .unwrap_or(head.len());
    if looks_like_html(&head[start..]) {
        return "text/html";
    }
    if head.starts_with(b"\xfe\xff") || head.starts_with(b"\xff\xfe") {
        return "text/plain";
    }
    let binary = head
        .iter()
        .any(|&b| matches!(b, 0x00..=0x08 | 0x0b | 0x0e..=0x1a | 0x1c..=0x1f));
    if binary {
        "application/octet-stream"
    } else {
        "text/plain"
    }
}

fn looks_like_html(s: &[u8]) -> bool {
    // Tag names that must be followed by a space or '>' (WHATWG MIME Sniffing §7.1).
    const TAGS: &[&[u8]] = &[
        b"<!DOCTYPE HTML",
        b"<HTML",
        b"<HEAD",
        b"<SCRIPT",
        b"<IFRAME",
        b"<H1",
        b"<DIV",
        b"<FONT",
        b"<TABLE",
        b"<A",
        b"<STYLE",
        b"<TITLE",
        b"<B",
        b"<BODY",
        b"<BR",
        b"<P",
        b"<!--",
    ];
    TAGS.iter().any(|tag| {
        s.len() > tag.len()
            && s[..tag.len()].eq_ignore_ascii_case(tag)
            && (tag == b"<!--" || matches!(s[tag.len()], b' ' | b'>'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_images_html_and_text() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n...."), "image/png");
        assert_eq!(sniff(b"\xff\xd8\xff\xe0"), "image/jpeg");
        assert_eq!(sniff(b"GIF89a.."), "image/gif");
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), "image/webp");
        assert_eq!(sniff(b"\0\0\0\x20ftypavif\0\0\0\0"), "image/avif");
        assert_eq!(sniff(b"  \n<!doctype html><p>hi"), "text/html");
        assert_eq!(sniff(b"<html>"), "text/html");
        assert_eq!(sniff(b"\xef\xbb\xbf<p>x"), "text/html");
        assert_eq!(sniff(b"<!-- c -->"), "text/html");
        assert_eq!(sniff(b"<pre>"), "text/plain");
        assert_eq!(sniff(b"hello world"), "text/plain");
        assert_eq!(sniff(b""), "text/plain");
        assert_eq!(sniff(b"\x00\x01\x02binary"), "application/octet-stream");
    }
}
