//! MSE (`SourceBuffer.appendBuffer`) parser for WebM: initialization segments
//! (`Info`/`Tracks`) and media segments (`Cluster`s), split at arbitrary byte
//! boundaries like the MP4 segment parser.

use crate::mp4::fragment::{Append, FragTrack, Init, MAX_SAMPLES, ParsedSample};
use crate::mp4::{Kind, Trex};

use super::ebml;
use super::{
    BlockFrame, DEFAULT_TIMECODE_SCALE, Header, ID_CLUSTER, ID_CLUSTER_TIMECODE, ID_EBML, ID_INFO,
    ID_SEGMENT, ID_TRACKS, MAX_ELEMENT, MAX_PENDING, parse_blocks, parse_info, parse_tracks,
};

/// Incremental WebM parser state (one per `SourceBuffer`).
#[derive(Default)]
pub struct SegmentParser {
    pending: Vec<u8>,
    header: Option<Header>,
    init: Option<Init>,
    /// The Cluster being read.
    cluster: Option<Cluster>,
    /// The last block of a track, if it does not say how long it lasts: the
    /// next one tells.
    held: Vec<BlockFrame>,
    /// How long the last block of each track was.
    lengths: Vec<(u64, f64)>,
}

struct Cluster {
    /// Bytes left (`None`: until something else begins).
    left: Option<usize>,
    time: i64,
}

impl SegmentParser {
    pub fn new() -> SegmentParser {
        SegmentParser::default()
    }

    pub fn init(&self) -> Option<&Init> {
        self.init.as_ref()
    }

    /// Whether the bytes so far end inside a media segment (a Cluster that
    /// does not say how long it is may end anywhere).
    pub fn in_segment(&self) -> bool {
        let cluster = self.cluster.as_ref();
        cluster.is_some_and(|c| c.left.is_some() || !self.pending.is_empty())
    }

    /// Bytes buffered for an incomplete element (diagnostics/tests).
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// `SourceBuffer.abort()`: discard the partial element, keep the init.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.cluster = None;
        self.held.clear();
    }

    /// Drop the initialization segment (`SourceBuffer.changeType`).
    pub fn clear_init(&mut self) {
        self.init = None;
        self.header = None;
    }

    /// Feed bytes; returns the init segment (when this append completed one)
    /// and every sample that was.
    pub fn append(&mut self, bytes: &[u8]) -> Result<Append, String> {
        if bytes.is_empty() {
            return Ok(Append::default());
        }
        if self.pending.len() + bytes.len() > MAX_PENDING {
            return Err("WebM append exceeds the parser buffer budget".to_owned());
        }
        self.pending.extend_from_slice(bytes);
        let pending = std::mem::take(&mut self.pending);
        let mut out = Append::default();
        let mut frames = Vec::new();
        let mut at = 0;
        let result = self.complete_elements(&pending, &mut at, &mut out, &mut frames);
        self.pending = pending;
        // (Once per append: a block may have a few bytes.)
        crate::segment::consumed(&mut self.pending, at);
        result?;
        if let Some(header) = &self.header {
            self.push_samples(&frames, header, &mut out.samples)?;
        }
        Ok(out)
    }

    /// Parse the complete elements of `pending` from `at` on, moving it
    /// behind each one. Segments and Clusters are entered: their children
    /// follow, however long they are.
    fn complete_elements(
        &mut self,
        pending: &[u8],
        at: &mut usize,
        out: &mut Append,
        frames: &mut Vec<BlockFrame>,
    ) -> Result<(), String> {
        while pending.len() - *at >= 2 {
            let Some(element) = ebml::read_element(pending, *at) else {
                // The ID/size bytes may straddle an append boundary; a header
                // is at most 12 bytes (4-byte ID + 8-byte size).
                if pending.len() - *at < 12 {
                    break;
                }
                return Err("invalid WebM element header".to_owned());
            };
            let body = *at + element.header;
            match element.id {
                ID_SEGMENT => {
                    *at = body;
                    continue;
                }
                ID_CLUSTER => {
                    if self.header.is_none() {
                        return Err("WebM cluster before initialization segment".to_owned());
                    }
                    self.release_held(frames);
                    self.cluster = Some(Cluster {
                        left: element.size.map(|size| size as usize),
                        time: 0,
                    });
                    *at = body;
                    continue;
                }
                _ => {}
            }
            let size = element
                .size
                .ok_or_else(|| format!("unknown-size WebM element 0x{:X}", element.id))?;
            if size > MAX_ELEMENT {
                return Err(format!("WebM element 0x{:X} too large", element.id));
            }
            let end = body + size as usize;
            let Some(payload) = pending.get(body..end) else {
                break;
            };
            match element.id {
                ID_EBML => {
                    // A new initialization segment starts here.
                    self.end_tracks(frames, &mut out.samples)?;
                    self.cluster = None;
                    self.header = Some(Header {
                        timecode_scale: DEFAULT_TIMECODE_SCALE,
                        ..Header::default()
                    });
                }
                ID_INFO | ID_TRACKS => {
                    if element.id == ID_TRACKS {
                        self.end_tracks(frames, &mut out.samples)?;
                    }
                    let header = self.header.get_or_insert_with(|| Header {
                        timecode_scale: DEFAULT_TIMECODE_SCALE,
                        ..Header::default()
                    });
                    if element.id == ID_INFO {
                        parse_info(payload, header);
                    } else {
                        header.tracks = parse_tracks(payload);
                        let init = init_from(header);
                        // (Sound first, as in Chrome.)
                        for kind in [Kind::Audio, Kind::Video] {
                            let mut tracks = header.tracks.iter().filter(|t| t.kind == kind);
                            if let Some(id) = tracks.find_map(|t| t.key_id.as_ref()) {
                                out.init_data.push(("webm", id.to_vec()));
                            }
                        }
                        self.init = Some(init.clone());
                        out.init = Some(init);
                    }
                }
                ID_CLUSTER_TIMECODE => {
                    if let Some(cluster) = &mut self.cluster {
                        cluster.time = ebml::uint(payload) as i64;
                    }
                }
                id => {
                    if let (Some(cluster), Some(header)) = (&self.cluster, &self.header) {
                        let mut blocks = Vec::new();
                        parse_blocks(id, payload, cluster.time, header, &mut blocks);
                        blocks.retain(|b| header.track(b.track).is_some());
                        for block in blocks {
                            self.time_block(block, frames);
                        }
                        // (A seven-byte block can lace 256 empty frames.)
                        if frames.len() > MAX_SAMPLES {
                            return Err("too many samples in one append".to_owned());
                        }
                    }
                }
            }
            if let Some(left) = self.cluster.as_mut().and_then(|c| c.left.as_mut()) {
                *left = left.saturating_sub(end - *at);
                if *left == 0 {
                    self.cluster = None;
                    self.release_held(frames);
                }
            }
            *at = end;
        }
        Ok(())
    }

    /// Hand `block` out once it is known how long it lasts.
    fn time_block(&mut self, block: BlockFrame, out: &mut Vec<BlockFrame>) {
        if let Some(i) = self.held.iter().position(|h| h.track == block.track) {
            let mut before = self.held.swap_remove(i);
            before.duration = block.time - before.time;
            self.finish_block(before, out);
        }
        if block.duration > 0.0 {
            self.finish_block(block, out);
        } else {
            self.held.push(block);
        }
    }

    /// Other tracks follow: hand out everything of the present ones.
    fn end_tracks(
        &mut self,
        frames: &mut Vec<BlockFrame>,
        out: &mut Vec<ParsedSample>,
    ) -> Result<(), String> {
        self.release_held(frames);
        if let Some(header) = &self.header {
            self.push_samples(&std::mem::take(frames), header, out)?;
        }
        self.lengths.clear();
        Ok(())
    }

    /// No block follows in time to tell how long the held ones last.
    fn release_held(&mut self, out: &mut Vec<BlockFrame>) {
        for block in std::mem::take(&mut self.held) {
            self.finish_block(block, out);
        }
    }

    fn finish_block(&mut self, mut block: BlockFrame, out: &mut Vec<BlockFrame>) {
        let known = self.lengths.iter_mut().find(|(t, _)| *t == block.track);
        if block.duration <= 0.0 {
            let track = self.header.as_ref().and_then(|h| h.track(block.track));
            let stated = track.map_or(0.0, |t| t.default_duration_ns as f64 / 1e9);
            let usual = known.as_ref().map(|(_, length)| *length);
            block.duration = if stated > 0.0 {
                stated
            } else {
                usual.unwrap_or(0.02)
            };
        }
        match known {
            Some((_, length)) => *length = block.duration,
            None => self.lengths.push((block.track, block.duration)),
        }
        out.push(block);
    }

    fn push_samples(
        &self,
        frames: &[BlockFrame],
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
                    | "V_AV1"
                    | "V_MPEG4/ISO/AVC"
                    | "A_OPUS"
                    | "A_VORBIS"
                    | "A_AAC"
                    | "A_PCM/FLOAT/IEEE"
                    | "A_PCM/INT/LIT"
            ) {
                continue;
            }
            if out.len() >= MAX_SAMPLES {
                return Err("too many samples in one append".to_owned());
            }
            out.push(ParsedSample {
                track_id: frame.track as u32,
                dts: frame.time,
                pts: frame.time,
                dur: frame.duration,
                keyframe: frame.keyframe,
                data: frame.data.clone(),
                crypt: frame.crypt.clone(),
                alpha: frame.alpha.clone(),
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
            let (width, height) = track.display_size();
            Some(FragTrack {
                id: track.number as u32,
                kind: track.kind,
                timescale: 1_000_000_000,
                codec: Some(codec),
                width,
                height,
                turn: track.turn,
                trex: Trex::default(),
                crypt: None,
                encrypted: track.key_id.is_some(),
                edit_start: 0,
            })
        })
        .collect();
    Init {
        tracks,
        duration: header.duration.filter(|&d| d > 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(id: u32, body: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = id
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        let size = (body.len() as u32 | 0x1000_0000).to_be_bytes();
        [&id[..], &size, body].concat()
    }

    /// In one Cluster: each list of tracks names another one, whose only
    /// block waits for the next to know how long it lasts.
    #[test]
    fn tracks_that_come_and_go_leave_nothing_behind() {
        use crate::webm::{
            ID_CODEC_ID, ID_SIMPLE_BLOCK, ID_TRACK_ENTRY, ID_TRACK_NUMBER, ID_TRACK_TYPE,
        };
        let mut parser = SegmentParser::new();
        let mut data = element(ID_EBML, &[]);
        for number in 1..=500u32 {
            let entry = [
                element(ID_TRACK_NUMBER, &number.to_be_bytes()),
                element(ID_TRACK_TYPE, &[1]),
                element(ID_CODEC_ID, b"V_VP8"),
            ];
            data.extend(element(
                ID_TRACKS,
                &element(ID_TRACK_ENTRY, &entry.concat()),
            ));
            if number == 1 {
                data.extend(ID_CLUSTER.to_be_bytes());
                data.push(0xFF);
            }
            let block = [&(number | 0x1000_0000).to_be_bytes()[..], &[0, 0, 0x80, 7]];
            data.extend(element(ID_SIMPLE_BLOCK, &block.concat()));
        }
        let out = parser.append(&data).expect("append");
        assert!(parser.held.len() <= 1, "{}", parser.held.len());
        assert!(parser.lengths.len() <= 1, "{}", parser.lengths.len());
        assert_eq!(out.samples.len(), 499, "what waited is given out");
    }
}
