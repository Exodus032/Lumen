//! Minimal EBML primitives for the WebM/Matroska demuxer.
//!
//! Only what the demuxer needs: element headers (IDs keep their marker bits),
//! variable-size integers (unknown sizes included) and the scalar payload
//! encodings used by the elements we read.

/// A parsed element header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Element {
    /// Raw element ID with its length marker bits (e.g. `0x1A45DFA3`).
    pub id: u32,
    /// Payload size; `None` means "unknown" (all size bits set).
    pub size: Option<u64>,
    /// Bytes of the ID + size fields.
    pub header: usize,
}

/// Read an element ID at `pos`; returns the raw ID and its byte length.
pub fn read_id(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *data.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || pos + len > data.len() {
        return None;
    }
    let mut id = first as u32;
    for &byte in &data[pos + 1..pos + len] {
        id = (id << 8) | byte as u32;
    }
    Some((id, len))
}

/// Read a size vint at `pos`; `None` value means an unknown-size element.
pub fn read_size(data: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *data.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > data.len() {
        return None;
    }
    // Value bits after the length marker; a 8-byte vint has none in its
    // first byte (`0xFF >> 8` would overflow the shift).
    let mask = if len >= 8 { 0 } else { 0xFFu8 >> len };
    let mut value = (first & mask) as u64;
    let mut all_ones = (first & mask) == mask;
    for &byte in &data[pos + 1..pos + len] {
        all_ones &= byte == 0xFF;
        value = (value << 8) | byte as u64;
    }
    Some((if all_ones { None } else { Some(value) }, len))
}

/// Parse an element header at `pos`.
pub fn read_element(data: &[u8], pos: usize) -> Option<Element> {
    let (id, id_len) = read_id(data, pos)?;
    let (size, size_len) = read_size(data, pos + id_len)?;
    Some(Element {
        id,
        size,
        header: id_len + size_len,
    })
}

/// Big-endian unsigned integer payload (0 bytes reads as 0).
pub fn uint(payload: &[u8]) -> u64 {
    let mut value = 0u64;
    for &byte in payload.iter().take(8) {
        value = (value << 8) | byte as u64;
    }
    value
}

/// Big-endian signed integer payload (Matroska uses it for a few fields).
pub fn int(payload: &[u8]) -> i64 {
    let mut value = 0i64;
    for &byte in payload.iter().take(8) {
        value = (value << 8) | byte as i64;
    }
    let bits = (payload.len().min(8) * 8) as u32;
    if bits > 0 && bits < 64 && value & (1i64 << (bits - 1)) != 0 {
        value -= 1i64 << bits;
    }
    value
}

/// Big-endian IEEE float payload (4 or 8 bytes; 0 for anything else).
pub fn float(payload: &[u8]) -> Option<f64> {
    match payload.len() {
        4 => Some(f32::from_be_bytes(payload.try_into().ok()?) as f64),
        8 => Some(f64::from_be_bytes(payload.try_into().ok()?)),
        _ => None,
    }
}

/// ASCII string payload (Matroska strings are ASCII/UTF-8; lossy is fine for
/// codec IDs and doc types).
pub fn string(payload: &[u8]) -> String {
    String::from_utf8_lossy(payload).into_owned()
}

/// One child of a master element.
#[derive(Clone, Copy)]
pub struct Child<'a> {
    pub id: u32,
    pub payload: &'a [u8],
}

/// Iterate the complete children of a master payload. Truncated tails end the
/// iteration (the caller decides whether that is an error).
pub fn children(payload: &[u8]) -> impl Iterator<Item = Child<'_>> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        let element = read_element(payload, pos)?;
        let size = element.size? as usize;
        let start = pos.checked_add(element.header)?;
        let end = start.checked_add(size)?;
        if end > payload.len() {
            return None;
        }
        pos = end;
        Some(Child {
            id: element.id,
            payload: &payload[start..end],
        })
    })
}

/// Read a vint track number / lacing value from a block body.
pub fn read_vint(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let (value, len) = read_size(data, pos)?;
    Some((value?, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_keep_their_marker_bits() {
        assert_eq!(read_id(&[0x1A, 0x45, 0xDF, 0xA3], 0), Some((0x1A45DFA3, 4)));
        assert_eq!(read_id(&[0xA3], 0), Some((0xA3, 1)));
        assert_eq!(read_id(&[0x00], 0), None);
    }

    #[test]
    fn sizes_and_unknown_sizes() {
        assert_eq!(read_size(&[0x81], 0), Some((Some(1), 1)));
        assert_eq!(read_size(&[0x40, 0x02], 0), Some((Some(2), 2)));
        assert_eq!(
            read_size(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], 0),
            Some((None, 8))
        );
        assert_eq!(
            read_size(&[0xFF], 0),
            Some((None, 1)),
            "1-byte all-ones is the unknown marker"
        );
    }

    #[test]
    fn scalars() {
        assert_eq!(uint(&[0x01, 0x02, 0x03]), 0x010203);
        assert_eq!(int(&[0xFF]), -1);
        assert_eq!(int(&[0x7F, 0xFF]), 32767);
        assert_eq!(float(&1.5f32.to_be_bytes()), Some(1.5));
        assert_eq!(float(&[0, 0, 0]), None);
    }

    #[test]
    fn children_iterate_until_truncated() {
        // Two 1-byte elements: (0xA3, size 1, byte 7) and (0xA5, size 2).
        let data = [0xA3, 0x81, 0x07, 0xA5];
        let list: Vec<Child<'_>> = children(&data).collect();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, 0xA3);
        assert_eq!(list[0].payload, &[7]);
    }
}
