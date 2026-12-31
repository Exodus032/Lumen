//! A computer where no helper process starts: everything decodes in the
//! browser process, and the page's console says so.
#![cfg(windows)]

mod support;

use lumen_common::msg::EngineEvent;
use lumen_common::trouble;
use lumen_media::webaudio::decode::decode;

#[test]
fn decoding_goes_on_here_and_the_console_says_so() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let decoders = lumen_shell::isolate::start("no such folder/lumen.exe".into());
    let page = support::Page::open("<p>text");
    let picture = include_bytes!("../../paint/tests/fixtures/red_8x8.jpg");
    for _ in 0..2 {
        let image = decoders.images.decode(picture, None).unwrap();
        assert_eq!((image.width, image.height), (8, 8));
    }
    let sound = include_bytes!("../../media/tests/fixtures/steps.m4a");
    assert!(!decode(sound, 44_100.0).unwrap().channels[0].is_empty());
    assert!(lumen_media::decode::opus_available());
    assert!(decoders.pictures.given_up() && decoders.media.given_up());

    // Once each.
    let mut seen = 0;
    let said = trouble::news(&mut seen);
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].starts_with("Pictures and compressed fonts are decoded without protection"));
    assert!(said[1].starts_with("Sound and video are decoded without protection"));

    // The page that was open hears of it with the next thing it does.
    let of_sound = |e: &EngineEvent| matches!(e, EngineEvent::Console(m) if m.text == said[1]);
    page.send(lumen_common::msg::EngineCommand::Eval {
        source: "setTimeout(() => {}, 50)".into(),
    });
    page.until(of_sound);
    page.close();
}
