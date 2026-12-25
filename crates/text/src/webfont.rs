//! Web font file decoding: WOFF (zlib, via `wuff` + flate2) and WOFF2
//! (brotli + glyf/loca transforms, via `wuff` with the `brotli-decompressor`
//! ureq already links) to plain sfnt data that fontdb/skrifa read. Plain
//! TrueType/OpenType/collection files pass through without a copy.

#[cfg(windows)]
use std::sync::{Arc, OnceLock};

#[cfg(windows)]
use lumen_sandbox::{
    Failure,
    broker::{Broker, Session},
    channel::Answerer,
    question::FONT,
};

/// Largest decoded font accepted (the biggest CJK web fonts are ≈ 20 MB).
const MAX_FONT_BYTES: usize = 32 << 20;

/// Compressed fonts are unpacked in a process without rights from now on
/// (`broker`: [`lumen_sandbox::Role::Pictures`]).
#[cfg(windows)]
pub fn isolate(broker: Arc<Broker>) {
    let _ = ISOLATED.set(broker);
}

#[cfg(windows)]
static ISOLATED: OnceLock<Arc<Broker>> = OnceLock::new();

/// The sfnt bytes of the font file `data`.
pub(crate) fn decode(data: Vec<u8>) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    if let Some(broker) = ISOLATED.get()
        && data.starts_with(b"wOF")
    {
        return broker
            .ask(|session| ask(session, &data))
            .map_err(|e| e.to_string())?;
    }
    unpack(data)
}

/// `Ok` answers carry the font as pixels, the others say why not.
#[cfg(windows)]
fn ask(session: &mut Session, data: &[u8]) -> Result<Result<Vec<u8>, String>, Failure> {
    let answer = session.ask(FONT, &[], data)?;
    match (answer.tag, answer.pixels) {
        (0, 1..=MAX_FONT_BYTES) => {
            let mut font = Vec::new();
            session.pixels(answer.pixels, &mut font)?;
            Ok(Ok(font))
        }
        (1, 0) => Ok(Err(String::from_utf8_lossy(&answer.body).into_owned())),
        _ => Err(session.distrust()),
    }
}

/// The helper's side of [`FONT`].
#[cfg(windows)]
pub fn answer(data: Vec<u8>, to: &mut Answerer) -> std::io::Result<()> {
    match unpack(data) {
        Ok(font) => to.answer(0, Vec::new(), &[&font]),
        Err(why) => to.answer(1, why.into_bytes(), &[]),
    }
}

/// Sniffed by the signature.
fn unpack(data: Vec<u8>) -> Result<Vec<u8>, String> {
    let sfnt = match data.get(..4) {
        Some(b"wOF2") => wuff::decompress_woff2_with_custom_brotli(&data, &mut brotli)
            .map_err(|e| format!("invalid WOFF2 font: {e}"))?,
        Some(b"wOFF") => {
            wuff::decompress_woff1(&data).map_err(|e| format!("invalid WOFF font: {e}"))?
        }
        Some([0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf") => data,
        _ => return Err("not a font file (unknown signature)".to_owned()),
    };
    if sfnt.len() > MAX_FONT_BYTES {
        return Err(format!("font too large ({} bytes)", sfnt.len()));
    }
    Ok(sfnt)
}

fn brotli(input: &[u8], expected: usize) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut out = Vec::with_capacity(expected.min(MAX_FONT_BYTES));
    brotli_decompressor::BrotliDecompress(&mut &input[..], &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn rejects_non_fonts_and_passes_sfnt_through() {
        assert!(decode(b"<!doctype html>".to_vec()).is_err());
        assert!(decode(Vec::new()).is_err());
        assert!(decode(b"wOF2 truncated".to_vec()).is_err());
        assert!(decode(b"wOFF truncated".to_vec()).is_err());
        let ttf = vec![0, 1, 0, 0, 0, 0];
        assert_eq!(decode(ttf.clone()).unwrap(), ttf);
    }
}
