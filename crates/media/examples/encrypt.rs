//! Encrypt the test clips with known keys, for `tests/media/eme.html`.
//!
//! ```text
//! cargo run -p lumen-media --example encrypt -- tests/media/out
//! ```

#[path = "../tests/common/encrypt.rs"]
#[allow(dead_code)]
mod encrypt;

use encrypt::{Aux, CBC1, CBCS, CENC, CENS, How};

fn main() {
    let out = std::env::args().nth(1).expect("the folder to write to");
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let read = |name: &str| std::fs::read(format!("{data}/{name}")).expect(name);
    let write = |name: &str, bytes: Vec<u8>| {
        std::fs::write(format!("{out}/{name}"), bytes).expect(name);
    };
    let (rotate, clear_lead) = (true, true);
    for (kind, clip) in [("v", "tiny-frag-v.mp4"), ("a", "tiny-frag-a.mp4")] {
        let clip = read(clip);
        for (name, how) in [
            ("cenc", CENC),
            ("cens", CENS),
            ("cbc1", CBC1),
            ("cbcs", CBCS),
            ("rotate", How { rotate, ..CENC }),
            ("lead", How { clear_lead, ..CBCS }),
            (
                "aux",
                How {
                    aux: Aux::Media,
                    ..CENC
                },
            ),
        ] {
            write(&format!("eme-{name}-{kind}.mp4"), encrypt::mp4(&clip, &how));
        }
        write(&format!("eme-clear-{kind}.mp4"), clip);
    }
    write("eme-vp9.mp4", encrypt::mp4(&read("vp9-frag.mp4"), &CENC));
    write("eme-whole-cenc.mp4", encrypt::mp4(&read("tiny.mp4"), &CENC));
    write("eme-whole-cbcs.mp4", encrypt::mp4(&read("tiny.mp4"), &CBCS));
    for (name, clip) in [
        ("vp9", "tiny-vp9-opus.webm"),
        ("vp8", "tiny-vp8-vorbis.webm"),
    ] {
        write(
            &format!("eme-{name}.webm"),
            encrypt::webm(&read(clip), true),
        );
    }
}
