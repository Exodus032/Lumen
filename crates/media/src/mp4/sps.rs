//! H.264 SPS parsing: display cropping and the VUI colour description.
//!
//! The demuxer keeps the raw SPS/PPS bytes for the decoder; this module reads
//! only what the colour converter needs (matrix coefficients, range) plus the
//! cropped picture size as a fallback when the container's `tkhd` is empty.

/// The luma/chroma matrix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Matrix {
    #[default]
    Bt601,
    Bt709,
    Bt2020,
    Smpte240,
}

impl Matrix {
    /// From `MatrixCoefficients` (ISO/IEC 23091-2, also Matroska's).
    pub fn from_code(code: u16) -> Option<Matrix> {
        match code {
            1 => Some(Matrix::Bt709),
            4..=6 => Some(Matrix::Bt601),
            7 => Some(Matrix::Smpte240),
            9 | 10 => Some(Matrix::Bt2020),
            _ => None,
        }
    }
}

/// Sample range (limited = studio swing 16..235, full = 0..255).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Range {
    #[default]
    Limited,
    Full,
}

impl Range {
    pub fn from_flag(full: bool) -> Range {
        if full { Range::Full } else { Range::Limited }
    }
}

/// How to read a picture's samples, as far as it is stated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Colour {
    pub matrix: Option<Matrix>,
    pub range: Option<Range>,
    /// `ColourPrimaries` and `TransferCharacteristics` (ISO/IEC 23091-2).
    pub primaries: Option<u8>,
    pub transfer: Option<u8>,
    /// The brightest value of high dynamic range, in cd/m².
    pub peak: Option<u16>,
}

impl Colour {
    /// From the code points of ISO/IEC 23091-2.
    pub fn from_codes([primaries, transfer, matrix]: [u16; 3], range: Option<bool>) -> Colour {
        // (0 is reserved, 2 "unspecified".)
        let stated = |code: u16| {
            u8::try_from(code)
                .ok()
                .filter(|code| !matches!(code, 0 | 2))
        };
        Colour {
            matrix: Matrix::from_code(matrix),
            range: range.map(Range::from_flag),
            primaries: stated(primaries),
            transfer: stated(transfer),
            peak: None,
        }
    }

    pub fn or(self, other: Colour) -> Colour {
        Colour {
            matrix: self.matrix.or(other.matrix),
            range: self.range.or(other.range),
            primaries: self.primaries.or(other.primaries),
            transfer: self.transfer.or(other.transfer),
            peak: self.peak.or(other.peak),
        }
    }
}

/// What an SPS says about presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpsInfo {
    pub width: u32,
    pub height: u32,
    pub colour: Colour,
}

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(rbsp: &'a [u8]) -> BitReader<'a> {
        BitReader { data: rbsp, bit: 0 }
    }

    pub(crate) fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit / 8)?;
        let value = (byte >> (7 - (self.bit % 8))) & 1;
        self.bit += 1;
        Some(value as u32)
    }

    pub(crate) fn bits(&mut self, n: u32) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    pub(crate) fn skip(&mut self, n: usize) {
        self.bit = self.bit.saturating_add(n);
    }

    pub(super) fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = self.bits(zeros)?;
        Some(((1u32 << zeros) - 1) + rest)
    }

    pub(super) fn se(&mut self) -> Option<i32> {
        let v = self.ue()? as i64;
        let signed = if v & 1 == 1 { (v + 1) / 2 } else { -(v / 2) };
        Some(signed as i32)
    }
}

/// Strip the NAL header and emulation-prevention bytes.
fn rbsp(nal: &[u8]) -> Vec<u8> {
    // Skip a start code or a one-byte NAL header.
    let start = if nal.starts_with(&[0, 0, 1]) {
        3
    } else if nal.starts_with(&[0, 0, 0, 1]) {
        4
    } else if !nal.is_empty() && nal[0] & 0x1f == 7 {
        1
    } else {
        0
    };
    unescape(&nal[start.min(nal.len())..])
}

/// Strip emulation-prevention bytes (`00 00 03`).
pub(super) fn unescape(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut zeros = 0;
    for &b in body {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        if b == 0 {
            zeros += 1;
        } else {
            zeros = 0;
        }
        out.push(b);
    }
    out
}

fn skip_scaling_list(r: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last = 8i32;
    let mut next = 8i32;
    for _ in 0..size {
        if next != 0 {
            let delta = r.se()?;
            next = (i64::from(last) + i64::from(delta)).rem_euclid(256) as i32;
        }
        if next != 0 {
            last = next;
        }
    }
    Some(())
}

/// The start of the VUI parameters, alike in H.264 and HEVC.
pub(super) fn vui_colour(r: &mut BitReader<'_>) -> Option<Colour> {
    let mut colour = Colour::default();
    // aspect_ratio_info_present_flag
    if r.bit()? == 1 && r.bits(8)? == 255 {
        r.skip(32);
    }
    // overscan_info_present_flag
    if r.bit()? == 1 {
        r.skip(1);
    }
    // video_signal_type_present_flag
    if r.bit()? == 1 {
        let _video_format = r.bits(3)?;
        let full = r.bit()? == 1;
        // colour_description_present_flag
        let codes = if r.bit()? == 1 {
            [r.bits(8)? as u16, r.bits(8)? as u16, r.bits(8)? as u16]
        } else {
            [2; 3]
        };
        colour = Colour::from_codes(codes, Some(full));
    }
    Some(colour)
}

/// Parse the fields of an SPS NAL (with or without start code / NAL header).
pub fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    let rbsp = rbsp(nal);
    let mut r = BitReader::new(&rbsp);
    let profile_idc = r.bits(8)? as u8;
    let _constraints = r.bits(8)?;
    let _level = r.bits(8)?;
    let _sps_id = r.ue()?;

    let mut chroma_format_idc = 1u32;
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc == 3 {
            let _separate_colour_plane = r.bit()?;
        }
        let _bit_depth_luma = r.ue()?;
        let _bit_depth_chroma = r.ue()?;
        let _qpprime = r.bit()?;
        let seq_scaling = r.bit()?;
        if seq_scaling == 1 {
            let count = if chroma_format_idc == 3 { 12 } else { 8 };
            for i in 0..count {
                if r.bit()? == 1 {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }

    let _log2_max_frame_num = r.ue()?;
    let pic_order_cnt_type = r.ue()?;
    match pic_order_cnt_type {
        0 => {
            let _log2_max_poc = r.ue()?;
        }
        1 => {
            let _delta_pic_order_always_zero = r.bit()?;
            let _offset_non_ref = r.se()?;
            let _offset_top_bottom = r.se()?;
            let n = r.ue()?;
            if n > 255 {
                return None;
            }
            for _ in 0..n {
                let _ = r.se()?;
            }
        }
        _ => {}
    }
    let _max_num_ref_frames = r.ue()?;
    let _gaps = r.bit()?;
    let pic_width_mbs = r.ue()?.checked_add(1)?;
    let pic_height_map_units = r.ue()?.checked_add(1)?;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        let _mb_adaptive = r.bit()?;
    }
    let _direct_8x8 = r.bit()?;
    let cropping = r.bit()?;
    let (mut crop_l, mut crop_r, mut crop_t, mut crop_b) = (0u32, 0u32, 0u32, 0u32);
    if cropping == 1 {
        crop_l = r.ue()?;
        crop_r = r.ue()?;
        crop_t = r.ue()?;
        crop_b = r.ue()?;
    }

    let coded_w = pic_width_mbs.checked_mul(16)?;
    let coded_h = pic_height_map_units.checked_mul(16 * (2 - frame_mbs_only))?;
    let (sub_w, sub_h) = match chroma_format_idc {
        1 => (2u32, 2u32),
        2 => (2, 1),
        _ => (1, 1),
    };
    let crop_unit_x = if chroma_format_idc == 0 { 1 } else { sub_w };
    let crop_unit_y = if chroma_format_idc == 0 {
        1
    } else {
        sub_h * (2 - frame_mbs_only)
    };
    let width = coded_w
        .saturating_sub(crop_l.saturating_add(crop_r).saturating_mul(crop_unit_x))
        .max(1);
    let height = coded_h
        .saturating_sub(crop_t.saturating_add(crop_b).saturating_mul(crop_unit_y))
        .max(1);

    let mut info = SpsInfo {
        width,
        height,
        colour: Colour::default(),
    };

    let vui = r.bit()?;
    if vui == 0 {
        return Some(info);
    }
    info.colour = vui_colour(&mut r)?;
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The SPS of the committed `color-64.mp4` fixture (BT.709, limited).
    #[test]
    fn parses_colour_fixture_sps() {
        let data = std::fs::read(format!(
            "{}/tests/data/color-64.mp4",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("fixture");
        let movie = crate::mp4::Movie::parse(&data).expect("demuxes");
        let track = movie.video_track().expect("video track");
        let Some(crate::mp4::Codec::Avc { sps, .. }) = &track.codec else {
            panic!("expected AVC");
        };
        let info = parse_sps(&sps[0]).expect("SPS parses");
        assert_eq!((info.width, info.height), (64, 64));
        assert_eq!(info.colour.matrix, Some(Matrix::Bt709));
        assert_eq!(info.colour.range, Some(Range::Limited));
    }
}
