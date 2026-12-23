use std::sync::mpsc::{Receiver, channel};

use lumen_common::tracks::{PixelFormat, Track, TrackKind, TrackSource};

use super::*;
use crate::mp4::{Kind, SegmentParser};

struct Take {
    video: Arc<TrackSource>,
    audio: Arc<TrackSource>,
    tracks: [Arc<Track>; 2],
    recorder: Box<dyn MediaRecorder>,
    events: Receiver<RecorderEvent>,
}

fn take(mime: &str, timeslice: Option<Duration>) -> Take {
    let video = TrackSource::new(TrackKind::Video, || {});
    let audio = TrackSource::new(TrackKind::Audio, || {});
    let tracks = [Track::new(&video), Track::new(&audio)];
    let (tx, events) = channel();
    let options = RecorderOptions {
        mime: mime.to_owned(),
        video: Some(Arc::clone(&tracks[0])),
        audio: Some(Arc::clone(&tracks[1])),
        video_bitrate: 1_000_000,
        audio_bitrate: 128_000,
        timeslice,
    };
    let recorder = start(options, Box::new(move |e| drop(tx.send(e)))).expect("recorder");
    Take {
        video,
        audio,
        tracks,
        recorder,
        events,
    }
}

impl Take {
    /// One picture and 40 ms of sound at `ms`.
    fn push(&self, ms: i64, luma: u8) {
        let mut frame = VideoFrame::black(160, 120, PixelFormat::I420, ms * 1000);
        frame.data[..160 * 120].fill(luma);
        self.video.push_video(Arc::new(frame));
        self.audio.push_audio(Arc::new(AudioBlock {
            channels: 1,
            timestamp_us: ms * 1000,
            samples: vec![0.25; 1920],
        }));
    }

    fn next(&self) -> RecorderEvent {
        self.events
            .recv_timeout(Duration::from_secs(60))
            .expect("event")
    }
}

/// `(kind, pts in ms, keyframe)` of a fragmented MP4 file.
fn samples(file: &[u8]) -> Vec<(Kind, i64, bool)> {
    let mut parser = SegmentParser::new();
    let out = parser.append(file).expect("valid MP4");
    let init = parser.init().expect("header").clone();
    let kind = |id| init.tracks.iter().find(|t| t.id == id).unwrap().kind;
    out.samples
        .iter()
        .map(|s| (kind(s.track_id), (s.pts * 1000.0).round() as i64, s.keyframe))
        .collect()
}

#[test]
fn types_are_those_with_an_encoder() {
    let yes = [
        ("", "video/mp4;codecs=avc1,mp4a.40.2"),
        ("video/mp4", "video/mp4;codecs=avc1,mp4a.40.2"),
        (
            "video/mp4;codecs=\"avc1.42E01E,mp4a.40.2\"",
            "video/mp4;codecs=avc1,mp4a.40.2",
        ),
        ("video/mp4;codecs=avc1.64001F", "video/mp4;codecs=avc1,mp4a.40.2"),
        ("video/webm", "video/x-matroska;codecs=avc1,pcm"),
        ("VIDEO/WEBM;foo=bar", "video/x-matroska;codecs=avc1,pcm"),
        ("video/webm; codecs=\"h264, pcm\"", "video/x-matroska;codecs=avc1,pcm"),
        ("video/x-matroska;codecs=avc1", "video/x-matroska;codecs=avc1,pcm"),
    ];
    for (mime, actual) in yes {
        assert_eq!(recorder_type(mime, true, true).as_deref(), Some(actual), "{mime}");
    }
    for mime in [
        "video/webm;codecs=vp8",
        "video/webm;codecs=vp9,opus",
        "video/webm;codecs=mp4a.40.2",
        "video/mp4;codecs=h264",
        "video/mp4;codecs=avc1.7A001F",
        "video/mp4;codecs=avc3",
        "VIDEO/MP4",
        "video/mpeg",
        "audio/ogg",
        "foo",
        ";codecs=avc1",
    ] {
        assert_eq!(recorder_type(mime, true, true), None, "{mime}");
    }
    let audio = |mime| recorder_type(mime, false, true);
    assert_eq!(audio("").as_deref(), Some("audio/mp4;codecs=mp4a.40.2"));
    assert_eq!(audio("audio/webm").as_deref(), Some("audio/webm;codecs=pcm"));
    assert_eq!(audio("audio/webm;codecs=opus"), None);
    assert_eq!(audio("audio/webm;codecs=h264"), None);
    assert_eq!(recorder_type("audio/mp4", true, true), None);
}

#[test]
fn a_recording_has_every_frame_at_its_time_without_the_pause() {
    let t = take("video/mp4;codecs=avc1", None);
    for i in 0..10 {
        t.push(i * 40, 100);
    }
    let RecorderEvent::Started(mime) = t.next() else {
        panic!("not started");
    };
    let profile = mime.strip_prefix("video/mp4;codecs=avc1.42").expect(&mime);
    assert!(profile.ends_with(",mp4a.40.2"), "{mime}");
    t.recorder.stop();
    let RecorderEvent::Data(file) = t.next() else {
        panic!("no data");
    };
    assert_eq!(t.next(), RecorderEvent::Stopped);
    let all = samples(&file);
    let video: Vec<_> = all.iter().filter(|s| s.0 == Kind::Video).collect();
    let times: Vec<i64> = video.iter().map(|s| s.1).collect();
    assert_eq!(times, (0..10).map(|i| i * 40).collect::<Vec<_>>());
    assert!(video[0].2 && !video[1].2);
    let sound = all.iter().filter(|s| s.0 == Kind::Audio).count();
    assert!((18..=21).contains(&sound), "0.4 s in {sound} packets");
    let movie = crate::mp4::Movie::parse(&file).expect("movie");
    assert!(movie.fragmented && movie.duration >= 0.4, "{}", movie.duration);

    assert_eq!(recorded_time(&[(10, 20), (30, i64::MAX)], 5), Some(5));
    assert_eq!(recorded_time(&[(10, 20), (30, i64::MAX)], 10), None);
    assert_eq!(recorded_time(&[(10, 20), (30, i64::MAX)], 25), Some(15));
    assert_eq!(recorded_time(&[(10, 20), (30, i64::MAX)], 99), None);
}

#[test]
fn flushed_pieces_make_one_file() {
    for mime in ["video/mp4", "video/webm"] {
        let t = take(mime, None);
        for i in 0..5 {
            t.push(i * 40, 60);
        }
        assert!(matches!(t.next(), RecorderEvent::Started(_)));
        t.recorder.flush();
        let RecorderEvent::Data(mut file) = t.next() else {
            panic!("no data");
        };
        assert!(!file.is_empty());
        for i in 5..10 {
            t.push(i * 40, 60);
        }
        // All tracks end: the rest comes by itself.
        t.tracks.iter().for_each(|t| t.stop());
        let mut events = Vec::new();
        loop {
            match t.next() {
                RecorderEvent::Data(more) => file.extend(more),
                RecorderEvent::Stopped => break,
                other => events.push(other),
            }
        }
        assert_eq!(events, [RecorderEvent::TracksEnded]);
        let pictures = if mime == "video/mp4" {
            samples(&file).iter().filter(|s| s.0 == Kind::Video).count()
        } else {
            let mut parser = crate::webm::SegmentParser::new();
            let out = parser.append(&file).expect("valid");
            assert_eq!(parser.init().unwrap().tracks.len(), 2);
            out.samples.iter().filter(|s| s.track_id == 1).count()
        };
        assert_eq!(pictures, 10, "{mime}");
    }
}

#[test]
fn a_dropped_recorder_leaves_its_tracks() {
    let t = take("", None);
    t.push(0, 50);
    assert!(t.video.wanted());
    drop(t.recorder);
    let deadline = Instant::now() + Duration::from_secs(60);
    while t.video.wanted() || t.audio.wanted() {
        assert!(Instant::now() < deadline, "still reading");
        std::thread::sleep(Duration::from_millis(1));
    }
    let left: Vec<_> = t.events.iter().collect();
    assert!(!left.contains(&RecorderEvent::Stopped));
}

#[test]
fn pictures_get_a_size_the_encoder_takes() {
    assert_eq!(coded_size(640, 480), (640, 480));
    assert_eq!(coded_size(641, 361), (640, 360));
    assert_eq!(coded_size(20, 10), (96, 48));
    assert_eq!(coded_size(8192, 4608), (4096, 2304));
    assert_eq!(coded_size(5000, 1), (4096, 48));
}
