//! What a page must never reach: memory beyond its images and buffers, what
//! others left in the card's memory, other contexts. (On Windows' own
//! rasterizer; with `LUMEN_TEST_CARD=1` on the graphics card.)
#![cfg(windows)]

use lumen_gpu::command::*;
use lumen_gpu::{Card, Loss};
use lumen_sandbox::wire::Writer;

const ALL: [i32; 4] = [0, 0, i32::MAX, i32::MAX];

fn card() -> Card {
    let software = std::env::var_os("LUMEN_TEST_CARD").is_none();
    Card::open(software, || {}).expect("Direct3D")
}

fn run(card: &Card, commands: &[Command<'_>]) {
    let mut w = Writer::new();
    commands.iter().for_each(|c| c.write(&mut w));
    card.run(w.finish());
}

fn image(id: Id, side: u32) -> Command<'static> {
    Command::Images {
        ids: vec![id],
        picture: Picture {
            format: Format::Rgba8,
            shape: Shape::Flat,
            size: [side, side, 1],
            samples: 1,
            opaque: false,
        },
    }
}

fn layer(image: Id) -> Layer {
    Layer { image, layer: 0 }
}

fn read(card: &Card, id: Id, side: u32) -> Vec<u8> {
    let texels = card.read(layer(id), [0, 0, side, side]);
    texels.unwrap_or_else(|| panic!("{:?}", card.loss())).1
}

fn fill(id: Id, value: f32) -> Command<'static> {
    Command::ClearColor {
        to: layer(id),
        value: [value.to_bits(); 4],
        mask: 15,
        rect: ALL,
    }
}

#[test]
fn a_part_beyond_an_image_is_left_out() {
    let card = card();
    let texels = [0xFF; 64];
    let write = |at, size, data| Command::Write {
        id: 1,
        at,
        size,
        data,
    };
    run(
        &card,
        &[
            image(1, 4),
            write([2, 2, 0], [4, 4, 1], &texels),
            write([0, 0, 1], [4, 4, 1], &texels),
            write([u32::MAX, 0, 0], [4, 4, 1], &texels),
            // More texels than there are bytes, here also after an overflow.
            write([0, 0, 0], [4, 4, 1], &texels[..60]),
            write([0, 0, 0], [1 << 31, 1 << 31, 4], &[]),
            // An image nobody made, and a layer it does not have.
            Command::ClearColor {
                to: layer(7),
                value: [1; 4],
                mask: 15,
                rect: ALL,
            },
            Command::ClearColor {
                to: Layer { image: 1, layer: 9 },
                value: [1; 4],
                mask: 15,
                rect: ALL,
            },
        ],
    );
    assert_eq!(read(&card, 1, 4), [0; 64]);
    assert_eq!(card.loss(), None);
}

/// Reading beyond an image gives nothing, and the context lives.
#[test]
fn a_read_beyond_an_image_is_refused() {
    let card = card();
    run(&card, &[image(1, 4), fill(1, 1.0)]);
    assert!(card.read(layer(1), [1, 0, 4, 4]).is_none());
    assert!(card.read(layer(1), [u32::MAX, 0, 2, 1]).is_none());
    assert!(card.read(layer(2), [0, 0, 1, 1]).is_none());
    assert_eq!(card.loss(), None);
    assert_eq!(read(&card, 1, 4), [0xFF; 64]);
}

/// A copy takes no pixels from beyond its source: those stay as they were.
#[test]
fn a_copy_from_beyond_an_image_brings_nothing() {
    let card = card();
    let copy = |source, target, linear| Command::Copy {
        from: layer(1),
        to: layer(2),
        source,
        target,
        clip: ALL,
        linear,
        keep: Keep::All,
    };
    run(
        &card,
        &[
            image(1, 4),
            fill(1, 1.0),
            image(2, 4),
            copy([2, 0, 6, 4], [0, 0, 4, 4], false),
        ],
    );
    let row = [[0xFF; 8], [0; 8]].concat();
    assert_eq!(read(&card, 2, 4), row.repeat(4));
    // Stretched, which the card does in another way.
    run(
        &card,
        &[
            fill(2, 0.0),
            copy([2, 0, 10, 4], [0, 0, 4, 4], true),
            copy([i32::MIN, 0, i32::MAX, 4], [0, 0, 0, 4], true),
        ],
    );
    let row = [[0xFF; 4], [0; 4], [0; 4], [0; 4]].concat();
    assert_eq!(read(&card, 2, 4), row.repeat(4));
    assert_eq!(card.loss(), None);
}

/// The driver hands out memory again; its last user's pixels are gone.
#[test]
fn new_images_are_empty() {
    let card = card();
    for id in 1..40 {
        run(&card, &[image(id, 256)]);
        assert!(read(&card, id, 256).iter().all(|b| *b == 0), "image {id}");
        run(&card, &[fill(id, 1.0), Command::DropImage { id }]);
    }
}

/// The same for every layer of the others, which some drivers do not clear one
/// by one.
#[test]
fn every_layer_of_a_new_image_is_empty() {
    let card = card();
    let texels = [0xFF; 4 * 8];
    // (Several of a kind in a row: they get the same memory.)
    for n in 0..24 {
        let shape = [Shape::Volume, Shape::Array, Shape::Cube][n / 8];
        let layers = if shape == Shape::Cube { 6 } else { 8 };
        let first = 10 * n as u32 + 1;
        let ids: Vec<Id> = (first..first + 1 + n as u32 % 2).collect();
        let at = |layer| Layer {
            image: first,
            layer,
        };
        run(
            &card,
            &[Command::Images {
                ids: ids.clone(),
                picture: Picture {
                    format: Format::Rgba8,
                    shape,
                    size: [256, 256, layers],
                    samples: 1,
                    opaque: false,
                },
            }],
        );
        for (level, id) in ids.iter().enumerate() {
            let volume = shape == Shape::Volume;
            let layers = if volume { layers >> level } else { layers };
            for layer in 0..layers {
                let side = 256 >> level;
                let from = Layer { image: *id, layer };
                let (_, got) = card.read(from, [0, 0, side, side]).unwrap();
                let wrong = got.iter().position(|b| *b != 0);
                assert_eq!(wrong, None, "{shape:?} {n}, level {level}, layer {layer}");
            }
        }
        // What the next one must not show: texels that were written, and a
        // layer that was filled.
        let column = Command::Write {
            id: first,
            at: [n as u32, 5, 0],
            size: [1, 1, layers],
            data: &texels[..4 * layers as usize],
        };
        let fill = Command::ClearColor {
            to: at(3),
            value: [1.0f32.to_bits(); 4],
            mask: 15,
            rect: ALL,
        };
        run(&card, &[column, fill]);
        let (_, got) = card.read(at(2), [n as u32, 5, 1, 1]).unwrap();
        assert_eq!(got, [0xFF; 4], "{shape:?} {n} was written");
        let (_, got) = card.read(at(3), [0, 0, 256, 256]).unwrap();
        assert!(got.iter().all(|b| *b == 0xFF), "{shape:?} {n} was filled");
        let (_, got) = card.read(at(4), [0, 0, 1, 1]).unwrap();
        assert_eq!(got, [0; 4], "{shape:?} {n}: only one layer was filled");
        for id in ids {
            run(&card, &[Command::DropImage { id }]);
        }
    }
}

/// A square over the whole target; its colour is an attribute of the vertices
/// plus a constant far behind the end of the buffer with the constants.
const VERTEX: &str = "\
cbuffer C : register(b0) { float4 c[4096]; };
struct V { float4 p : SV_Position; float4 k : K; };
V main(float4 a : A0, uint i : SV_VertexID) {
V v; uint n = i % 4u;
v.p = float4(n & 1u ? 1 : -1, n & 2u ? 1 : -1, 0, 1); v.k = a + c[4000]; return v; }";
const PIXEL: &str = "float4 main(float4 p : SV_Position, float4 k : K) : SV_Target { return k; }";

/// Draws `indices` (`count` of them) with a buffer of four white vertices.
fn draw(card: &Card, indices: &[u32], offset: u32, count: u32) -> Vec<u8> {
    let shader = |id, stage, code| Command::Shader {
        id,
        stage,
        code,
        again: "",
    };
    let white: Vec<u8> = [1.0f32; 16].iter().flat_map(|v| v.to_le_bytes()).collect();
    let list: Vec<u8> = indices.iter().flat_map(|v| v.to_le_bytes()).collect();
    run(
        card,
        &[
            image(1, 4),
            fill(1, 0.2),
            shader(2, Stage::Vertex, VERTEX),
            shader(3, Stage::Pixel, PIXEL),
            Command::Buffer {
                id: 4,
                size: white.len() as u32,
                data: &white,
            },
            Command::Buffer {
                id: 5,
                size: list.len() as u32,
                data: &list,
            },
            // (Beyond the buffer: it changes nothing.)
            Command::Patch {
                id: 4,
                at: 60,
                data: &[0; 8],
            },
            Command::Targets {
                colors: vec![Some(layer(1))],
                depth: None,
            },
            Command::Blend {
                targets: vec![Blend {
                    ways: None,
                    mask: 15,
                }],
                constant: [0.0; 4],
                alpha_to_coverage: false,
                samples: u32::MAX,
            },
            Command::Viewport {
                rect: [0, 0, 4, 4],
                depth: [0.0, 1.0],
            },
            Command::Shaders {
                vertex: 2,
                geometry: None,
                pixel: 3,
            },
            Command::Inputs(vec![Input {
                location: 0,
                buffer: 4,
                offset: 0,
                stride: 16,
                format: Attribute::F32x4,
                divisor: 0,
            }]),
            Command::Constants {
                stages: 1,
                slot: 0,
                data: &[0xFF; 16],
            },
            Command::Draw {
                topology: Topology::TriangleStrip,
                indices: Some(Indices {
                    buffer: 5,
                    offset,
                    wide: true,
                }),
                first: 0,
                count,
                instances: 1,
            },
        ],
    );
    read(card, 1, 4)
}

#[test]
fn vertices_and_constants_beyond_their_buffer_are_zero() {
    let card = card();
    assert_eq!(draw(&card, &[0, 1, 2, 3], 0, 4), [0xFF; 64]);
    let far = [1 << 20, (1 << 20) + 1, (1 << 20) + 2, (1 << 20) + 3];
    assert_eq!(draw(&card, &far, 0, 4), [0; 64]);
    let last = u32::MAX - 7;
    assert_eq!(
        draw(&card, &[last, last + 1, last + 2, last + 3], 0, 4),
        [0; 64]
    );
    assert_eq!(card.loss(), None);
}

#[test]
fn a_draw_with_indices_beyond_their_buffer_draws_nothing() {
    let card = card();
    for (offset, count) in [(0, 5), (4, 4), (u32::MAX - 3, 4), (0, u32::MAX), (2, 2)] {
        let got = draw(&card, &[0, 1, 2, 3], offset, count);
        assert_eq!(got, [51; 64], "{count} indices from byte {offset} on");
    }
    assert_eq!(card.loss(), None);
}

/// A device has at most 4096 states of a kind, all contexts together. Here
/// each draw wants another one, as a page does that moves its polygon offset.
#[test]
fn states_of_past_draws_are_given_back() {
    let card = card();
    draw(&card, &[0, 1, 2, 3], 0, 4);
    for from in (0..5000u32).step_by(100) {
        let commands: Vec<Command<'_>> = (from..from + 100)
            .flat_map(|i| {
                [
                    Command::Raster(Raster {
                        cull: 0,
                        front_clockwise: false,
                        offset: Some([i as f32, 1.0]),
                        scissor: false,
                    }),
                    Command::Draw {
                        topology: Topology::TriangleStrip,
                        indices: None,
                        first: 0,
                        count: 4,
                        instances: 1,
                    },
                ]
            })
            .collect();
        run(&card, &commands);
    }
    assert_eq!(read(&card, 1, 4), [0xFF; 64]);
    assert_eq!(card.loss(), None);
}

/// Commands that make no sense end the context that sent them.
#[test]
fn nonsense_ends_its_context_only() {
    let (bad, good) = (card(), card());
    run(&good, &[image(1, 4), fill(1, 1.0)]);
    bad.run((0..=255).rev().collect());
    assert!(bad.read(layer(1), [0, 0, 1, 1]).is_none());
    assert_eq!(bad.loss().map(|l| l.0), Some(Loss::Refused));
    assert_eq!(read(&good, 1, 4), [0xFF; 64]);
    // An image larger than any card has.
    let bad = card();
    run(&bad, &[image(1, 1 << 20)]);
    assert!(bad.read(layer(1), [0, 0, 1, 1]).is_none());
    assert_eq!(bad.loss().map(|l| l.0), Some(Loss::Refused));
}

/// A canvas that rests has no memory for its drawing buffer, which nobody
/// needs any more, and all else of it stays as it was.
#[test]
fn a_canvas_at_rest_keeps_what_is_needed() {
    let card = card();
    let paint = |id, value| Command::ClearColor {
        to: Layer {
            image: id,
            layer: 0,
        },
        value,
        mask: 15,
        rect: ALL,
    };
    let red = |id| {
        let at = Layer {
            image: id,
            layer: 0,
        };
        card.read(at, [1, 1, 1, 1]).map(|(_, texel)| texel[0])
    };
    let show = |spent: &'static [Id]| {
        let (tell, told) = std::sync::mpsc::channel();
        card.show(
            1,
            1,
            move |size, fill| {
                let mut out = vec![0; (size.0 * size.1 * 4) as usize];
                assert!(fill(&mut out));
                tell.send(out[0]).unwrap();
            },
            Box::new(|| spent.to_vec()),
        );
        told.recv().unwrap()
    };
    run(
        &card,
        &[
            image(1, 4),
            image(2, 4),
            paint(1, [1f32.to_bits(); 4]),
            paint(2, [1f32.to_bits(); 4]),
        ],
    );
    let rest = std::time::Duration::from_millis(3500);
    // Not shown so far, as its page says.
    assert_eq!(show(&[]), 255);
    std::thread::sleep(rest);
    assert_eq!((red(1), red(2)), (Some(255), Some(255)));
    assert_eq!(show(&[1]), 255);
    std::thread::sleep(rest);
    assert_eq!((red(1), red(2)), (Some(0), Some(255)));
    // It goes on, and may lose an image that rests.
    run(&card, &[paint(1, [1f32.to_bits(); 4])]);
    assert_eq!(show(&[1, 7]), 255);
    std::thread::sleep(rest);
    run(&card, &[Command::DropImage { id: 1 }, image(3, 4)]);
    assert_eq!((red(1), red(3)), (None, Some(0)));
    assert!(card.loss().is_none());
}
