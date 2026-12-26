//! `TextDecoder`: the decoders of the Encoding Standard.

use encoding_rs::{Decoder, DecoderResult, Encoding};
use rquickjs::{Array, Ctx, Function, IntoJs, Object, Result, TypedArray, Value};

/// `textDecoder(label, fatal, ignoreBOM)`: `null` for a label of no encoding,
/// else its name and `decode(bytes, stream)`, which answers `null` for an
/// error with `fatal`.
#[allow(unsafe_code)]
pub(crate) fn install<'js>(ctx: &Ctx<'js>, natives: &Object<'js>) -> Result<()> {
    let make = |ctx: Ctx<'js>, label: String, fatal: bool, keep_bom: bool| -> Result<Value<'js>> {
        let Some(encoding) = Encoding::for_label_no_replacement(label.as_bytes()) else {
            return Ok(Value::new_null(ctx));
        };
        let mut running: Option<Decoder> = None;
        let decode = move |ctx: Ctx<'js>, bytes: Value<'js>, stream: bool| -> Result<Value<'js>> {
            let bytes = TypedArray::<u8>::from_value(bytes)?;
            // SAFETY: no script runs, so nothing resizes, detaches or writes the
            // buffer, until the decoder is done with the bytes.
            let bytes: &[u8] = unsafe { bytes.as_bytes() }.unwrap_or(&[]);
            // Most text is whole and UTF-8.
            if running.is_none()
                && !stream
                && encoding == encoding_rs::UTF_8
                && !bytes.starts_with(&[0xEF, 0xBB, 0xBF])
                && let Ok(text) = std::str::from_utf8(bytes)
            {
                return text.into_js(&ctx);
            }
            let decoder = running.get_or_insert_with(|| {
                if keep_bom {
                    encoding.new_decoder_without_bom_handling()
                } else {
                    encoding.new_decoder_with_bom_removal()
                }
            });
            let text = decode_all(decoder, bytes, fatal, !stream);
            if !stream || text.is_none() {
                running = None;
            }
            match text {
                Some(text) => text.into_js(&ctx),
                None => Ok(Value::new_null(ctx)),
            }
        };
        let decode = rquickjs::prelude::MutFn::from(decode);
        let out = Array::new(ctx.clone())?;
        out.set(0, encoding.name().to_ascii_lowercase())?;
        out.set(1, Function::new(ctx, decode)?)?;
        Ok(out.into_value())
    };
    natives.set("textDecoder", Function::new(ctx.clone(), make)?)
}

/// `None`: an error, and those are not replaced.
fn decode_all(decoder: &mut Decoder, bytes: &[u8], fatal: bool, last: bool) -> Option<String> {
    let mut out = String::with_capacity(bytes.len() + 16);
    let mut rest = bytes;
    loop {
        let (full, read) = if fatal {
            let (result, read) = decoder.decode_to_string_without_replacement(rest, &mut out, last);
            match result {
                DecoderResult::Malformed(..) => return None,
                DecoderResult::InputEmpty => (false, read),
                DecoderResult::OutputFull => (true, read),
            }
        } else {
            let (result, read, _) = decoder.decode_to_string(rest, &mut out, last);
            (result == encoding_rs::CoderResult::OutputFull, read)
        };
        rest = &rest[read..];
        if !full {
            return Some(out);
        }
        out.reserve(rest.len().max(16) * 3);
    }
}
