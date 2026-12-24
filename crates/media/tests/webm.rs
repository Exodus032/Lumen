//! WebM demuxing, MSE segment parsing and platform decoding tests.

use lumen_media::mp4::Kind;
use lumen_media::webm::{self, BlockFrame, Header};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR")))
        .expect("fixture present")
}

fn video_fixture() -> Vec<u8> {
    fixture("tiny-vp9-opus.webm")
}

/// Walk the clusters of a complete file into block frames.
fn demux_all(data: &[u8], scan: &webm::Scan) -> (Header, Vec<BlockFrame>) {
    let header = scan.header.clone();
    let mut frames = Vec::new();
    let mut pos = scan.first_cluster.expect("first cluster") as usize;
    while pos + 2 <= data.len() {
        let Some(element) = webm::ebml::read_element(data, pos) else {
            break;
        };
        let Some(size) = element.size else {
            break;
        };
        let start = pos + element.header;
        let end = start + size as usize;
        if end > data.len() {
            break;
        }
        if element.id == webm::ID_CLUSTER {
            webm::parse_cluster(&data[start..end], &header, &mut frames);
        }
        pos = end;
    }
    (header, frames)
}

#[test]
fn header_reports_vp9_and_opus_tracks() {
    let data = video_fixture();
    let scan = webm::scan(&data).expect("scan");
    assert!(scan.first_cluster.is_some());
    let header = &scan.header;
    assert_eq!(header.tracks.len(), 2, "{:?}", header.tracks);
    let video = header
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Video)
        .expect("video track");
    assert_eq!(video.codec_id, "V_VP9");
    assert_eq!((video.width, video.height), (320, 180));
    let audio = header
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Audio)
        .expect("audio track");
    assert_eq!(audio.codec_id, "A_OPUS");
    assert_eq!(audio.sample_rate, 48_000);
    assert!(
        audio
            .codec_private
            .as_ref()
            .is_some_and(|head| head.starts_with(b"OpusHead"))
    );
    // ~1 s of media in the Info duration.
    let duration = header.duration.expect("duration");
    assert!((duration - 1.0).abs() < 0.1, "{duration}");
}

#[test]
fn clusters_yield_keyframed_video_and_audio_packets() {
    let data = video_fixture();
    let scan = webm::scan(&data).expect("scan");
    let (header, frames) = demux_all(&data, &scan);
    assert!(!frames.is_empty());
    let video = header
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Video)
        .expect("video");
    let video_frames: Vec<&BlockFrame> = frames
        .iter()
        .filter(|frame| frame.track == video.number)
        .collect();
    let audio_frames = frames.len() - video_frames.len();
    assert_eq!(video_frames.len(), 30, "one second at 30 fps");
    assert!(audio_frames >= 40, "Opus packets: {audio_frames}");
    // First frame is a keyframe and no decoded frame goes backwards.
    assert!(video_frames[0].keyframe);
    let mut last = f64::NEG_INFINITY;
    for frame in &video_frames {
        assert!(frame.time + 1e-9 >= last, "monotonic: {}", frame.time);
        last = frame.time;
        assert!(frame.duration > 0.0, "frame duration filled in");
        assert!(!frame.data.is_empty());
    }
    assert!((last - 29.0 / 30.0).abs() < 0.1, "last video time {last}");
    // Audio packets carry a real duration (Opus TOC) and a start time.
    let audio = header
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Audio)
        .expect("audio");
    let audio_frames: Vec<&BlockFrame> = frames
        .iter()
        .filter(|frame| frame.track == audio.number)
        .collect();
    assert!(audio_frames.iter().any(|frame| frame.duration > 0.0));
    assert!(audio_frames.iter().all(|frame| frame.time >= 0.0));
}

#[test]
fn cues_point_into_the_cluster_stream() {
    let data = video_fixture();
    let scan = webm::scan(&data).expect("scan");
    let seek = scan
        .seeks
        .iter()
        .find(|seek| seek.id == webm::ID_CUES)
        .expect("SeekHead entry for Cues");
    let position = scan.segment_start as usize + seek.position as usize;
    let element = webm::ebml::read_element(&data, position).expect("cues header");
    assert_eq!(element.id, webm::ID_CUES);
    let size = element.size.expect("cues size") as usize;
    let start = position + element.header;
    let mut cues = Vec::new();
    webm::parse_cues(
        &data[start..start + size],
        &scan.header,
        scan.segment_start,
        &mut cues,
    );
    assert!(!cues.is_empty());
    let first = cues.iter().map(|cue| cue.cluster).min().expect("cluster");
    assert!(first >= scan.segment_start);
    assert!(cues.first().is_some_and(|cue| cue.time >= 0.0));
}

#[test]
fn vp8_vorbis_header_recognises_both_tracks() {
    let data = fixture("tiny-vp8-vorbis.webm");
    let scan = webm::scan(&data).expect("scan");
    let tracks = &scan.header.tracks;
    assert_eq!(tracks.len(), 2, "{tracks:?}");
    let vp8 = tracks
        .iter()
        .find(|track| track.codec_id == "V_VP8")
        .expect("VP8 track");
    let codec = vp8.codec().expect("VP8 codec");
    assert!(matches!(codec, lumen_media::mp4::Codec::Vp8 { .. }));
    let vorbis = tracks
        .iter()
        .find(|track| track.codec_id == "A_VORBIS")
        .expect("Vorbis track");
    let codec = vorbis.codec().expect("Vorbis recognised");
    assert!(matches!(codec, lumen_media::mp4::Codec::Vorbis { .. }));
}

#[test]
fn mse_parser_accepts_arbitrary_append_boundaries() {
    let data = video_fixture();
    let mut parser = webm::SegmentParser::new();
    let mut init = None;
    let mut samples = 0usize;
    let mut video_samples = 0usize;
    let mut audio_samples = 0usize;
    for chunk in data.chunks(7) {
        let append = parser.append(chunk).expect("append");
        if let Some(segment) = append.init {
            init = Some(segment);
        }
        for sample in append.samples {
            samples += 1;
            let Some(track) = init
                .as_ref()
                .and_then(|init| init.tracks.iter().find(|track| track.id == sample.track_id))
            else {
                continue;
            };
            match track.kind {
                Kind::Video => video_samples += 1,
                Kind::Audio => audio_samples += 1,
            }
            assert!(sample.dur >= 0.0);
            assert!(!sample.data.is_empty());
        }
    }
    let init = init.expect("initialization segment");
    assert_eq!(init.tracks.len(), 2);
    assert_eq!(video_samples, 30, "all video frames");
    assert!(audio_samples >= 40, "all audio packets: {audio_samples}");
    assert!(samples >= 70);
    // The init's video codec is the one the decoder needs.
    let video = init
        .tracks
        .iter()
        .find(|track| track.kind == Kind::Video)
        .expect("video");
    assert!(matches!(
        video.codec,
        Some(lumen_media::mp4::Codec::Vp9 { .. })
    ));
    assert_eq!((video.width, video.height), (320, 180));
}

/// YouTube sends a film's Segment header with the size of the whole film,
/// and its clusters in pieces.
#[test]
fn mse_parser_takes_long_segments_and_frames_as_they_arrive() {
    let mut data = video_fixture();
    let segment = webm::ID_SEGMENT.to_be_bytes();
    let at = data.windows(4).position(|w| w == segment).expect("Segment") + 4;
    assert_eq!(data[at], 1, "an eight-byte size");
    data[at + 1..at + 8].copy_from_slice(&(6u64 << 30).to_be_bytes()[1..]);
    let scan = webm::scan(&data).expect("scan");
    let cluster = scan.first_cluster.expect("cluster") as usize;

    let mut whole = webm::SegmentParser::new();
    let all = whole.append(&data).expect("append").samples;
    let mut parser = webm::SegmentParser::new();
    assert!(
        parser
            .append(&data[..cluster])
            .expect("append")
            .init
            .is_some()
    );
    let half = cluster + (data.len() - cluster) / 2;
    let mut samples = parser.append(&data[cluster..half]).expect("append").samples;
    assert!(
        samples.len() > all.len() / 4,
        "{} of {}",
        samples.len(),
        all.len()
    );
    samples.extend(parser.append(&data[half..]).expect("append").samples);
    assert_eq!(samples, all);
    assert!(all.iter().all(|s| s.dur > 0.0));
}

#[test]
fn mse_parser_rejects_media_before_initialization() {
    let data = video_fixture();
    let scan = webm::scan(&data).expect("scan");
    let start = scan.first_cluster.expect("cluster") as usize;
    let mut parser = webm::SegmentParser::new();
    let error = parser.append(&data[start..]).expect_err("needs init");
    assert!(error.contains("initialization"), "{error}");
}

#[test]
fn mse_parser_timestamp_offset_and_window() {
    let data = video_fixture();
    let mut parser = webm::SegmentParser::new();
    let mut samples = Vec::new();
    for chunk in data.chunks(4096) {
        let append = parser.append(chunk).expect("append");
        samples.extend(append.samples);
    }
    assert!(!samples.is_empty());
    let baseline = samples
        .iter()
        .map(|sample| sample.pts)
        .fold(f64::INFINITY, f64::min);

    let mut parser = webm::SegmentParser::new();
    parser.timestamp_offset = 10.0;
    parser.window = Some((10.2, 10.8));
    let mut windowed = Vec::new();
    for chunk in data.chunks(4096) {
        let append = parser.append(chunk).expect("append");
        windowed.extend(append.samples);
    }
    assert!(!windowed.is_empty());
    for sample in &windowed {
        assert!(sample.pts >= 10.2 - 1e-6, "{} ", sample.pts);
    }
    assert!(
        windowed
            .iter()
            .map(|sample| sample.pts)
            .fold(f64::INFINITY, f64::min)
            < 10.8
    );
    assert!(baseline.abs() < 0.5);
}

#[cfg(windows)]
mod platform {
    use super::*;
    use lumen_media::convert::Nv12Frame;
    use lumen_media::decode::{OpusDecoder, StoreCodec, StoreDecoder};
    use lumen_media::mp4::Codec;

    /// The store VP9 decoder MFT needs Media Foundation started (the browser
    /// does this in `MediaEngine::media_foundation_available`).
    fn ensure_mf() {
        let _ = lumen_media::MediaEngine::new().media_foundation_available();
    }

    #[test]
    fn vp9_frame_decodes_to_nv12() {
        ensure_mf();
        let data = video_fixture();
        let scan = webm::scan(&data).expect("scan");
        let (header, frames) = demux_all(&data, &scan);
        let video = header
            .tracks
            .iter()
            .find(|track| track.kind == Kind::Video)
            .expect("video");
        let Some(Codec::Vp9 { width, height, .. }) = video.codec() else {
            panic!("expected VP9");
        };
        let mut decoder = StoreDecoder::new(StoreCodec::Vp9, width, height).expect("VP9 decoder");
        let mut decoded: Vec<Nv12Frame> = Vec::new();
        for frame in &frames {
            if frame.track != video.number {
                continue;
            }
            decoder
                .push(&frame.data, frame.time, frame.duration, frame.keyframe)
                .expect("push");
            while let Some(out) = decoder.pull().expect("pull") {
                decoded.push(out);
            }
        }
        decoder.signal_eos().expect("eos");
        while let Some(out) = decoder.pull().expect("drain") {
            decoded.push(out);
        }
        assert!(decoded.len() >= 25, "decoded {} frames", decoded.len());
        let frame = &decoded[0];
        assert_eq!((frame.width, frame.height), (320, 180));
        assert!(!frame.data.is_empty());
        // The test pattern is not a black frame.
        assert!(
            frame.data[..frame.data.len() / 2]
                .iter()
                .any(|&byte| byte > 32)
        );
    }

    #[test]
    fn vp8_frame_decodes_with_the_same_mft() {
        ensure_mf();
        let data = fixture("tiny-vp8-vorbis.webm");
        let scan = webm::scan(&data).expect("scan");
        let (header, frames) = demux_all(&data, &scan);
        let video = header
            .tracks
            .iter()
            .find(|track| track.kind == Kind::Video)
            .expect("video");
        let Some(Codec::Vp8 { width, height, .. }) = video.codec() else {
            panic!("expected VP8");
        };
        let mut decoder = StoreDecoder::new(StoreCodec::Vp8, width, height).expect("VP8 decoder");
        let mut count = 0;
        for frame in &frames {
            if frame.track != video.number {
                continue;
            }
            decoder
                .push(&frame.data, frame.time, frame.duration, frame.keyframe)
                .expect("push");
            while decoder.pull().expect("pull").is_some() {
                count += 1;
            }
        }
        decoder.signal_eos().expect("eos");
        while decoder.pull().expect("drain").is_some() {
            count += 1;
        }
        assert!(count >= 20, "decoded {count} VP8 frames");
    }

    #[test]
    fn opus_packets_decode_to_one_second_of_pcm() {
        ensure_mf();
        let data = video_fixture();
        let scan = webm::scan(&data).expect("scan");
        let (header, frames) = demux_all(&data, &scan);
        let audio = header
            .tracks
            .iter()
            .find(|track| track.kind == Kind::Audio)
            .expect("audio");
        let Codec::Opus {
            codec_private,
            rate,
            channels,
        } = audio.codec().expect("Opus")
        else {
            panic!("expected Opus");
        };
        let mut decoder = OpusDecoder::new(&codec_private, rate, channels).expect("Opus decoder");
        let out_channels = decoder.channels() as usize;
        let sample_rate = decoder.sample_rate();
        let mut pcm: Vec<f32> = Vec::new();
        for frame in &frames {
            if frame.track != audio.number {
                continue;
            }
            decoder.push(&frame.data, frame.time).expect("push");
            while let Some(buffer) = decoder.pull().expect("pull") {
                pcm.extend(buffer);
            }
        }
        decoder.signal_eos().expect("eos");
        while let Some(buffer) = decoder.pull().expect("drain") {
            pcm.extend(buffer);
        }
        let produced = pcm.len() / out_channels;
        let expected = sample_rate as f64;
        assert!(
            (produced as f64 - expected).abs() <= expected * 0.15,
            "{produced} samples vs {expected}"
        );
        let rms = (pcm.iter().map(|sample| sample * sample).sum::<f32>() / pcm.len() as f32).sqrt();
        assert!(rms > 0.01, "silent Opus output: rms {rms}");
    }
}
