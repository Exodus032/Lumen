use std::sync::Mutex;

use lumen_common::tracks::{PixelFormat, Sample, TrackKind, TrackReader, VideoFrame};
use vp8_encoder::{Encoder, EncoderConfig, Picture};

use super::*;

const SSRC: u32 = 1111;
const RTX: u32 = 2222;

type Fed = Arc<Mutex<Vec<(u32, u32, Feed)>>>;

struct End {
    media: Media,
    fed: Fed,
}

fn end(now: Instant) -> End {
    let fed = Fed::default();
    let list = Arc::clone(&fed);
    let feed = move |id, epoch, f| {
        list.lock().unwrap().push((id, epoch, f));
        true
    };
    End {
        media: Media::new(Arc::new(feed), now),
        fed,
    }
}

fn config(
    kind: MediaKind,
    send: Option<SendConfig>,
    receive: Option<ReceiveConfig>,
) -> MediaConfig {
    MediaConfig {
        transceiver: 1,
        mid: "0".into(),
        kind,
        ids: ExtensionIds {
            mid: 4,
            abs_send_time: 2,
            transport_seq: 3,
            ..ExtensionIds::default()
        },
        cname: "c".into(),
        send: send.into_iter().collect(),
        receive,
    }
}

fn sender(rtx: bool) -> SendConfig {
    SendConfig {
        ssrc: SSRC,
        rtx: rtx.then_some((RTX, 97)),
        rid: None,
        payload: 96,
        codec: Codec::Vp8,
        track: None,
        active: true,
        max_bitrate: None,
        max_rate: None,
        scale: 1.0,
    }
}

fn receiver(kind: TrackKind, payloads: Vec<(u8, Codec)>) -> (ReceiveConfig, TrackReader) {
    let source = TrackSource::new(kind, || {});
    source.set_muted(true);
    let track = Track::new(&source);
    let reader = track.reader(1000, None);
    let config = ReceiveConfig {
        payloads,
        rtx: vec![(97, 96)],
        ssrcs: Vec::new(),
        fid: Vec::new(),
        source,
        track_id: "t".into(),
        info: Arc::default(),
    };
    (config, reader)
}

struct Link {
    a: End,
    b: End,
    now: Instant,
    seed: u32,
    /// Of 256 packets towards `b`.
    loss: u32,
    lost: u32,
}

impl Link {
    fn new(rtx: bool) -> (Link, TrackReader) {
        let now = Instant::now();
        let (mut a, mut b) = (end(now), end(now));
        a.media
            .configure(vec![config(MediaKind::Video, Some(sender(rtx)), None)]);
        let (receive, reader) = receiver(TrackKind::Video, vec![(96, Codec::Vp8)]);
        b.media
            .configure(vec![config(MediaKind::Video, None, Some(receive))]);
        let link = Link {
            a,
            b,
            now,
            seed: 12_345,
            loss: 0,
            lost: 0,
        };
        (link, reader)
    }

    fn run(&mut self, span: Duration) {
        let end = self.now + span;
        while self.now < end {
            self.now += Duration::from_millis(2);
            let now = self.now;
            self.a.media.on_timeout(now);
            self.b.media.on_timeout(now);
            loop {
                let mut quiet = true;
                while let Some(out) = self.a.media.poll_out(now) {
                    quiet = false;
                    match out {
                        Out::Rtp(p) | Out::Repeat(p) => {
                            self.seed = self
                                .seed
                                .wrapping_mul(1_664_525)
                                .wrapping_add(1_013_904_223);
                            if self.seed >> 24 < self.loss {
                                self.lost += 1;
                            } else {
                                self.b.media.rtp(&p, now);
                            }
                        }
                        Out::Rtcp(p) => self.b.media.rtcp(&p, now),
                    }
                }
                while let Some(out) = self.b.media.poll_out(now) {
                    quiet = false;
                    if let Out::Rtcp(p) = out {
                        self.a.media.rtcp(&p, now);
                    }
                }
                let fed = std::mem::take(&mut *self.b.fed.lock().unwrap());
                for (id, epoch, f) in fed {
                    self.b.media.feed(id, epoch, f, now);
                }
                if quiet {
                    break;
                }
            }
        }
    }
}

/// Frames whose brightness says their number.
struct Camera {
    encoder: Encoder,
    count: u8,
}

impl Camera {
    fn new() -> Camera {
        Camera {
            encoder: Encoder::new(EncoderConfig::new(320, 180, 30, 1_000_000)).unwrap(),
            count: 0,
        }
    }

    fn shoot(&mut self, link: &mut Link, key: bool) {
        self.count += 1;
        let mut f = VideoFrame::black(320, 180, PixelFormat::I420, 0);
        for (i, b) in f.data[..320 * 180].iter_mut().enumerate() {
            // (Noise makes frames of several packets.)
            *b = 2 * self.count + ((i * i / 7 + 5 * usize::from(self.count)) % 23) as u8;
        }
        let p = Picture::from_i420(&f.data, 320, 180).unwrap();
        let e = self.encoder.encode(&p, key).unwrap().unwrap();
        let frame = Encoded {
            key: e.keyframe,
            data: e.data,
            timestamp: u32::from(self.count) * 3000,
            level: None,
            size: (320, 180),
        };
        let now = link.now;
        link.a.media.feed(1, 0, Feed::Frame(frame), now);
    }
}

/// The numbers of the frames that arrived.
fn seen(reader: &TrackReader, want: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < want {
        let Some(Sample::Video(f)) = reader.next(Duration::from_secs(20)) else {
            break;
        };
        let mean = f.data[..320 * 180]
            .iter()
            .map(|b| u32::from(*b))
            .sum::<u32>()
            / (320 * 180);
        out.push((mean - 11).div_ceil(2) as u8);
    }
    out
}

#[test]
fn lost_video_packets_are_sent_again() {
    for rtx in [true, false] {
        let (mut link, reader) = Link::new(rtx);
        let mut camera = Camera::new();
        camera.shoot(&mut link, true);
        link.run(Duration::from_millis(100));
        link.loss = 40;
        for _ in 0..40 {
            camera.shoot(&mut link, false);
            link.run(Duration::from_millis(33));
        }
        link.loss = 0;
        camera.shoot(&mut link, false);
        link.run(Duration::from_secs(2));
        assert!(link.lost > 20, "{}", link.lost);
        let got = seen(&reader, 42);
        assert_eq!(got.len(), 42, "rtx {rtx}");
        for (i, n) in got.iter().enumerate() {
            assert!(n.abs_diff(i as u8 + 1) <= 1, "{got:?}");
        }
        // The receiver told when packets arrived.
        assert!(link.a.media.way_out.last.is_some());
        assert!(link.a.media.departures.waiting() < 200);
    }
}

#[test]
fn an_outage_is_repaired_with_a_requested_key_frame() {
    let (mut link, reader) = Link::new(true);
    let mut camera = Camera::new();
    camera.shoot(&mut link, true);
    link.run(Duration::from_millis(100));
    link.loss = 256;
    for _ in 0..30 {
        camera.shoot(&mut link, false);
        link.run(Duration::from_millis(33));
    }
    link.a.media.streams[0]
        .senders
        .first_mut()
        .unwrap()
        .history
        .clear();
    link.loss = 0;
    camera.shoot(&mut link, false);
    link.run(Duration::from_millis(1500));
    let asked = link.a.media.streams[0]
        .senders
        .first()
        .unwrap()
        .picture_losses;
    assert!(asked > 0);
    camera.shoot(&mut link, true);
    link.run(Duration::from_millis(200));
    let got = seen(&reader, 2);
    assert!(
        got[1] >= 31,
        "{got:?}: nothing is shown before the key frame"
    );
}

#[test]
fn feedback_controls_the_bitrate() {
    let (mut link, _reader) = Link::new(true);
    let ssrc = SSRC;
    let report = |lost_share| Report {
        ssrc,
        lost_share,
        ..Report::default()
    };
    let start = link.a.media.target;
    let now = link.now;
    // Unused bandwidth says nothing about more of it.
    link.a.media.on_reports(&[report(0)], now);
    assert_eq!(link.a.media.target, start);
    link.a.media.rates = [start; 4];
    link.a.media.on_reports(&[report(0)], now);
    assert!(link.a.media.target > start);
    link.a.media.on_reports(&[report(128)], now);
    assert!(link.a.media.target < start);
    let mut remb = Vec::new();
    Rtcp::Remb {
        bitrate: 100_000,
        media: vec![SSRC],
    }
    .encode(&mut remb, 9);
    link.a.media.rtcp(&remb, now);
    link.a.media.on_reports(&[report(0)], now);
    assert!(link.a.media.target < 110_001.0);
    // A receiver that grants a little more than the little it gets does not
    // hold a later, larger picture back.
    link.a.media.rates[1] = 50_000.0;
    link.a.media.rtcp(&remb, now);
    assert_eq!(link.a.media.limit, None);
    link.run(Duration::from_millis(10));
}

#[test]
fn a_growing_queue_lowers_the_estimate() {
    let start = Instant::now();
    let mut e = Estimate::new(start);
    for i in 0..500u64 {
        let sent = i * 10_000;
        e.packet(
            Some(send_time(sent as i64)),
            1250,
            start + Duration::from_micros(sent),
        );
    }
    let before = e.rate;
    assert!(before >= 1_000_000.0);
    for i in 500..900u64 {
        // Each packet takes a little longer than the one before.
        let sent = i * 10_000;
        let queue = (i - 500) * 1_000;
        e.packet(
            Some(send_time(sent as i64)),
            1250,
            start + Duration::from_micros(sent + queue),
        );
    }
    assert!(e.rate < 1_000_000.0, "{}", e.rate);
}

#[test]
fn sound_is_decoded_and_paced() {
    let now = Instant::now();
    let mut b = end(now);
    let codec = Codec::Audio(AudioCodec::Opus);
    let (receive, reader) = receiver(TrackKind::Audio, vec![(111, codec)]);
    b.media
        .configure(vec![config(MediaKind::Audio, None, Some(receive.clone()))]);
    assert!(receive.source.muted());
    let mut opus = kodecs_opus::Encoder::new(48_000, 2, kodecs_opus::Application::Voip).unwrap();
    for n in 0..20u16 {
        let pcm: Vec<f32> = (0..1920)
            .map(|i| ((usize::from(n) * 960 + i / 2) as f32 * 0.05).sin() * 0.5)
            .collect();
        let mut data = vec![0; 1000];
        let len = opus.encode_float(&pcm, &mut data).unwrap();
        let header = Header {
            payload_type: 111,
            marker: false,
            seq: 65_530u16.wrapping_add(n),
            timestamp: u32::from(n) * 960,
            ssrc: 5,
            mid: "0",
            rid: None,
            audio_level: None,
        };
        let ids = ExtensionIds {
            mid: 4,
            ..ExtensionIds::default()
        };
        b.media.rtp(&header.packet(&ids, &[&data[..len]]), now);
    }
    assert!(!receive.source.muted());
    let mut power = 0.0f32;
    for _ in 0..15 {
        let Some(Sample::Audio(block)) = reader.next(Duration::from_secs(20)) else {
            panic!("no sound")
        };
        assert_eq!((block.channels, block.frames()), (2, 960));
        power = power.max(block.samples.iter().map(|s| s * s).sum::<f32>() / 1920.0);
    }
    assert!((0.08..0.2).contains(&power), "{power}");
}

/// A peer that says it got nothing, over and over, with a round trip of no
/// time at all: what was sent is not sent again without an end.
#[test]
fn repetitions_stay_within_the_bitrate() {
    let (mut link, _reader) = Link::new(true);
    let a = &mut link.a.media;
    a.streams[0].senders[0].epoch = 1;
    let frame = Encoded {
        data: vec![5; 500_000],
        timestamp: 0,
        key: true,
        level: None,
        size: (640, 360),
    };
    a.feed(1, 1, Feed::Frame(frame), link.now);
    let first = a.streams[0].senders[0].history[0].seq;
    a.rtt = Some(Duration::ZERO);
    let mut request = Vec::new();
    Rtcp::Nack {
        media: SSRC,
        seqs: (0..200).map(|i| first.wrapping_add(i)).collect(),
    }
    .encode(&mut request, 1);
    for ms in 0..1000 {
        a.rtcp(&request, link.now + Duration::from_millis(ms));
    }
    let bytes: usize = a.first.iter().map(|p| p.0.len()).sum();
    // A second and a half at the starting bitrate.
    assert!((100_000..120_000).contains(&bytes), "{bytes}");
}

#[test]
fn hostile_media_packets_never_panic() {
    let (mut link, _reader) = Link::new(true);
    let mut seed = 3u32;
    let mut random = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };
    for n in 0..20_000u32 {
        let mut p = vec![
            0x80,
            96 + random() % 2 + random() % 2 * 128,
            random(),
            random(),
        ];
        p.extend([0, 0, random() % 3, random(), 0, 0, 0, random() % 8]);
        p.extend((0..random() % 40).map(|_| random()));
        if random() % 3 == 0 {
            p[0] = random();
        }
        link.now += Duration::from_millis(3);
        link.b.media.rtp(&p, link.now);
        p[1] = 200 + random() % 8;
        p[2] = 0;
        link.a.media.rtcp(&p, link.now);
        if n % 50 == 0 {
            link.run(Duration::from_millis(2));
        }
    }
    assert!(link.b.media.known.len() <= MAX_STREAMS);
}
