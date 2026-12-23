//! WebM (VP8, Opus, PCM) and Matroska (H.264).

use super::coders::delay_ns;
use super::mux::{AudioCoding, Frame, Muxer, Tracks, VideoCoding};
use crate::webm::{
    ID_AUDIO, ID_BIT_DEPTH, ID_CHANNELS, ID_CLUSTER, ID_CLUSTER_TIMECODE, ID_CODEC_DELAY,
    ID_CODEC_ID, ID_CODEC_PRIVATE, ID_CUE_CLUSTER_POSITION, ID_CUE_POINT, ID_CUE_TIME,
    ID_CUE_TRACK, ID_CUE_TRACK_POSITIONS, ID_CUES, ID_DOC_TYPE, ID_DURATION, ID_EBML, ID_INFO,
    ID_PIXEL_HEIGHT, ID_PIXEL_WIDTH, ID_SAMPLING_FREQUENCY, ID_SEEK, ID_SEEK_HEAD, ID_SEEK_ID,
    ID_SEEK_POSITION, ID_SEGMENT, ID_SIMPLE_BLOCK, ID_TIMECODE_SCALE, ID_TRACK_ENTRY,
    ID_TRACK_NUMBER, ID_TRACK_TYPE, ID_TRACKS, ID_VIDEO,
};

const ID_TRACK_UID: u32 = 0x73C5;
const ID_MUXING_APP: u32 = 0x4D80;
const ID_WRITING_APP: u32 = 0x5741;
const ID_SEEK_PRE_ROLL: u32 = 0x56BB;
const VIDEO: u8 = 1;
const AUDIO: u8 = 2;
/// Block times are 16-bit milliseconds behind their cluster's.
const MAX_CLUSTER_MS: i64 = 30_000;

fn id(id: u32) -> impl Iterator<Item = u8> {
    id.to_be_bytes().into_iter().skip_while(|b| *b == 0)
}

fn element(kind: u32, parts: &[&[u8]]) -> Vec<u8> {
    let size = parts.iter().map(|p| p.len()).sum::<usize>() as u64;
    let mut out: Vec<u8> = id(kind).collect();
    // The shortest form whose value is not all ones ("unknown").
    let length = (1..8).find(|n| size < (1 << (7 * n)) - 1).unwrap_or(8);
    let coded = size | 1 << (7 * length);
    out.extend(&coded.to_be_bytes()[8 - length..]);
    parts.iter().for_each(|p| out.extend(*p));
    out
}

fn uint(kind: u32, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().take(7).take_while(|b| **b == 0).count();
    element(kind, &[&bytes[skip..]])
}

fn float(kind: u32, value: f64) -> Vec<u8> {
    element(kind, &[&value.to_be_bytes()])
}

pub struct Webm {
    tracks: Tracks,
    /// Clusters written: time (ms) and offset behind the header.
    clusters: Vec<(u64, u64)>,
    written: u64,
}

impl Webm {
    pub fn new(tracks: Tracks) -> Webm {
        Webm {
            tracks,
            clusters: Vec::new(),
            written: 0,
        }
    }

    /// The segment's elements in front of the clusters.
    fn front(&self, duration_us: Option<i64>) -> Vec<u8> {
        let mut info = uint(ID_TIMECODE_SCALE, 1_000_000);
        if let Some(duration) = duration_us {
            info.extend(float(ID_DURATION, duration as f64 / 1000.0));
        }
        info.extend(element(ID_MUXING_APP, &[b"Lumen"]));
        info.extend(element(ID_WRITING_APP, &[b"Lumen"]));
        let mut tracks = Vec::new();
        let track = |number: u8, kind: u64, codec: &str, more: Vec<u8>| {
            let entry = [
                uint(ID_TRACK_NUMBER, number.into()),
                uint(ID_TRACK_UID, number.into()),
                uint(ID_TRACK_TYPE, kind),
                element(ID_CODEC_ID, &[codec.as_bytes()]),
                more,
            ];
            element(ID_TRACK_ENTRY, &[&entry.concat()])
        };
        if let Some(audio) = &self.tracks.audio {
            let (codec, private, depth) = match &audio.coding {
                AudioCoding::Pcm => ("A_PCM/FLOAT/IEEE", Vec::new(), uint(ID_BIT_DEPTH, 32)),
                AudioCoding::Aac { config } => {
                    ("A_AAC", element(ID_CODEC_PRIVATE, &[config]), Vec::new())
                }
                AudioCoding::Opus { delay } => {
                    let head = [
                        &b"OpusHead\x01"[..],
                        &[audio.channels as u8],
                        &delay.to_le_bytes(),
                        &48_000u32.to_le_bytes(),
                        &[0, 0, 0],
                    ];
                    let private = [
                        element(ID_CODEC_PRIVATE, &head),
                        uint(ID_CODEC_DELAY, delay_ns(*delay)),
                        // 80 ms, as RFC 7845 asks for.
                        uint(ID_SEEK_PRE_ROLL, 80_000_000),
                    ];
                    ("A_OPUS", private.concat(), Vec::new())
                }
            };
            let format = [
                float(ID_SAMPLING_FREQUENCY, 48_000.0),
                uint(ID_CHANNELS, audio.channels.into()),
                depth,
            ];
            let more = [private, element(ID_AUDIO, &[&format.concat()])];
            tracks.extend(track(AUDIO, 2, codec, more.concat()));
        }
        if let Some(video) = &self.tracks.video {
            let size = [
                uint(ID_PIXEL_WIDTH, video.width.into()),
                uint(ID_PIXEL_HEIGHT, video.height.into()),
            ];
            let (codec, private) = match &video.coding {
                VideoCoding::H264(parameters) => (
                    "V_MPEG4/ISO/AVC",
                    element(ID_CODEC_PRIVATE, &[&parameters.record()]),
                ),
                VideoCoding::Vp8 => ("V_VP8", Vec::new()),
            };
            let more = [private, element(ID_VIDEO, &[&size.concat()])];
            tracks.extend(track(VIDEO, 1, codec, more.concat()));
        }
        let rest = [element(ID_INFO, &[&info]), element(ID_TRACKS, &[&tracks])].concat();
        if duration_us.is_none() {
            return rest;
        }
        // Where the cues are: behind the clusters.
        let seek_head = |position: u64| {
            let position = position.to_be_bytes();
            let seek = [
                element(ID_SEEK_ID, &[&ID_CUES.to_be_bytes()]),
                element(ID_SEEK_POSITION, &[&position]),
            ];
            element(ID_SEEK_HEAD, &[&element(ID_SEEK, &[&seek.concat()])])
        };
        let front = (seek_head(0).len() + rest.len()) as u64;
        [seek_head(front + self.written), rest].concat()
    }
}

impl Muxer for Webm {
    fn header(&self, duration_us: Option<i64>) -> Vec<u8> {
        // H.264 is not part of WebM.
        let h264 = |v: &super::mux::VideoTrack| matches!(v.coding, VideoCoding::H264(_));
        let kind: &[u8] = if self.tracks.video.as_ref().is_some_and(h264) {
            b"matroska"
        } else {
            b"webm"
        };
        let ebml = [
            uint(0x4286, 1),
            uint(0x42F7, 1),
            uint(0x42F2, 4),
            uint(0x42F3, 8),
            element(ID_DOC_TYPE, &[kind]),
            uint(0x4287, 4),
            uint(0x4285, 2),
        ];
        let mut out = element(ID_EBML, &[&ebml.concat()]);
        // A segment of unknown size.
        out.extend(id(ID_SEGMENT));
        out.extend([0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        out.extend(self.front(duration_us));
        out
    }

    fn fragment(&mut self, mut frames: Vec<Frame>) -> Vec<u8> {
        frames.sort_by_key(|f| f.time_us);
        let mut out = Vec::new();
        let mut rest = &frames[..];
        while let Some(first) = rest.first() {
            let start = first.time_us / 1000;
            let fits = |f: &&Frame| f.time_us / 1000 - start < MAX_CLUSTER_MS;
            let count = rest.iter().take_while(fits).count();
            let (now, later) = rest.split_at(count);
            rest = later;
            let mut cluster = uint(ID_CLUSTER_TIMECODE, start as u64);
            for f in now {
                let time = (f.time_us / 1000 - start) as i16;
                let [hi, lo] = time.to_be_bytes();
                let number = if f.video { VIDEO } else { AUDIO };
                let key = if f.key || !f.video { 0x80 } else { 0 };
                let head = [0x80 | number, hi, lo, key];
                cluster.extend(element(ID_SIMPLE_BLOCK, &[&head, &f.data]));
            }
            self.clusters
                .push((start as u64, self.written + out.len() as u64));
            out.extend(element(ID_CLUSTER, &[&cluster]));
        }
        self.written += out.len() as u64;
        out
    }

    fn trailer(&self) -> Vec<u8> {
        let front = self.front(Some(0)).len() as u64;
        let track = if self.tracks.video.is_some() {
            VIDEO
        } else {
            AUDIO
        };
        let points: Vec<u8> = self
            .clusters
            .iter()
            .flat_map(|&(time, at)| {
                let place = [
                    uint(ID_CUE_TRACK, track.into()),
                    uint(ID_CUE_CLUSTER_POSITION, front + at),
                ];
                let point = [
                    uint(ID_CUE_TIME, time),
                    element(ID_CUE_TRACK_POSITIONS, &[&place.concat()]),
                ];
                element(ID_CUE_POINT, &[&point.concat()])
            })
            .collect();
        element(ID_CUES, &[&points])
    }
}

#[cfg(test)]
mod tests {
    use super::super::h264::Parameters;
    use super::super::mux::{AudioTrack, VideoTrack};
    use super::*;
    use crate::audio::wav::PcmFormat;
    use crate::mp4::Codec;

    #[test]
    fn the_demuxer_reads_back_what_was_written() {
        let parameters = Parameters {
            sps: vec![0x67, 0x42, 0xC0, 0x1E, 1],
            pps: vec![0x68, 2],
        };
        let mut webm = Webm::new(Tracks {
            video: Some(VideoTrack {
                width: 320,
                height: 240,
                coding: VideoCoding::H264(parameters.clone()),
            }),
            audio: Some(AudioTrack {
                coding: AudioCoding::Pcm,
                channels: 1,
            }),
        });
        let frame = |video, key, ms: i64, data: &[u8]| Frame {
            video,
            key,
            time_us: ms * 1000,
            duration_us: 10_000,
            data: data.to_vec(),
        };
        let mut body = webm.fragment(vec![
            frame(true, true, 0, &[1; 300]),
            frame(true, false, 50, &[2; 3]),
            frame(false, true, 20, &[0; 8]),
        ]);
        // Too far apart for one cluster.
        body.extend(webm.fragment(vec![
            frame(true, true, 1000, &[3; 3]),
            frame(true, false, 40_000, &[4; 3]),
        ]));
        let mut file = webm.header(Some(40_050_000));
        file.extend(body);
        file.extend(webm.trailer());

        let scan = crate::webm::scan(&file).expect("valid");
        assert!((scan.header.duration.unwrap() - 40.05).abs() < 1e-9);
        let codecs: Vec<_> = scan
            .header
            .tracks
            .iter()
            .map(|t| t.codec().unwrap())
            .collect();
        assert_eq!(
            codecs,
            [
                Codec::Pcm {
                    format: PcmFormat::F32,
                    rate: 48_000,
                    channels: 1
                },
                Codec::Avc {
                    sps: vec![parameters.sps],
                    pps: vec![parameters.pps],
                    nal_len: 4
                },
            ]
        );
        // The seek head points to the cues, the cues to clusters.
        let at = (scan.segment_start + scan.seeks[0].position) as usize;
        let cues = crate::webm::ebml::read_element(&file, at).unwrap();
        assert_eq!(cues.id, ID_CUES);
        let mut found = Vec::new();
        let payload = &file[at + cues.header..];
        crate::webm::parse_cues(payload, &scan.header, scan.segment_start, &mut found);
        let times: Vec<f64> = found.iter().map(|c| c.time).collect();
        assert_eq!(times, [0.0, 1.0, 40.0]);
        for cue in &found {
            let cluster = crate::webm::ebml::read_element(&file, cue.cluster as usize).unwrap();
            assert_eq!(cluster.id, ID_CLUSTER);
        }
        let mut parser = crate::webm::SegmentParser::new();
        let out = parser.append(&file).expect("valid");
        let mut samples = out.samples;
        samples.sort_by(|a, b| a.dts.total_cmp(&b.dts));
        let rows: Vec<_> = samples
            .iter()
            .map(|s| {
                (
                    s.track_id,
                    (s.pts * 1000.0).round() as i64,
                    s.keyframe,
                    s.data.len(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, 0, true, 300),
                (2, 20, true, 8),
                (1, 50, false, 3),
                (1, 1000, true, 3),
                (1, 40_000, false, 3),
            ]
        );
    }
}
