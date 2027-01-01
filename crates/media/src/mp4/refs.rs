//! Which coded pictures no other picture is predicted from: on the way to a
//! position, those in front of it need not be decoded.

use super::hevc::units;
use super::moov::Codec;

/// Whether `data`, a sample of `codec`, can be left out without a trace in
/// the others. (`false`: it cannot, or nobody knows.)
pub fn is_disposable(codec: &Codec, data: &[u8]) -> bool {
    let (nal_len, disposable): (u8, &dyn Fn(&[u8]) -> Option<bool>) = match codec {
        // (Parameter sets count for what follows.)
        Codec::Avc { nal_len, .. } => (*nal_len, &|unit| match unit[0] & 31 {
            1 => Some(unit[0] >> 5 & 3 == 0),
            2..=5 | 7 | 8 | 13 | 15 | 19 | 20 => Some(false),
            _ => None,
        }),
        Codec::Hevc {
            headers, nal_len, ..
        } => {
            let Some(top) = top_layer(headers) else {
                return false;
            };
            (*nal_len, &move |unit| match unit[0] >> 1 & 63 {
                // (Pictures of higher layers may refer to it.)
                kind @ 0..16 => {
                    Some(kind % 2 == 0 && unit.get(1).is_some_and(|b| (b & 7) == top + 1))
                }
                16..40 => Some(false),
                _ => None,
            })
        }
        _ => return false,
    };
    let mut pictures = units(data, nal_len).filter_map(disposable).peekable();
    pictures.peek().is_some() && pictures.all(|disposable| disposable)
}

/// The highest temporal layer, from the SPS among Annex B `headers`.
fn top_layer(headers: &[u8]) -> Option<u8> {
    const SPS: u8 = 33;
    let at = headers
        .windows(5)
        .position(|w| w[..4] == [0, 0, 0, 1] && w[4] >> 1 & 63 == SPS)?;
    headers.get(at + 6).map(|b| b >> 1 & 7)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avc() -> Codec {
        Codec::Avc {
            sps: Vec::new(),
            pps: Vec::new(),
            nal_len: 2,
        }
    }

    #[test]
    fn only_pictures_nobody_refers_to_are_disposable() {
        // A message and two slices that nothing refers to.
        assert!(is_disposable(&avc(), &[0, 1, 6, 0, 2, 0x01, 9, 0, 1, 0x01]));
        // One slice is referred to; an IDR picture; a parameter set; nothing.
        for data in [
            &[0, 1, 0x01, 0, 1, 0x21][..],
            &[0, 1, 0x65],
            &[0, 1, 0x68, 0, 1, 0x01],
            &[0, 1, 6],
            &[],
        ] {
            assert!(!is_disposable(&avc(), data), "{data:?}");
        }
    }

    #[test]
    fn pictures_of_lower_layers_are_kept() {
        let hevc = |layers: u8| Codec::Hevc {
            headers: [&[0, 0, 0, 1, 33 << 1, 1, layers << 1][..], &[0; 4]].concat(),
            nal_len: 1,
            profile: 1,
            chroma: 1,
            depth: 8,
            width: 64,
            height: 64,
            colour: Default::default(),
        };
        // TRAIL_N and TRAIL_R in layer 0.
        assert!(is_disposable(&hevc(0), &[2, 0, 1]));
        assert!(!is_disposable(&hevc(0), &[2, 1 << 1, 1]));
        // Layer 0 of two, then layer 1.
        assert!(!is_disposable(&hevc(1), &[2, 0, 1]));
        assert!(is_disposable(&hevc(1), &[2, 0, 2]));
    }
}
