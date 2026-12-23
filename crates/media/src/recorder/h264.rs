//! H.264 byte streams as containers want them.

/// The NAL units of an Annex B stream.
pub fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let starts = |from: usize| {
        data[from..]
            .windows(3)
            .position(|w| w == [0, 0, 1])
            .map(|at| from + at)
    };
    let mut next = starts(0);
    std::iter::from_fn(move || {
        let start = next? + 3;
        next = starts(start);
        let mut end = next.unwrap_or(data.len());
        // A four-byte start code's first zero, or trailing zeros.
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        Some(&data[start..end])
    })
    .filter(|nal| !nal.is_empty())
}

/// Parameter sets of a stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parameters {
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

impl Parameters {
    /// AVCDecoderConfigurationRecord (`avcC`, Matroska's CodecPrivate).
    pub fn record(&self) -> Vec<u8> {
        let sps = &self.sps;
        let mut out = vec![1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
        out.extend((sps.len() as u16).to_be_bytes());
        out.extend(sps);
        out.push(1);
        out.extend((self.pps.len() as u16).to_be_bytes());
        out.extend(&self.pps);
        out
    }

    /// The `avc1.PPCCLL` codec string.
    pub fn codec(&self) -> String {
        let sps = &self.sps;
        format!("avc1.{:02X}{:02X}{:02X}", sps[1], sps[2], sps[3])
    }
}

/// Split an encoder's output into its parameter sets and the coded frame
/// with four-byte lengths instead of start codes.
pub fn split(annexb: &[u8], parameters: &mut Parameters) -> Vec<u8> {
    let mut out = Vec::with_capacity(annexb.len());
    for nal in nals(annexb) {
        match nal[0] & 31 {
            7 if nal.len() >= 4 => parameters.sps = nal.to_vec(),
            8 => parameters.pps = nal.to_vec(),
            // Access unit delimiters have no place in a container.
            9 => {}
            _ => {
                out.extend((nal.len() as u32).to_be_bytes());
                out.extend(nal);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_split_into_units_whatever_the_start_codes() {
        let stream = [
            &[0, 0, 0, 1, 9, 0x10][..],
            &[0, 0, 0, 1, 0x67, 0x42, 0xC0, 0x1F, 0xAA],
            &[0, 0, 1, 0x68, 0xCE],
            &[0, 0, 0, 1, 0x65, 1, 2, 0, 3],
            &[0, 0, 1, 0x65, 9, 0, 0],
        ]
        .concat();
        let mut parameters = Parameters::default();
        let frame = split(&stream, &mut parameters);
        assert_eq!(frame, [0, 0, 0, 5, 0x65, 1, 2, 0, 3, 0, 0, 0, 2, 0x65, 9]);
        assert_eq!(parameters.sps, [0x67, 0x42, 0xC0, 0x1F, 0xAA]);
        assert_eq!(parameters.codec(), "avc1.42C01F");
        assert_eq!(
            parameters.record(),
            [
                1, 0x42, 0xC0, 0x1F, 0xFF, 0xE1, 0, 5, 0x67, 0x42, 0xC0, 0x1F, 0xAA, 1, 0, 2, 0x68,
                0xCE
            ]
        );
        assert_eq!(nals(&[1, 2, 3]).count(), 0);
    }
}
