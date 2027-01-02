//! Containers and sound decoders over damaged files. Windows' own decoders
//! (H.264, HEVC, AAC, stereo Opus, VP8, VP9) are not run here.

use lumen_av1::{Decoder, Settings};
use lumen_common::media::ContentKeys;
use lumen_damage::{Check, Meter, shape};
use lumen_media::audio::{self, mpeg};
use lumen_media::crypt::Decryptor;
use lumen_media::decode::AudioDecoder;
use lumen_media::hls::{self, Playlist};
use lumen_media::mp4::Codec;
use lumen_media::mp4::moov::Movie;
use lumen_media::segment::{Container, SegmentParser};
use lumen_media::webm;

#[path = "common/encrypt.rs"]
#[allow(dead_code)]
mod encrypt;

#[global_allocator]
static METER: Meter = Meter;

fn files(names: &[&str]) -> Vec<Vec<u8>> {
    let read = |name: &&str| {
        let path = format!("{}/tests/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    };
    names.iter().map(read).collect()
}

/// Appends the bytes at once, then in pieces after an abort.
fn append(container: Container, bytes: &[u8]) {
    let mut parser = SegmentParser::new(container);
    if let Ok(out) = parser.append(bytes) {
        assert!(out.samples.iter().map(|s| s.data.len()).sum::<usize>() <= 2 * bytes.len());
    }
    parser.reset();
    parser.set_window(0.1, 5.0);
    for piece in bytes.chunks(bytes.len() / 7 + 1) {
        if parser.append(piece).is_err() {
            break;
        }
    }
}

/// Encrypted files: how the frames say they are encrypted, and decrypting
/// them.
fn decrypt(bytes: &[u8]) {
    let container = if bytes.starts_with(b"\x1A\x45\xDF\xA3") {
        Container::Webm
    } else {
        Container::Mp4
    };
    append(container, bytes);
    let keys = ContentKeys::default();
    for n in 0..4 {
        let (id, key) = encrypt::key(n);
        keys.insert(1, &id, key);
    }
    let mut decryptor = Decryptor::default();
    if let Ok(out) = SegmentParser::new(container).append(bytes) {
        for mut sample in out.samples {
            if let Some(crypt) = &sample.crypt {
                let _ = decryptor.decrypt(&keys, crypt, &mut sample.data);
            }
        }
    }
    if container == Container::Mp4
        && let Ok(movie) = Movie::parse(bytes)
    {
        for table in movie.tracks.iter().filter_map(|t| t.crypts.as_ref()) {
            let _ = table.outside();
            for i in 0..2000 {
                let _ = table.look(i);
            }
        }
    }
}

fn encrypted_files() -> Vec<Vec<u8>> {
    use encrypt::{Aux, CBCS, CENC, How};
    let clips = files(&[
        "data/tiny-frag-a.mp4",
        "data/tiny.mp4",
        "data/tiny-vp9-opus.webm",
    ]);
    vec![
        encrypt::mp4(
            &clips[0],
            &How {
                rotate: true,
                ..CENC
            },
        ),
        encrypt::mp4(
            &clips[0],
            &How {
                clear_lead: true,
                ..CBCS
            },
        ),
        encrypt::mp4(
            &clips[0],
            &How {
                aux: Aux::Media,
                ..CENC
            },
        ),
        encrypt::mp4(&clips[1], &CENC),
        encrypt::webm(&clips[2], true),
    ]
}

/// Reads a sound file from the start, and from two places after seeks.
fn demux(mut bytes: &[u8]) {
    let Ok(Some(mut file)) = audio::open(&mut bytes) else {
        return;
    };
    let _ = (file.duration(), file.start(), file.codec());
    let mut decoder: Option<(std::sync::Arc<Codec>, Option<AudioDecoder>)> = None;
    for target in [None, Some(0.3), Some(1e18)] {
        if target.is_some_and(|target| file.seek(&mut bytes, target).is_err()) {
            return;
        }
        let mut packets = 0;
        while let Ok(Some(samples)) = file.next(&mut bytes) {
            for sample in samples {
                packets += 1;
                let codec = sample.codec.unwrap_or_else(|| file.codec());
                if decoder.as_ref().is_none_or(|(known, _)| *known != codec) {
                    let own = matches!(
                        *codec,
                        Codec::Vorbis { .. }
                            | Codec::Flac { .. }
                            | Codec::Mp3 { .. }
                            | Codec::Pcm { .. }
                    );
                    let new = own.then(|| AudioDecoder::new(&codec).ok()).flatten();
                    decoder = Some((codec, new));
                }
                // The first packets tell; the rest of a file is alike.
                if let Some((_, Some(decoder))) = &mut decoder
                    && packets < 40
                    && decoder.push(&sample.data, 0.0).is_ok()
                {
                    while let Ok(Some(pcm)) = decoder.pull() {
                        let channels = usize::from(decoder.channels());
                        if let Some(span) = sample.span {
                            let (kept, _) = span.cut(pcm.len() / channels);
                            assert!(kept.end * channels <= pcm.len());
                        }
                    }
                }
            }
            let _ = (file.offset(), file.end_time());
        }
    }
}

/// The coded frames of the first video track of a file, and all of them in
/// one piece.
fn av1_units() -> Vec<Vec<u8>> {
    let mut units = Vec::new();
    for file in files(&["data/av1-8.mp4"]) {
        let movie = Movie::parse(&file).expect("the sample is good");
        let track = movie.video_track().expect("a video track");
        for sample in &track.samples {
            let from = sample.offset as usize;
            units.push(file[from..from + sample.size as usize].to_vec());
        }
    }
    for file in files(&["data/av1-10.webm"]) {
        let mut parser = SegmentParser::new(Container::Webm);
        let out = parser.append(&file).expect("the sample is good");
        units.extend(out.samples.into_iter().map(|sample| sample.data));
    }
    units.push(units.concat());
    units
}

/// A list of qualities, and one of parts with everything a part can have.
fn playlists() -> Vec<Vec<u8>> {
    let qualities = "#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"a/s.m3u8\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS=\"avc1.4d401f\",RESOLUTION=640x360,AUDIO=\"a\"\n\
        low.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=90\n/high.m3u8\n";
    let parts = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n\
        #EXT-X-DISCONTINUITY-SEQUENCE:3\n#EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"100@5\"\n\
        #EXTINF:5.5,title\n#EXT-X-BYTERANGE:10@20\nf.mp4\n\
        #EXTINF:6,\n#EXT-X-BYTERANGE:30\nf.mp4\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXT-X-DISCONTINUITY\n#EXTINF:4,\ng.ts\n\
        #EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x0102\n#EXTINF:1,\nh.ts\n#EXT-X-ENDLIST\n";
    vec![qualities.into(), parts.into()]
}

fn read_playlist(bytes: &[u8]) {
    let base = lumen_common::Url::parse("https://a.test/x/list.m3u8?q").expect("an address");
    let text = String::from_utf8_lossy(bytes);
    let Ok(Playlist::Media(mut list)) = hls::parse(&text, &base) else {
        return;
    };
    for known in [&text[..], &String::from_utf8_lossy(&playlists()[1])] {
        if let Ok(Playlist::Media(known)) = hls::parse(known, &base) {
            list.align(&known);
        }
    }
    let _ = (list.end(), list.live_start(), list.part_at(7.0));
}

#[test]
fn the_samples_are_read() {
    assert!(av1_units().len() > 2);
    let base = lumen_common::Url::parse("https://a.test/").expect("an address");
    for list in playlists() {
        let text = String::from_utf8(list).expect("text");
        assert!(hls::parse(&text, &base).is_ok());
    }
    for name in [
        "steps-16000.flac",
        "steps-22050.ogg",
        "steps-cbr.mp3",
        "steps.aac",
    ] {
        let file = files(&[&format!("fixtures/{name}")]).remove(0);
        let mut bytes = &file[..];
        let mut open = audio::open(&mut bytes).expect("no error").expect("known");
        assert!(open.next(&mut bytes).expect("no error").is_some(), "{name}");
    }
}

/// Frame headers without a frame end behind them: each one used to be
/// searched for to the end of the buffer.
#[test]
fn flac_headers_without_frames_end_soon() {
    let mut file = files(&["fixtures/steps-16000.flac"]).remove(0);
    let first = (0..file.len())
        .find(|&i| file[i] == 0xFF && file[i + 1] & 0xFE == 0xF8)
        .expect("a frame");
    let header = file[first..first + 6].to_vec();
    file.truncate(first);
    while file.len() < 6 << 20 {
        file.extend_from_slice(&header);
    }
    let began = std::time::Instant::now();
    demux(&file);
    assert!(began.elapsed().as_secs() < 120, "{:?}", began.elapsed());
}

fn wave_file() -> Vec<u8> {
    let mut wav = b"RIFF\x44\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x40\x1F\0\0\0\x7D\0\0\x04\0\x10\0data\x20\0\0\0".to_vec();
    wav.extend((0..32).map(|i| i * 7));
    wav
}

lumen_damage::checks! {
    mp4 => Check::new(files(&[
            "data/av1-8.mp4", "data/color-64.mp4", "data/hevc-10.mp4", "data/hevc-422-aac.mp4",
            "data/mpeg4-aac.mp4", "data/vp9-10.mp4", "fixtures/steps-opus.mp4",
        ]))
        .shape(shape::BOXES)
        .words(&["moov", "trak", "stbl", "stsz", "mdat", "elst", "esds", "colr", "pasp"])
        .memory(160)
        .run(|bytes| {
            if let Ok(movie) = Movie::parse(bytes) {
                for track in &movie.tracks {
                    let _ = (track.display_size(), track.duration_seconds());
                    for (i, sample) in track.samples.iter().enumerate().take(2000) {
                        let _ = (track.sample_time(sample), track.sample_duration_seconds(i));
                    }
                }
            }
        });
    mp4_segments => Check::new(files(&["data/tiny-frag-v2.mp4", "data/vp9-frag.mp4", "data/tiny-frag-a.mp4"]))
        .shape(shape::BOXES)
        .words(&["moof", "traf", "trun", "tfhd", "tfdt", "mdat", "moov"])
        .memory(160)
        .quick(1000)
        .run(|bytes| append(Container::Mp4, bytes));
    encrypted => Check::new(encrypted_files())
        .shape(shape::BOXES)
        .words(&["encv", "enca", "sinf", "tenc", "senc", "saiz", "saio", "sbgp", "sgpd", "pssh", "seig", "cbcs"])
        .memory(160)
        .quick(400)
        .run(decrypt);
    webm => Check::new(files(&["data/av1-10.webm", "data/vp9-10.webm", "fixtures/sine-mono-48000.webm"]))
        .shape(shape::EBML)
        .quick(1000)
        .run(|bytes| {
            append(Container::Webm, bytes);
            webm::doc_type(bytes);
            let Ok(scan) = webm::scan(bytes) else { return };
            for seek in &scan.seeks {
                let at = scan.segment_start.saturating_add(seek.position) as usize;
                if let Some(rest) = bytes.get(at..) {
                    webm::parse_cues(rest, &scan.header, scan.segment_start, &mut Vec::new());
                }
            }
            if let Some(cluster) = scan.first_cluster {
                let rest = &bytes[cluster as usize..];
                for skip in 5..13.min(rest.len()) {
                    webm::parse_cluster(&rest[skip..], &scan.header, &mut Vec::new());
                }
            }
        });
    ts => Check::new(files(&["data/tiny.ts", "data/tiny-video.ts"]).into_iter().map(|mut file| {
            file.truncate(188 * 160);
            file
        }))
        .words(&["G", "\0\0\u{1}"])
        .quick(400)
        .run(|bytes| {
            for (video, audio) in [(true, true), (true, false), (false, true)] {
                let mut parser = SegmentParser::new(Container::Ts { video, audio });
                let _ = (parser.append(bytes), parser.finish());
                append(Container::Ts { video, audio }, bytes);
            }
        });
    hls => Check::new(playlists())
        .words(&[
            "#EXTINF:1,\na\n", "#EXT-X-KEY:", "#EXT-X-MAP:", "#EXT-X-BYTERANGE:", "#EXT-X-DISCONTINUITY\n",
            "18446744073709551615", "1e308", "NaN", "@",
        ])
        .quick(4000)
        .run(read_playlist);
    mpeg_segments => Check::new(files(&["fixtures/steps-vbr.mp3", "fixtures/steps.aac"]))
        .words(&["ID3", "TAG"])
        .quick(400)
        .run(|bytes| {
            append(Container::Mpeg(mpeg::Format::Mp3), bytes);
            append(Container::Mpeg(mpeg::Format::Adts), bytes);
        });
    ogg => Check::new(files(&["fixtures/sine-stereo-22050.ogg", "fixtures/sine-mono-48000.opus", "fixtures/steps-22050.ogg"]))
        .shape(shape::OGG)
        .time(3000)
        .quick(300)
        .run(demux);
    ogg_flac => Check::new(files(&["fixtures/stereo-16000.oga"]))
        .shape(shape::OGG)
        .time(3000)
        .quick(200)
        .run(demux);
    flac => Check::new(files(&["fixtures/steps-16000.flac"]).into_iter().map(|mut file| {
            file.truncate(9000);
            file
        }))
        .words(&["fLaC"])
        .time(3000)
        .quick(200)
        .run(demux);
    mp3 => Check::new(files(&["fixtures/steps-vbr.mp3", "fixtures/steps-info.mp3"]).into_iter().map(|mut file| {
            file.truncate(6500);
            file
        }))
        .words(&["ID3", "TAG", "Xing", "Info", "LAME", "VBRI"])
        .time(3000)
        .quick(200)
        .run(demux);
    adts => Check::new(files(&["fixtures/steps.aac"])).quick(400).run(demux);
    wav => Check::new([wave_file()])
        .shape(shape::RIFF)
        .words(&["data", "fmt ", "RF64"])
        .quick(4000)
        .run(demux);
    av1 => Check::new(av1_units())
        .time(5000)
        .memory(256)
        .quick(400)
        .run(|bytes| {
            let settings = Settings {
                max_pixels: 1 << 20,
                operating_point: 0,
                all_layers: false,
            };
            let mut decoder = Decoder::new(&settings).expect("a decoder");
            for _ in 0..2 {
                if decoder.push(bytes, 0, 0).is_err() {
                    break;
                }
                while let Ok(Some(picture)) = decoder.pull() {
                    let last = picture.height - 1;
                    assert!(!picture.plane(0).expect("luma").row(last).is_empty());
                }
            }
        });
}
