//! The decoders in helper processes of the real program: they do what the
//! ones in this process do, and what plays outlives them.
#![cfg(windows)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_common::media::{MediaPlayer, PdfDocument, PdfRender, PdfSource, PlayerEvent};
use lumen_common::media::{MediaService, PlayerSource};
use lumen_common::net::{Destination, Request, Response, Tainting};
use lumen_common::style::{FontDisplay, FontFace, FontStyle};
use lumen_common::text::{FontScope, TextSystem};
use lumen_common::{Error, Url};
use lumen_media::MediaEngine;
use lumen_sandbox::broker::Broker;
use lumen_shell::isolate::{self, Decoders};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

fn decoders() -> &'static Decoders {
    isolate::start(env!("CARGO_BIN_EXE_lumen").into())
}

/// As a fault in a decoder would.
fn end(broker: &Broker) {
    let id = broker.process_id().expect("a helper runs");
    // SAFETY: a process this test started.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, id);
        assert!(!process.is_null() && TerminateProcess(process, 1) != 0);
        CloseHandle(process);
    }
}

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/../{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn png() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 700, 500);
    encoder.set_color(png::ColorType::Rgba);
    let pixels: Vec<u8> = (0..700 * 500 * 4u32)
        .map(|i| (i ^ (i >> 9)) as u8)
        .collect();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

/// `jpeg` with the Exif orientation `to`.
fn turned(jpeg: &[u8], to: u8) -> Vec<u8> {
    let mut out = jpeg[..2].to_vec();
    out.extend(b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    out.extend([to, 0, 0, 0, 0, 0, 0, 0]);
    out.extend(&jpeg[2..]);
    out
}

#[test]
fn pictures_are_the_same() {
    let here = lumen_paint::ImageCodec::new();
    let there = &decoders().images;
    let files = [
        png(),
        fixture("paint/tests/fixtures/red_8x8.jpg"),
        turned(&fixture("paint/tests/fixtures/red_8x8.jpg"), 6),
        fixture("paint/tests/fixtures/alpha_4x2_lossless.webp"),
        fixture("paint/tests/fixtures/green_8x8_lossy.webp"),
        fixture("paint/tests/fixtures/gradient-444-10.avif"),
        fixture("paint/tests/fixtures/moving.avif"),
    ];
    let frames = |image: &DecodedImage| {
        let animation = image.animation.as_ref()?;
        let pixels = animation
            .wake()
            .iter()
            .map(|f| f.pixels.clone())
            .collect::<Vec<_>>();
        Some((animation.plays(), pixels))
    };
    for (index, file) in files.iter().enumerate() {
        let (a, b) = (here.decode(file, None), there.decode(file, None));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!((a.width, a.height), (b.width, b.height), "file {index}");
        assert!(a.pixels == b.pixels, "file {index}");
        assert_eq!(a.turned.is_some(), index == 2, "file {index}");
        assert_eq!(a.turned.is_some(), b.turned.is_some(), "file {index}");
        assert!(frames(&a) == frames(&b), "file {index}");
        // Damaged ones: the same answer, and the helper goes on.
        for cut in [file.len() / 3, file.len() - 2] {
            let (a, b) = (
                here.decode(&file[..cut], None),
                there.decode(&file[..cut], None),
            );
            match (a, b) {
                (Ok(a), Ok(b)) => {
                    assert!(a.pixels == b.pixels, "file {index} to {cut}");
                    assert_eq!(a.partial, b.partial, "file {index} to {cut}");
                }
                (a, b) => assert_eq!(a.err(), b.err(), "file {index} to {cut}"),
            }
        }
    }
    // SVG stays here.
    let svg = b"<svg xmlns='http://www.w3.org/2000/svg' width='3' height='2'/>";
    assert!(there.decode(svg, None).unwrap().vector.is_some());
    // Its helper ends: the next picture gets a new one.
    end(&decoders().pictures);
    assert!(there.decode(&files[0], None).is_ok());
}

#[test]
fn compressed_fonts_are_unpacked() {
    decoders();
    let text = lumen_text::LumenTextSystem::new();
    let face = FontFace {
        family: "Alfa Test".into(),
        sources: Arc::from([]),
        weight: None,
        style: FontStyle::Normal,
        unicode_range: Arc::from([]),
        display: FontDisplay::Auto,
        overrides: Default::default(),
        settings: None,
        order: 0,
    };
    let font = fixture("text/tests/fixtures/AlfaSlabOne.woff2");
    let scope = FontScope::new_unique();
    text.register_web_font(scope, &face, font.clone()).unwrap();
    let broken = font[..font.len() / 2].to_vec();
    assert!(text.register_web_font(scope, &face, broken).is_err());
    text.drop_font_scope(scope);
}

#[test]
fn sound_files_decode() {
    decoders();
    for name in [
        "sine-mono-48000.opus",
        "sine-mono-48000.webm",
        "steps.m4a",
        "steps.aac",
        "steps-opus.mp4",
        "steps-cbr.mp3",
        "steps-16000.flac",
        "steps-22050.ogg",
        "surround.opus",
    ] {
        let sound = lumen_media::webaudio::decode::decode(
            &fixture(&format!("media/tests/fixtures/{name}")),
            44_100.0,
        );
        let sound = sound.unwrap_or_else(|e| panic!("{name}: {e}"));
        let loudest = sound.channels[0].iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(loudest > 0.05 && loudest < 1.5, "{name}: {loudest}");
        assert_eq!(sound.sample_rate, 44_100.0);
    }
    assert!(lumen_media::webaudio::decode::decode(b"no sound at all", 44_100.0).is_err());
}

struct File(Vec<u8>);

impl lumen_common::net::Fetcher for File {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        Ok(Response {
            url: request.url.clone(),
            status: 200,
            headers: Vec::new(),
            body: self.0.clone(),
            tainting: Tainting::Basic,
        })
    }
}

/// A film that plays silently, until `event` says it is enough.
struct Film(Box<dyn MediaPlayer>);

impl Film {
    fn play(name: &str) -> Film {
        let url = Url::parse(&format!("https://v.test/{name}")).unwrap();
        let source = PlayerSource::Url {
            request: Request::from_browser(url, Destination::Other),
            fetcher: Arc::new(File(fixture(&format!("media/tests/data/{name}")))),
        };
        let mut player = MediaEngine::new().create_player(source, true).unwrap();
        player.set_volume(0.0, true);
        player.play();
        Film(player)
    }

    fn shows(&self) -> bool {
        self.0.surface().current_frame().is_some()
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Film, &[PlayerEvent]) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let events = self.0.take_events();
            let failed = events.iter().find(|e| matches!(e, PlayerEvent::Error(..)));
            assert!(failed.is_none(), "{what}: {failed:?}");
            // (Looking at the pictures keeps them coming.)
            self.shows();
            if done(self, &events) {
                return;
            }
            assert!(Instant::now() < end, "never {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn films_of_every_codec_play_to_the_end() {
    decoders();
    for name in [
        "tiny.mp4",
        "tiny-high.mp4",
        "tiny-vp9-opus.webm",
        "tiny-vp8-vorbis.webm",
        "vp9-10.mp4",
        "hevc-8.mp4",
        "av1-8.mp4",
        "av1-10.webm",
    ] {
        let decodes = |mime| MediaEngine::new().is_type_supported(mime);
        let there = match name.split(['-', '.']).next() {
            Some("vp9") => decodes("video/webm; codecs=\"vp9\""),
            Some("hevc") => decodes("video/mp4; codecs=\"hvc1.1.6.L93.B0\""),
            _ if name.contains("vp") => decodes("video/webm; codecs=\"vp9\""),
            _ => true,
        };
        if !there {
            eprintln!("skipping {name}: Windows has no decoder for it");
            continue;
        }
        let mut film = Film::play(name);
        let mut shown = false;
        film.until(&format!("the end of {name}"), |film, events| {
            shown |= film.shows();
            events.iter().any(|e| matches!(e, PlayerEvent::Ended))
        });
        assert!(shown, "{name}");
    }
}

/// The helper ends in the middle, twice: the film goes on. Another player's
/// does, too.
#[test]
fn films_outlive_their_helper() {
    let media = &decoders().media;
    let mut films = [Film::play("tiny.mp4"), Film::play("tiny-high.mp4")];
    for film in &mut films {
        film.until("a picture", |film, _| film.shows());
    }
    let starts = media.starts();
    end(media);
    films[0].until("a new helper", |_, _| media.starts() > starts);
    for film in &mut films {
        film.until("the end", |_, events| {
            events.iter().any(|e| matches!(e, PlayerEvent::Ended))
        });
    }
}

/// The process that decodes on the graphics card ends in the middle: the film
/// goes on without the card, in the ordinary helper.
#[test]
fn a_film_outlives_the_helper_with_the_graphics_card() {
    lumen_media::accel::enable(true);
    lumen_media::accel::ANY_SIZE.store(true, std::sync::atomic::Ordering::Relaxed);
    let decoders = decoders();
    let mut film = Film::play("count.mp4");
    film.until("a picture", |film, _| film.shows());
    if lumen_media::accel::videos() == 0 {
        eprintln!("skipping: no graphics card decodes video in a helper here");
        return;
    }
    let starts = decoders.media.starts();
    end(&decoders.video);
    film.until("the ordinary helper", |_, _| {
        lumen_media::accel::videos() == 0 && decoders.media.process_id().is_some()
    });
    film.until("the end", |_, events| {
        events.iter().any(|e| matches!(e, PlayerEvent::Ended))
    });
    assert!(decoders.media.starts() >= starts);
}

fn pdf() -> Vec<u8> {
    let content = "0 0 0 rg 0 0 36 36 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 72 36] /Contents 4 0 R >>".to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut out = "%PDF-1.4\n".to_owned();
    let mut offsets = String::new();
    for (i, body) in objects.iter().enumerate() {
        offsets += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let xref = out.len();
    out += &format!("xref\n0 5\n0000000000 65535 f \n{offsets}");
    out += &format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n");
    out.into_bytes()
}

#[test]
fn documents_outlive_their_helper() {
    let decoders = decoders();
    let open = |bytes| {
        let source = PdfSource {
            bytes: Arc::new(bytes),
            ..PdfSource::default()
        };
        MediaEngine::new().open_pdf(&source).expect("on Windows")
    };
    let document: Arc<dyn PdfDocument> = open(pdf()).unwrap();
    assert_eq!(document.page_count(), 1);
    let render = || {
        let (tx, rx) = std::sync::mpsc::channel();
        let request = PdfRender {
            page: 0,
            width: 40,
            height: 20,
            part: None,
        };
        document.render(request, Box::new(move |pixels| tx.send(pixels).unwrap()));
        rx.recv().unwrap().expect("a page")
    };
    let before = render();
    assert_eq!(before[..4], [0, 0, 0, 255]);
    assert_eq!(before[39 * 4..40 * 4], [255; 4]);
    end(&decoders.pdf);
    assert!(render() == before);
    assert!(matches!(
        open(b"%PDF-1.4 nothing".to_vec()),
        Err(Error::Decode(_))
    ));
}
