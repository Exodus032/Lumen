//! MSE (`SourceBuffer.appendBuffer`) parser for WebM: initialization segments
//! (`Info`/`Tracks`) and media segments (`Cluster`s), split at arbitrary byte
//! boundaries like the MP4 segment parser.

use crate::mp4::Trex;
use crate::mp4::fragment::{Append, FragTrack, Init, MAX_SAMPLES, ParsedSample};

use super::ebml;
use super::{
    DEFAULT_TIMECODE_SCALE, Header, ID_CLUSTER, ID_CUES, ID_EBML, ID_INFO, ID_SEEK_HEAD,
    ID_SEGMENT, ID_TRACKS, MAX_ELEMENT, MAX_PENDING, is_skippable_master, parse_cluster,
    parse_info, parse_tracks,
};

/// Incremental WebM parser state (one per `SourceBuffer`).
#[derive(Default)]
pub struct SegmentParser {
    pending: Vec<u8>,
    header: Option<Header>,
    init: Option<Init>,
    /// Bytes left in the enclosing known-size Segment, when there is one.
    segment_remaining: Option<u64>,
    /// Added to every sample timestamp (seconds).
    pub timestamp_offset: f64,
    /// `[start, end)` in presentation seconds; samples outside are dropped.
    pub window: Option<(f64, f64)>,
}

impl SegmentParser {
    pub fn new() -> SegmentParser {
        SegmentParser::default()
    }

    pub fn init(&self) -> Option<&Init> {
        self.init.as_ref()
    }

    /// Bytes buffered for an incomplete element (diagnostics/tests).
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// `SourceBuffer.abort()`: discard the partial element, keep the init.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.segment_remaining = None;
    }

    /// Drop the initialization segment (`SourceBuffer.changeType`).
    pub fn clear_init(&mut self) {
        self.init = None;
        self.header = None;
    }

    /// Feed bytes; returns the init segment (when this append completed one)
    /// and every sample whose cluster was completed.
    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        if bytes.is_empty() {
            return Ok(Append::default());
        }
        if self.pending.len() + bytes.len() > MAX_PENDING {
            return Err("WebM append exceeds the parser buffer budget".to_owned());
        }
        self.pending.extend_from_slice(bytes);
        let mut out = Append::default();

        loop {
            if self.pending.len() < 2 {
                break;
            }
            let Some(element) = ebml::read_element(&self.pending, 0) else {
                // The ID/size bytes may straddle an append boundary; a header
                // is at most 12 bytes (4-byte ID + 8-byte size).
                if self.pending.len() < 12 {
                    break;
                }
                return Err("invalid WebM element header".to_owned());
            };
            let Some(size) = element.size else {
                // Unknown-size masters we understand are Segment (children
                // follow in the byte stream); anything else is unskippable.
                if element.id == ID_SEGMENT {
                    self.segment_remaining = None;
                    self.pending.drain(..element.header);
                    continue;
                }
                return Err(format!("unknown-size WebM element 0x{:X}", element.id));
            };
            if size > MAX_ELEMENT {
                return Err(format!("WebM element 0x{:X} too large", element.id));
            }
            let total = element.header + size as usize;
            match element.id {
                ID_EBML => {
                    if self.pending.len() < total {
                        break;
                    }
                    // A new initialization segment starts here.
                    self.header = Some(Header {
                        timecode_scale: DEFAULT_TIMECODE_SCALE,
                        ..Header::default()
                    });
                    self.segment_remaining = None;
                    self.consume(total);
                }
                ID_SEGMENT => {
                    // Process the Segment's children incrementally (its size
                    // may cover the whole appended stream). The size counts
                    // the payload only, so the header is not subtracted.
                    self.segment_remaining = Some(size);
                    self.pending.drain(..element.header);
                }
                ID_INFO | ID_TRACKS => {
                    if self.pending.len() < total {
                        break;
                    }
                    let payload = self.pending[element.header..total].to_vec();
                    let header = self.header.get_or_insert_with(|| Header {
                        timecode_scale: DEFAULT_TIMECODE_SCALE,
                        ..Header::default()
                    });
                    if element.id == ID_INFO {
                        parse_info(&payload, header);
                    } else {
                        header.tracks = parse_tracks(&payload);
                        let init = init_from(header);
                        self.init = Some(init.clone());
                        out.init = Some(init);
                    }
                    self.consume(total);
                }
                ID_CLUSTER => {
                    if self.pending.len() < total {
                        break;
                    }
                    let payload = self.pending[element.header..total].to_vec();
                    let header = self
                        .header
                        .as_ref()
                        .ok_or_else(|| "WebM cluster before initialization segment".to_owned())?;
                    let mut frames = Vec::new();
                    parse_cluster(&payload, header, &mut frames);
                    self.push_samples(&frames, header, &mut out.samples)?;
                    self.consume(total);
                }
                ID_SEEK_HEAD | ID_CUES => {
                    if self.pending.len() < total {
                        break;
                    }
                    self.consume(total);
                }
                id if is_skippable_master(id) => {
                    if self.pending.len() < total {
                        break;
                    }
                    self.consume(total);
                }
                _ => {
                    // Leaf/unknown element: skip it whole.
                    if self.pending.len() < total {
                        break;
                    }
                    self.consume(total);
                }
            }
        }
        Ok(out)
    }

    fn consume(&mut self, bytes: usize) {
        self.pending.drain(..bytes);
        if let Some(remaining) = self.segment_remaining.as_mut() {
            *remaining = remaining.saturating_sub(bytes as u64);
            if *remaining == 0 {
                self.segment_remaining = None;
            }
        }
    }

    fn push_samples(
        &self,
        frames: &[super::BlockFrame],
        header: &Header,
        out: &mut Vec<ParsedSample>,
    ) -> Result<(), String> {
        for frame in frames {
            let Some(track) = header.track(frame.track) else {
                continue;
            };
            // Only codecs with a decoder reach the player; matching the codec
            // ID avoids building a Codec per frame.
            if !matches!(
                track.codec_id.as_str(),
                "V_VP8"
                    | "V_VP9"
                    | "V_MPEG4/ISO/AVC"
                    | "A_OPUS"
                    | "A_VORBIS"
                    | "A_AAC"
                    | "A_PCM/FLOAT/IEEE"
                    | "A_PCM/INT/LIT"
            ) {
                continue;
            }
            let mut pts = frame.time + self.timestamp_offset;
            let mut dts = pts;
            let dur = frame.duration;
            if let Some((start, end)) = self.window {
                if pts + dur <= start || pts >= end {
                    continue;
                }
                if pts < start {
                    pts = start;
                    dts = dts.max(start);
                }
            }
            if out.len() >= MAX_SAMPLES {
                return Err("too many samples in one append".to_owned());
            }
            out.push(ParsedSample {
                track_id: frame.track as u32,
                dts,
                pts,
                dur,
                keyframe: frame.keyframe,
                data: frame.data.clone(),
            });
        }
        Ok(())
    }
}

fn init_from(header: &Header) -> Init {
    let tracks: Vec<FragTrack> = header
        .tracks
        .iter()
        .filter_map(|track| {
            let codec = track.codec()?;
            Some(FragTrack {
                id: track.number as u32,
                kind: track.kind,
                timescale: 1_000_000_000,
                codec: Some(codec),
                width: track.width,
                height: track.height,
                trex: Trex::default(),
                edit_start: 0,
            })
        })
        .collect();
    Init { tracks }
}
