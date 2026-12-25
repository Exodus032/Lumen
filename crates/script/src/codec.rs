//! `CompressionStream` / `DecompressionStream` codecs (WHATWG Compression
//! Streams): gzip, zlib-wrapped deflate and raw deflate through flate2.
//!
//! Gzip *compression* uses flate2's writer (it emits the header/trailer);
//! gzip *decompression* strips the header in JavaScript and feeds the raw
//! deflate payload here, because flate2's low-level gzip inflater is behind
//! the `any_zlib` feature while the workspace uses the pure-Rust backend.

use std::io::Write;

use flate2::Compression;
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::{Decompress, FlushDecompress, Status};

/// Most bytes one written chunk may become.
const MAX_OUTPUT: usize = 1 << 29;

pub(crate) enum Codec {
    Enc(Box<Encoder>),
    Dec(Box<Decoder>),
}

pub(crate) enum Encoder {
    Gzip(GzEncoder<Vec<u8>>),
    Zlib(ZlibEncoder<Vec<u8>>),
    Raw(DeflateEncoder<Vec<u8>>),
}

pub(crate) struct Decoder {
    inner: Decompress,
    ended: bool,
}

fn format(format: &str) -> Option<&'static str> {
    match format {
        "gzip" | "deflate" | "deflate-raw" => Some(static_str(format)),
        _ => None,
    }
}

fn static_str(s: &str) -> &'static str {
    match s {
        "gzip" => "gzip",
        "deflate" => "deflate",
        _ => "deflate-raw",
    }
}

pub(crate) fn compressor(format_name: &str) -> Option<Codec> {
    let level = Compression::default();
    let enc = match format(format_name)? {
        "gzip" => Encoder::Gzip(GzEncoder::new(Vec::new(), level)),
        "deflate" => Encoder::Zlib(ZlibEncoder::new(Vec::new(), level)),
        _ => Encoder::Raw(DeflateEncoder::new(Vec::new(), level)),
    };
    Some(Codec::Enc(Box::new(enc)))
}

pub(crate) fn decompressor(format_name: &str) -> Option<Codec> {
    let inner = match format(format_name)? {
        // gzip: the JavaScript side strips the 10+ byte header; the raw
        // deflate payload is inflated here (the trailing CRC/size is simply
        // left unread once `StreamEnd` is reported).
        "gzip" | "deflate-raw" => Decompress::new(false),
        _ => Decompress::new(true),
    };
    Some(Codec::Dec(Box::new(Decoder {
        inner,
        ended: false,
    })))
}

impl Encoder {
    fn write(&mut self, input: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Encoder::Gzip(e) => {
                e.write_all(input).map_err(|e| e.to_string())?;
                e.flush().map_err(|e| e.to_string())?;
                Ok(std::mem::take(e.get_mut()))
            }
            Encoder::Zlib(e) => {
                e.write_all(input).map_err(|e| e.to_string())?;
                e.flush().map_err(|e| e.to_string())?;
                Ok(std::mem::take(e.get_mut()))
            }
            Encoder::Raw(e) => {
                e.write_all(input).map_err(|e| e.to_string())?;
                e.flush().map_err(|e| e.to_string())?;
                Ok(std::mem::take(e.get_mut()))
            }
        }
    }

    fn finish(self) -> Result<Vec<u8>, String> {
        match self {
            Encoder::Gzip(e) => e.finish().map_err(|e| e.to_string()),
            Encoder::Zlib(e) => e.finish().map_err(|e| e.to_string()),
            Encoder::Raw(e) => e.finish().map_err(|e| e.to_string()),
        }
    }
}

impl Decoder {
    fn write(&mut self, input: &[u8], finish: bool) -> Result<Vec<u8>, String> {
        if self.ended {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut pos = 0usize;
        loop {
            let mut buf = vec![0u8; 16 * 1024];
            let before_in = self.inner.total_in();
            let before_out = self.inner.total_out();
            let flush = if finish {
                FlushDecompress::Finish
            } else {
                FlushDecompress::None
            };
            let status = self
                .inner
                .decompress(&input[pos..], &mut buf, flush)
                .map_err(|e| e.to_string())?;
            let consumed = (self.inner.total_in() - before_in) as usize;
            let produced = (self.inner.total_out() - before_out) as usize;
            pos += consumed;
            if out.len() > MAX_OUTPUT {
                return Err("The decompressed chunk is too large.".to_owned());
            }
            out.extend_from_slice(&buf[..produced]);
            if status == Status::StreamEnd {
                self.ended = true;
                break;
            }
            // No progress: the available input is exhausted (or the output
            // buffer was full and was drained above); stop for this call.
            if produced == 0 && consumed == 0 {
                break;
            }
        }
        Ok(out)
    }
}

impl Codec {
    /// Feed `input`, returning whatever the codec produced now.
    pub(crate) fn write(&mut self, input: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Codec::Enc(e) => e.write(input),
            Codec::Dec(d) => d.write(input, false),
        }
    }

    /// Flush the codec and release it; returns the final bytes.
    pub(crate) fn finish(self) -> Result<Vec<u8>, String> {
        match self {
            Codec::Enc(e) => e.finish(),
            Codec::Dec(mut d) => d.write(&[], true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(format: &str, data: &[u8]) {
        let mut enc = compressor(format).unwrap();
        let mut packed = Vec::new();
        for chunk in data.chunks(7) {
            packed.extend(enc.write(chunk).unwrap());
        }
        packed.extend(enc.finish().unwrap());
        // Gzip *decompression* receives the header-stripped raw deflate
        // payload from JavaScript (flate2's gzip inflater is `any_zlib`).
        let payload = if format == "gzip" {
            &packed[10..]
        } else {
            &packed[..]
        };
        let mut dec = decompressor(format).unwrap();
        let mut out = Vec::new();
        for chunk in payload.chunks(5) {
            out.extend(dec.write(chunk).unwrap());
        }
        out.extend(dec.finish().unwrap());
        assert_eq!(out, data, "{format}");
    }

    #[test]
    fn all_formats_roundtrip_incrementally() {
        let data = b"the quick brown fox jumps over the lazy dog, \xff\x00\x80 binary".repeat(20);
        for f in ["gzip", "deflate", "deflate-raw"] {
            eprintln!("format {f}");
            roundtrip(f, &data);
        }
        eprintln!("format gzip empty");
        roundtrip("gzip", b"");
    }
}
