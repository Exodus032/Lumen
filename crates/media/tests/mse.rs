//! End-to-end MSE test: split-box appends into two SourceBuffers, then muted
//! playback to `Ended`.

#![cfg(windows)]

mod common;

use std::time::Duration;

use common::Progress;
use lumen_common::media::{MediaPlayer, PlayerEvent, PlayerState, ReadyState};
use lumen_media::player::Player;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn append_in_slices(player: &mut Player, sb: u32, bytes: &[u8], slice: usize) -> usize {
    let mut inits = 0;
    for chunk in bytes.chunks(slice) {
        let result = player.append(sb, chunk).expect("append");
        if result.init_segment {
            inits += 1;
        }
    }
    inits
}

#[test]
fn mse_appends_split_segments_and_plays_to_end() {
    let video = fixture("tiny-frag-v.mp4");
    let audio = fixture("tiny-frag-a.mp4");
    let mut player = Player::open_media_source(true, None);
    let video_sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
        .expect("video SourceBuffer");
    let audio_sb = player
        .add_source_buffer("audio/mp4; codecs=\"mp4a.40.2\"")
        .expect("audio SourceBuffer");
    assert!(
        player
            .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
            .is_none(),
        "one SourceBuffer per track kind"
    );

    // Init segments split across many appends (the parser must buffer them).
    assert_eq!(append_in_slices(&mut player, video_sb, &video, 7), 1);
    assert_eq!(append_in_slices(&mut player, audio_sb, &audio, 7), 1);
    let ranges = player.buffered(video_sb);
    assert!(!ranges.is_empty());
    assert!(ranges[0].1 > 1.5, "{ranges:?}");
    let audio_ranges = player.buffered(audio_sb);
    assert!(!audio_ranges.is_empty());
    assert!(audio_ranges[0].1 > 1.5, "{audio_ranges:?}");

    player.set_duration(2.0);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    let mut events: Vec<PlayerEvent> = Vec::new();
    loop {
        progress.check(&player);
        events.extend(player.take_events());
        let _ = player.surface().current_frame();
        if events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Ended))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state: PlayerState = player.state();
    assert!(state.frames_presented > 0, "{state:?}");
    assert_eq!(state.video_size, Some((160, 90)));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, PlayerEvent::ReadyState(ReadyState::HaveMetadata))),
        "{events:?}"
    );
    assert!((state.current_time - 2.0).abs() < 0.1, "{state:?}");
}

#[test]
fn source_buffer_quota_and_removal() {
    let mut player = Player::open_media_source(false, None);
    let sb = player
        .add_source_buffer("audio/mp4; codecs=\"mp4a.40.2\"")
        .expect("audio SourceBuffer");
    let audio = fixture("tiny-frag-a.mp4");
    player.append(sb, &audio).expect("append");
    let before = player.buffered(sb);
    assert!(!before.is_empty());
    let after = player.remove(sb, 0.0, 1.0);
    assert!(after.len() <= before.len());
    // An unsupported codec is rejected; WebM Vorbis, Opus (when its decoder
    // exists) and AAC are accepted.
    assert!(!player.change_type(sb, "audio/webm; codecs=\"flac\""));
    assert!(player.change_type(sb, "audio/webm; codecs=\"vorbis\""));
    if lumen_media::decode::opus_available() {
        assert!(player.change_type(sb, "audio/webm; codecs=\"opus\""));
    }
    assert!(player.change_type(sb, "audio/mp4; codecs=\"mp4a.40.2\""));
}

#[test]
fn mse_webm_init_and_media_segments_play_to_end() {
    use lumen_media::webm;
    if !lumen_media::decode::vp9_available() {
        return;
    }
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let data = fixture("tiny-vp9-opus.webm");
    let scan = webm::scan(&data).expect("scan");
    let split = scan.first_cluster.expect("cluster") as usize;
    let (init, media) = data.split_at(split);

    let mut player = Player::open_media_source(true, None);
    let video_sb = player
        .add_source_buffer("video/webm; codecs=\"vp9\"")
        .expect("video SourceBuffer");
    let audio_sb = lumen_media::decode::opus_available().then(|| {
        player
            .add_source_buffer("audio/webm; codecs=\"opus\"")
            .expect("audio SourceBuffer")
    });

    // Initialization segment split at every 7-byte boundary, then the media
    // segments the same way.
    assert_eq!(append_in_slices(&mut player, video_sb, init, 7), 1);
    if let Some(audio_sb) = audio_sb {
        assert_eq!(append_in_slices(&mut player, audio_sb, init, 7), 1);
    }
    append_in_slices(&mut player, video_sb, media, 7);
    if let Some(audio_sb) = audio_sb {
        append_in_slices(&mut player, audio_sb, media, 7);
    }

    let ranges = player.buffered(video_sb);
    assert!(!ranges.is_empty());
    assert!(ranges[0].1 > 0.8, "{ranges:?}");
    if let Some(audio_sb) = audio_sb {
        let audio_ranges = player.buffered(audio_sb);
        assert!(!audio_ranges.is_empty(), "no audio buffered");
        assert!(audio_ranges[0].1 > 0.8, "{audio_ranges:?}");
    }

    player.set_duration(1.0);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();

    let mut progress = Progress::new();
    let mut events: Vec<PlayerEvent> = Vec::new();
    loop {
        progress.check(&player);
        events.extend(player.take_events());
        let _ = player.surface().current_frame();
        if events
            .iter()
            .any(|event| matches!(event, PlayerEvent::Ended))
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let state: PlayerState = player.state();
    assert!(state.frames_presented > 0, "{state:?}");
    assert_eq!(state.video_size, Some((320, 180)));
    assert!((state.current_time - 1.0).abs() < 0.1, "{state:?}");
}

/// Another quality appended behind the first: every frame of both comes out
/// of its decoder, also those the first one still held.
#[test]
fn a_quality_switch_loses_no_frame() {
    let _ = lumen_media::MediaEngine::new().media_foundation_available();
    let mut player = Player::open_media_source(true, None);
    let sb = player
        .add_source_buffer("video/mp4; codecs=\"avc1.42E01E\"")
        .expect("video SourceBuffer");
    let frames = |bytes: &[u8]| {
        let mut parser = lumen_media::mp4::SegmentParser::new();
        parser.append(bytes).expect("fixture").samples.len() as u32
    };
    let (low, high) = (fixture("tiny-frag-v.mp4"), fixture("tiny-frag-v2.mp4"));
    player.append(sb, &low).expect("append");
    let end = player.buffered(sb)[0].1;
    player.set_timestamp_offset(sb, end);
    player.append(sb, &high).expect("append");
    let end = player.buffered(sb).last().expect("both").1;
    player.set_duration(end);
    player.end_of_stream();
    player.set_volume(0.0, true);
    player.play();
    let mut progress = Progress::new();
    while !player.take_events().contains(&PlayerEvent::Ended) {
        progress.check(&player);
        let _ = player.surface().current_frame();
        std::thread::sleep(Duration::from_millis(5));
    }
    let state = player.state();
    assert_eq!(
        state.frames_decoded,
        frames(&low) + frames(&high),
        "{state:?}"
    );
    assert_eq!(state.video_size, Some((320, 180)));
}
