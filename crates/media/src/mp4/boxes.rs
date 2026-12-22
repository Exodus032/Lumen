//! ISO BMFF box parsing: headers, containers and a big-endian reader.

/// Largest box this crate accepts (the media itself is capped much lower).
pub const MAX_BOX: u64 = 1 << 30;

/// A box header: `kind`, full box size (including the header) and header
/// length (8 or 16 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub kind: [u8; 4],
    pub size: u64,
    pub header: usize,
}

impl Header {
    pub fn payload_len(&self) -> u64 {
        self.size - self.header as u64
    }
}

/// Parse the box header at `pos`. `size == 0` means "to the end of the
/// enclosing container"; a `size == 1` box carries a 64-bit `largesize`.
pub fn read_header(data: &[u8], pos: usize) -> Option<Header> {
    let rest = data.get(pos..)?;
    if rest.len() < 8 {
        return None;
    }
    let size32 = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as u64;
    let kind = [rest[4], rest[5], rest[6], rest[7]];
    if size32 == 1 {
        if rest.len() < 16 {
            return None;
        }
        let size = u64::from_be_bytes(rest[8..16].try_into().ok()?);
        if !(16..=MAX_BOX).contains(&size) {
            return None;
        }
        Some(Header {
            kind,
            size,
            header: 16,
        })
    } else {
        let size = if size32 == 0 {
            rest.len() as u64
        } else {
            size32
        };
        if !(8..=MAX_BOX).contains(&size) {
            return None;
        }
        Some(Header {
            kind,
            size,
            header: 8,
        })
    }
}

/// Iterate the boxes in `data[start..end]`, yielding the header and the box's
/// payload slice.
pub fn children(data: &[u8], start: usize, end: usize) -> BoxIter<'_> {
    BoxIter {
        data,
        pos: start,
        end: end.min(data.len()),
    }
}

pub struct BoxIter<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Iterator for BoxIter<'a> {
    type Item = (Header, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.end {
            return None;
        }
        let header = read_header(self.data, self.pos)?;
        let box_end = if header.size == 0 {
            self.end
        } else {
            self.pos.checked_add(header.size as usize)?
        };
        if box_end > self.end || box_end > self.data.len() {
            return None;
        }
        let payload = &self.data[self.pos + header.header..box_end];
        self.pos = box_end;
        Some((header, payload))
    }
}

/// The payload of the first child box named `name`.
pub fn child<'a>(data: &'a [u8], start: usize, end: usize, name: &[u8; 4]) -> Option<&'a [u8]> {
    children(data, start, end)
        .find(|(h, _)| &h.kind == name)
        .map(|(_, payload)| payload)
}

/// Whether a box exists among `data[start..end]`.
pub fn has_child(data: &[u8], start: usize, end: usize, name: &[u8; 4]) -> bool {
    child(data, start, end, name).is_some()
}

/// The payload range (absolute) of the first child named `name`.
pub fn child_range(
    data: &[u8],
    start: usize,
    end: usize,
    name: &[u8; 4],
) -> Option<(usize, usize)> {
    let mut pos = start;
    while pos < end {
        let header = read_header(data, pos)?;
        let box_end = pos + header.size as usize;
        if box_end > end {
            return None;
        }
        if &header.kind == name {
            return Some((pos + header.header, box_end));
        }
        pos = box_end;
    }
    None
}

pub fn fourcc(s: &[u8; 4]) -> [u8; 4] {
    *s
}

/// A bounds-checked big-endian reader over a payload.
pub struct Reader<'a> {
    data: &'a [u8],
    pub pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub fn at(self, pos: usize) -> Reader<'a> {
        Reader { pos, ..self }
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn u8(&mut self) -> Option<u8> {
        let b = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    pub fn u16(&mut self) -> Option<u16> {
        let b = self.data.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    pub fn u24(&mut self) -> Option<u32> {
        let b = self.data.get(self.pos..self.pos + 3)?;
        self.pos += 3;
        Some(u32::from_be_bytes([0, b[0], b[1], b[2]]))
    }

    pub fn u32(&mut self) -> Option<u32> {
        let b = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_be_bytes(b.try_into().ok()?))
    }

    pub fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }

    pub fn u64(&mut self) -> Option<u64> {
        let b = self.data.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        Some(u64::from_be_bytes(b.try_into().ok()?))
    }

    pub fn i64(&mut self) -> Option<i64> {
        self.u64().map(|v| v as i64)
    }

    pub fn skip(&mut self, n: usize) -> Option<()> {
        self.data.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(())
    }
}

/// Run the parse of an input that takes hours when a parser is quadratic.
#[cfg(test)]
pub(super) fn finishes<T: Send + 'static>(parse: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(parse()));
    let limit = std::time::Duration::from_secs(120);
    result.recv_timeout(limit).expect("the parse hangs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_handle_zero_and_large_sizes() {
        // `free` of size 0 inside a 20-byte buffer runs to the end.
        let mut buf = Vec::new();
        buf.extend_from_slice(&0u32.to_be_bytes());
        buf.extend_from_slice(b"free");
        buf.extend_from_slice(&[0u8; 12]);
        let h = read_header(&buf, 0).unwrap();
        assert_eq!(h.size, 20);
        assert_eq!(h.header, 8);

        // 64-bit largesize.
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u32.to_be_bytes());
        buf.extend_from_slice(b"mdat");
        buf.extend_from_slice(&24u64.to_be_bytes());
        buf.extend_from_slice(&[7u8; 8]);
        let h = read_header(&buf, 0).unwrap();
        assert_eq!(h.size, 24);
        assert_eq!(h.header, 16);
        assert_eq!(h.payload_len(), 8);

        // Truncated / bogus sizes are rejected.
        assert!(read_header(&[0, 0, 0, 3, b'a', b'b', b'c', b'd'], 0).is_none());
        assert!(read_header(&[0, 0, 0, 0, b'a', b'b', b'c', b'd'], 0).is_some());
    }

    #[test]
    fn children_walk_containers() {
        let mut buf = Vec::new();
        let mut push = |kind: &[u8; 4], payload: &[u8]| {
            buf.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            buf.extend_from_slice(kind);
            buf.extend_from_slice(payload);
        };
        push(b"ftyp", b"isom");
        push(b"free", b"");
        let kinds: Vec<_> = children(&buf, 0, buf.len()).map(|(h, _)| h.kind).collect();
        assert_eq!(kinds, vec![*b"ftyp", *b"free"]);
        assert_eq!(child(&buf, 0, buf.len(), b"ftyp").unwrap(), b"isom");
    }
}
