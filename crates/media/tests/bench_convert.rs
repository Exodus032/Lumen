//! What converting a 1080p frame costs: `cargo test --release --test
//! bench_convert -- --ignored --nocapture`.

use std::time::Instant;

use lumen_media::convert::{Converter, Crop, Nv12Frame, Options, Turn};
use lumen_media::mp4::{Colour, Matrix};

/// Smooth content with some noise: neighbours differ.
fn picture(deep: bool) -> Nv12Frame {
    let (width, height) = (1920u32, 1088u32);
    let samples = (width * height * 3 / 2) as usize;
    let mut seed = 1u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 26) as usize
    };
    let mut data = Vec::new();
    for i in 0..samples {
        let value = 64 + (i % width as usize) / 16 + noise() / 8;
        if deep {
            data.push(((noise() & 3) << 6) as u8);
        }
        data.push(value as u8);
    }
    Nv12Frame {
        width,
        height,
        stride: width as usize * (1 + usize::from(deep)),
        crop: Crop {
            x: 0,
            y: 0,
            width,
            height: 1080,
        },
        deep,
        data: data.into(),
        ..Nv12Frame::default()
    }
}

#[test]
#[ignore = "a measurement"]
fn bench_1080p() {
    let codes = |codes: [u16; 3]| Colour::from_codes(codes, Some(false));
    let upright = Turn::default();
    let sdr = Options::new(codes([1, 1, 1]), 1080, upright);
    assert_eq!(sdr.matrix, Matrix::Bt709);
    for (name, opts, deep, shrink) in [
        ("8 bit", sdr, false, 1),
        ("8 bit, half size", sdr, false, 2),
        ("8 bit, third", sdr, false, 3),
        (
            "8 bit, turned",
            Options {
                turn: Turn::from_degrees(90.0, false),
                ..sdr
            },
            false,
            1,
        ),
        ("10 bit", sdr, true, 1),
        (
            "BT.601 primaries",
            Options::new(codes([6, 6, 6]), 1080, upright),
            false,
            1,
        ),
        (
            "PQ",
            Options::new(codes([9, 16, 9]), 1080, upright),
            true,
            1,
        ),
        (
            "PQ, half size",
            Options::new(codes([9, 16, 9]), 1080, upright),
            true,
            2,
        ),
        (
            "HLG",
            Options::new(codes([9, 18, 9]), 1080, upright),
            true,
            1,
        ),
    ] {
        let frame = picture(deep);
        let mut converter = Converter::default();
        let mut out = Vec::new();
        let mut times: Vec<f64> = (0..40)
            .map(|_| {
                let start = Instant::now();
                converter.convert(&frame, &opts, shrink, &mut out);
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        eprintln!("{name}: least {:.2} ms, median {:.2}", times[0], times[20]);
    }
}
