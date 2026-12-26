//! Writing text in the encoding of a document: the queries of its links and
//! what its forms send.

use std::borrow::Cow;

use encoding_rs::EncoderResult;
pub use encoding_rs::{Encoding, UTF_8};

/// `text` in `encoding`; what that cannot write becomes `escape` of it.
pub fn encode<'a>(
    encoding: &'static Encoding,
    text: &'a str,
    escape: impl Fn(char) -> String,
) -> Cow<'a, [u8]> {
    let encoding = encoding.output_encoding();
    if encoding == UTF_8 {
        return Cow::Borrowed(text.as_bytes());
    }
    let mut encoder = encoding.new_encoder();
    let mut out = Vec::with_capacity(text.len() + 16);
    let mut rest = text;
    loop {
        let (result, read) =
            encoder.encode_from_utf8_to_vec_without_replacement(rest, &mut out, true);
        rest = &rest[read..];
        match result {
            EncoderResult::InputEmpty => return Cow::Owned(out),
            EncoderResult::OutputFull => out.reserve(rest.len().max(64) * 2),
            EncoderResult::Unmappable(c) => out.extend_from_slice(escape(c).as_bytes()),
        }
    }
}

/// As in a query ("percent-encode after encoding"): `&#1234;`, itself escaped.
pub fn encode_query<'a>(encoding: &'static Encoding, text: &'a str) -> Cow<'a, [u8]> {
    encode(encoding, text, |c| format!("%26%23{}%3B", u32::from(c)))
}

/// As in the body of a form: `&#1234;`.
pub fn encode_html<'a>(encoding: &'static Encoding, text: &'a str) -> Cow<'a, [u8]> {
    encode(encoding, text, |c| format!("&#{};", u32::from(c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_an_encoding_lacks_are_references() {
        let euc = Encoding::for_label(b"euc-jp").unwrap();
        assert_eq!(&*encode_query(euc, "a\u{3042}"), b"a\xA4\xA2");
        assert_eq!(&*encode_query(euc, "\u{5D0}b"), b"%26%231488%3Bb");
        assert_eq!(&*encode_html(euc, "\u{5D0}b"), b"&#1488;b");
        let utf16 = Encoding::for_label(b"utf-16le").unwrap();
        assert_eq!(&*encode_html(utf16, "\u{3042}"), "\u{3042}".as_bytes());
    }
}
