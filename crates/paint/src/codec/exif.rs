//! The orientation a camera states.

/// `Orientation` (1 to 8) of the TIFF structure of an Exif segment; 1 when
/// it says nothing.
pub(super) fn orientation(exif: &[u8]) -> u8 {
    let exif = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif);
    let read = || {
        let little = match exif.first_chunk::<4>()? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        let short = |at: usize| {
            let bytes = *exif.get(at..)?.first_chunk()?;
            Some(if little {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            })
        };
        let long = |at: usize| {
            let (a, b) = (u32::from(short(at)?), u32::from(short(at + 2)?));
            Some(if little { b << 16 | a } else { a << 16 | b })
        };
        let directory = long(4)? as usize;
        let count = usize::from(short(directory)?);
        let entry = (0..count)
            .map(|i| directory + 2 + 12 * i)
            .find(|&at| short(at) == Some(0x112))?;
        // One SHORT.
        (short(entry + 2)? == 3 && long(entry + 4)? == 1).then(|| short(entry + 8))?
    };
    read().filter(|v| (1..=8).contains(v)).unwrap_or(1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_byte_orders_are_read() {
        let little = b"Exif\0\0II*\0\x08\0\0\0\x02\0\0\x01\x03\0\x01\0\0\0\x09\0\0\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0";
        let big = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x03\0\0";
        assert_eq!(orientation(little), 6);
        assert_eq!(orientation(big), 3);
        for len in 0..little.len() - 4 {
            assert_eq!(orientation(&little[..len]), 1);
        }
    }
}
