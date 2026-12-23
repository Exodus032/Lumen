//! Fragmented MP4 (`ftyp moov (moof mdat)*`) with H.264 and AAC.

use super::mux::{AudioCoding, Frame, Muxer, Tracks, VideoCoding};

const VIDEO: u32 = 1;
const AUDIO: u32 = 2;
/// Ticks per second.
const VIDEO_SCALE: u32 = 90_000;
const AUDIO_SCALE: u32 = 48_000;
const MOVIE_SCALE: u32 = 1000;
/// A box made of boxes, or of bytes.
fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let size = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.extend((size as u32).to_be_bytes());
    out.extend(kind);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

/// Big-endian numbers.
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

/// The unity matrix of `mvhd` and `tkhd`.
const MATRIX: [u32; 9] = [0x1_0000, 0, 0, 0, 0x1_0000, 0, 0, 0, 0x4000_0000];

pub struct Mp4 {
    tracks: Tracks,
    sequence: u32,
}

impl Mp4 {
    pub fn new(tracks: Tracks) -> Mp4 {
        Mp4 {
            tracks,
            sequence: 0,
        }
    }

    fn trak(&self, id: u32, duration: u32) -> Vec<u8> {
        let video = self.tracks.video.as_ref().filter(|_| id == VIDEO);
        let (w, h) = video.map_or((0, 0), |v| (v.width, v.height));
        let volume = if video.is_some() { 0 } else { 0x0100_0000 };
        let tkhd = [
            &[3, 0, 0, id, 0, duration, 0, 0, 0, volume][..],
            &MATRIX,
            &[w << 16, h << 16],
        ]
        .concat();
        let scale = if video.is_some() {
            VIDEO_SCALE
        } else {
            AUDIO_SCALE
        };
        // Language `und`.
        let mdhd = words(&[0, 0, 0, scale, 0, 0x55C4_0000]);
        let (handler, name, media) = match video {
            Some(_) => (
                b"vide",
                &b"VideoHandler\0"[..],
                boxed(b"vmhd", &[&words(&[1, 0, 0])]),
            ),
            None => (
                b"soun",
                &b"SoundHandler\0"[..],
                boxed(b"smhd", &[&words(&[0, 0])]),
            ),
        };
        let hdlr = [&words(&[0, 0])[..], handler, &[0; 12], name].concat();
        let dref = boxed(
            b"dref",
            &[&words(&[0, 1]), &boxed(b"url ", &[&words(&[1])])],
        );
        let entry = match video {
            Some(v) => match &v.coding {
                VideoCoding::H264(p) => avc1(v.width, v.height, &p.record()),
                // (Only H.264 goes into MP4: `mod.rs`.)
                VideoCoding::Vp8 => Vec::new(),
            },
            None => self.mp4a(),
        };
        let stbl = boxed(
            b"stbl",
            &[
                &boxed(b"stsd", &[&words(&[0, 1]), &entry]),
                &boxed(b"stts", &[&words(&[0, 0])]),
                &boxed(b"stsc", &[&words(&[0, 0])]),
                &boxed(b"stsz", &[&words(&[0, 0, 0])]),
                &boxed(b"stco", &[&words(&[0, 0])]),
            ],
        );
        let minf = boxed(b"minf", &[&media, &boxed(b"dinf", &[&dref]), &stbl]);
        let mdia = boxed(
            b"mdia",
            &[&boxed(b"mdhd", &[&mdhd]), &boxed(b"hdlr", &[&hdlr]), &minf],
        );
        boxed(b"trak", &[&boxed(b"tkhd", &[&words(&tkhd)]), &mdia])
    }

    fn mp4a(&self) -> Vec<u8> {
        let Some(audio) = &self.tracks.audio else {
            return Vec::new();
        };
        let AudioCoding::Aac { config } = &audio.coding else {
            // (Only AAC goes into MP4: `mod.rs`.)
            return Vec::new();
        };
        let descriptor = |tag: u8, body: &[u8]| [&[tag, body.len() as u8][..], body].concat();
        let decoder = [
            // AAC, audio stream, buffer size, maximum and average bit rate.
            &[0x40, 0x15, 0, 0, 0][..],
            &[0; 8],
            &descriptor(5, config),
        ]
        .concat();
        let es = [
            &[0, 0, 0][..],
            &descriptor(4, &decoder),
            &descriptor(6, &[2]),
        ]
        .concat();
        let esds = boxed(b"esds", &[&[0; 4], &descriptor(3, &es)]);
        let format = [
            &[0, 0, 0, 0, 0, 0, 0, 1][..],
            &[0; 8],
            &audio.channels.to_be_bytes(),
            &[0, 16, 0, 0, 0, 0],
            &(AUDIO_SCALE << 16).to_be_bytes(),
        ]
        .concat();
        boxed(b"mp4a", &[&format, &esds])
    }
}

fn avc1(width: u32, height: u32, record: &[u8]) -> Vec<u8> {
    let format = [
        // Data reference 1.
        &[0, 0, 0, 0, 0, 0, 0, 1][..],
        &[0; 16],
        &(width as u16).to_be_bytes(),
        &(height as u16).to_be_bytes(),
        // 72 dpi, one frame per sample, no name, depth 24.
        &words(&[0x48_0000, 0x48_0000, 0]),
        &[0, 1],
        &[0; 32],
        &[0, 24, 0xFF, 0xFF],
    ]
    .concat();
    boxed(b"avc1", &[&format, &boxed(b"avcC", &[record])])
}

/// Sample flags: a key frame depends on nothing, others are no sync samples.
fn flags(key: bool) -> u32 {
    if key { 0x0200_0000 } else { 0x0101_0000 }
}

impl Muxer for Mp4 {
    fn header(&self, duration_us: Option<i64>) -> Vec<u8> {
        let duration = duration_us.map_or(0, |d| (d / 1000) as u32);
        let mut moov = boxed(
            b"mvhd",
            &[&words(
                &[
                    &[0, 0, 0, MOVIE_SCALE, duration, 0x1_0000, 0x0100_0000, 0, 0][..],
                    &MATRIX,
                    &[0, 0, 0, 0, 0, 0, 3],
                ]
                .concat(),
            )],
        );
        let mut mvex = Vec::new();
        if duration_us.is_some() {
            mvex.extend(boxed(b"mehd", &[&words(&[0, duration])]));
        }
        for (id, there) in [
            (VIDEO, self.tracks.video.is_some()),
            (AUDIO, self.tracks.audio.is_some()),
        ] {
            if there {
                moov.extend(self.trak(id, duration));
                mvex.extend(boxed(b"trex", &[&words(&[0, id, 1, 0, 0, 0])]));
            }
        }
        moov.extend(boxed(b"mvex", &[&mvex]));
        let mut out = boxed(b"ftyp", &[b"isom", &words(&[0x200]), b"isomiso6avc1mp41"]);
        out.extend(boxed(b"moov", &[&moov]));
        out
    }

    fn fragment(&mut self, frames: Vec<Frame>) -> Vec<u8> {
        if frames.is_empty() {
            return Vec::new();
        }
        self.sequence += 1;
        let (video, audio): (Vec<Frame>, Vec<Frame>) = frames.into_iter().partition(|f| f.video);
        let runs = [(VIDEO, VIDEO_SCALE, &video), (AUDIO, AUDIO_SCALE, &audio)];
        // (The offsets in it do not change its size.)
        let moof = |sizes: [u32; 2]| {
            let mut body = boxed(b"mfhd", &[&words(&[0, self.sequence])]);
            for ((id, scale, frames), offset) in runs.iter().zip(sizes) {
                let Some(first) = frames.first() else {
                    continue;
                };
                let ticks = |us: i64| (us * i64::from(*scale) + 500_000) / 1_000_000;
                let start = ticks(first.time_us).max(0) as u64;
                let tfdt = [&[1, 0, 0, 0][..], &start.to_be_bytes()].concat();
                // Data offset, and each sample's duration, size and flags.
                let mut trun = vec![0x0000_0701, frames.len() as u32, offset];
                for f in *frames {
                    let duration = ticks(f.time_us + f.duration_us) - ticks(f.time_us);
                    let key = f.key || !f.video;
                    trun.extend([duration.max(1) as u32, f.data.len() as u32, flags(key)]);
                }
                body.extend(boxed(
                    b"traf",
                    &[
                        &boxed(b"tfhd", &[&words(&[0x02_0000, *id])]),
                        &boxed(b"tfdt", &[&tfdt]),
                        &boxed(b"trun", &[&words(&trun)]),
                    ],
                ));
            }
            boxed(b"moof", &[&body])
        };
        let data_at = moof([0; 2]).len() as u32 + 8;
        let bytes = |frames: &[Frame]| frames.iter().map(|f| f.data.len()).sum::<usize>();
        let (video_len, audio_len) = (bytes(&video), bytes(&audio));
        let mut out = moof([data_at, data_at + video_len as u32]);
        out.reserve(8 + video_len + audio_len);
        out.extend((8 + (video_len + audio_len) as u32).to_be_bytes());
        out.extend(b"mdat");
        for f in video.iter().chain(&audio) {
            out.extend(&f.data);
        }
        out
    }

    fn trailer(&self) -> Vec<u8> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::super::h264::Parameters;
    use super::super::mux::{AudioTrack, VideoTrack};
    use super::*;
    use crate::mp4::{Codec, Kind, SegmentParser};

    #[test]
    fn the_segment_parser_reads_back_what_was_written() {
        let parameters = Parameters {
            sps: vec![0x67, 0x42, 0xC0, 0x1E, 1],
            pps: vec![0x68, 2],
        };
        let config = vec![0x11, 0x90];
        let mut mp4 = Mp4::new(Tracks {
            video: Some(VideoTrack {
                width: 640,
                height: 360,
                coding: VideoCoding::H264(parameters.clone()),
            }),
            audio: Some(AudioTrack {
                coding: AudioCoding::Aac {
                    config: config.clone(),
                },
                channels: 2,
            }),
        });
        let frame = |video, key, time_us, duration_us, data: &[u8]| Frame {
            video,
            key,
            time_us,
            duration_us,
            data: data.to_vec(),
        };
        let mut file = mp4.header(Some(2_500_000));
        file.extend(mp4.fragment(vec![
            frame(true, true, 0, 50_000, &[1; 9]),
            frame(false, true, 10_000, 21_333, &[2; 5]),
            frame(true, false, 50_000, 40_000, &[3; 4]),
        ]));
        file.extend(mp4.fragment(vec![frame(true, false, 90_000, 10_000, &[4])]));
        let movie = {
            let (start, end) =
                crate::mp4::boxes::child_range(&file, 0, file.len(), b"moov").unwrap();
            crate::mp4::moov::parse_moov_payload(&file[start..end]).unwrap()
        };
        assert_eq!(movie.duration, 2.5);
        let mut parser = SegmentParser::new();
        let out = parser.append(&file).expect("valid");
        let init = out.init.expect("init");
        let kind = |k| init.tracks.iter().find(|t| t.kind == k).unwrap();
        let video = kind(Kind::Video);
        assert_eq!((video.width, video.height), (640, 360));
        assert_eq!(
            video.codec,
            Some(Codec::Avc {
                sps: vec![parameters.sps],
                pps: vec![parameters.pps],
                nal_len: 4
            })
        );
        assert_eq!(
            kind(Kind::Audio).codec,
            Some(Codec::Aac {
                asc: config,
                rate: 48_000,
                channels: 2
            })
        );
        let rows: Vec<_> = out
            .samples
            .iter()
            .map(|s| {
                let us = |t: f64| (t * 1e6).round() as i64;
                (
                    s.track_id,
                    us(s.pts),
                    us(s.dur),
                    s.keyframe,
                    s.data[0],
                    s.data.len(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, 0, 50_000, true, 1, 9),
                (1, 50_000, 40_000, false, 3, 4),
                (2, 10_000, 21_333, true, 2, 5),
                (1, 90_000, 10_000, false, 4, 1),
            ]
        );
    }
}
