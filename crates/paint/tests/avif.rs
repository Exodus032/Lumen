//! AVIF: containers built around tiny AV1 pictures of one colour, two files
//! of ffmpeg, and damaged ones.

use std::time::{Duration, Instant};

use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_paint::ImageCodec;

/// 64x64, 8 bits, 4:2:0, BT.601, limited range.
const RED: &[u8] = include_bytes!("fixtures/red.obu");
const BLUE: &[u8] = include_bytes!("fixtures/blue.obu");
/// 64x64, luma only: 128 in full range.
const HALF: &[u8] = include_bytes!("fixtures/half.obu");
/// 33x17, 10 bits, 4:4:4, BT.709 in full range: red to green.
const GRADIENT: &[u8] = include_bytes!("fixtures/gradient-444-10.avif");
/// 16x16, three frames of 100 ms: red, blue, blue.
const MOVING: &[u8] = include_bytes!("fixtures/moving.avif");

const ALPHA: &[u8] = b"\0\0\0\0urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0";

/// Also checks that the header, if it is enough, says the same size.
fn decode(bytes: &[u8]) -> lumen_common::Result<DecodedImage> {
    let image = ImageCodec::new().decode(bytes, None);
    if let (Ok(image), Some(size)) = (&image, ImageCodec::new().still_size(bytes)) {
        assert_eq!((image.width, image.height), size);
        assert!(image.animation.is_none() && image.vector.is_none());
    }
    image
}

fn px(image: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * image.width + x) * 4) as usize;
    image.pixels[at..at + 4].try_into().unwrap()
}

fn near(got: [u8; 4], expected: [u8; 4]) -> bool {
    got.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3)
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = (body.len() as u32 + 8).to_be_bytes();
    [&size[..], kind, body].concat()
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_be_bytes()).collect()
}

struct Item {
    kind: [u8; 4],
    data: Vec<u8>,
    /// Property boxes, and whether they are essential.
    properties: Vec<(Vec<u8>, bool)>,
}

impl Item {
    fn new(kind: &[u8; 4], data: &[u8], (width, height): (u32, u32)) -> Item {
        Item {
            kind: *kind,
            data: data.to_vec(),
            properties: vec![(bx(b"ispe", &words(&[0, width, height])), false)],
        }
    }

    fn tile(data: &[u8]) -> Item {
        Item::new(b"av01", data, (64, 64))
    }

    fn with(mut self, kind: &[u8; 4], body: &[u8], essential: bool) -> Item {
        self.properties.push((bx(kind, body), essential));
        self
    }
}

type Reference<'a> = (&'a [u8; 4], u16, &'a [u16]);

/// The first item is the image. Ids count from 1.
fn avif(items: &[Item], references: &[Reference<'_>]) -> Vec<u8> {
    let count = (items.len() as u16).to_be_bytes();
    let mut iinf = [&[0; 4], &count[..]].concat();
    let mut iloc = [&[1, 0, 0, 0, 0x44, 0][..], &count].concat();
    let (mut idat, mut ipco) = (Vec::new(), Vec::new());
    let mut ipma = words(&[0, items.len() as u32]);
    let mut property = 0;
    for (index, item) in items.iter().enumerate() {
        let id = (index as u16 + 1).to_be_bytes();
        let infe = [&[2, 0, 0, 0][..], &id, &[0, 0], &item.kind, &[0]].concat();
        iinf.extend(bx(b"infe", &infe));
        iloc.extend([&id[..], &[0, 1, 0, 0, 0, 1]].concat());
        iloc.extend(words(&[idat.len() as u32, item.data.len() as u32]));
        idat.extend(&item.data);
        ipma.extend([&id[..], &[item.properties.len() as u8]].concat());
        for (body, essential) in &item.properties {
            property += 1;
            ipco.extend(body);
            ipma.push(property | u8::from(*essential) << 7);
        }
    }
    let mut iref = vec![0; 4];
    for (kind, from, to) in references {
        let ids = [&[*from, to.len() as u16], *to].concat();
        let body: Vec<u8> = ids.iter().flat_map(|id| id.to_be_bytes()).collect();
        iref.extend(bx(kind, &body));
    }
    let meta = [
        vec![0; 4],
        bx(b"pitm", &[0, 0, 0, 0, 0, 1]),
        bx(b"iinf", &iinf),
        bx(b"iloc", &iloc),
        bx(b"iprp", &[bx(b"ipco", &ipco), bx(b"ipma", &ipma)].concat()),
        bx(b"iref", &iref),
        bx(b"idat", &idat),
    ];
    let mut file = bx(b"ftyp", b"avif\0\0\0\0avifmif1");
    file.extend(bx(b"meta", &meta.concat()));
    file
}

/// Red on the left, blue on the right, 100x50.
fn grid() -> Vec<Item> {
    vec![
        Item::new(b"grid", &[0, 0, 0, 1, 0, 100, 0, 50], (100, 50)),
        Item::tile(RED),
        Item::tile(BLUE),
    ]
}

const CELLS: Reference<'static> = (b"dimg", 1, &[2, 3]);

#[test]
fn a_picture_and_its_colours() {
    let image = decode(&avif(&[Item::tile(RED)], &[])).expect("decodes");
    assert_eq!((image.width, image.height), (64, 64));
    assert!(
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| near(*p, [255, 0, 0, 255]))
    );

    // The same samples with another matrix or transfer curve.
    let read = |primaries, transfer, matrix| {
        let nclx = [&b"nclx"[..], &[0, primaries, 0, transfer, 0, matrix, 0]].concat();
        let item = Item::tile(HALF).with(b"colr", &nclx, false);
        let gray = px(&decode(&avif(&[item], &[])).expect("decodes"), 9, 9);
        let item = Item::tile(BLUE).with(b"colr", &nclx, false);
        (
            gray,
            px(&decode(&avif(&[item], &[])).expect("decodes"), 9, 9),
        )
    };
    let (gray, blue) = read(1, 13, 6);
    assert!(near(gray, [130, 130, 130, 255]), "limited range: {gray:?}");
    assert!(near(blue, [0, 0, 255, 255]), "{blue:?}");
    assert_eq!(read(1, 1, 6).0, gray, "BT.709 is taken for sRGB");
    let (linear, _) = read(1, 8, 6);
    assert!(near(linear, [189, 189, 189, 255]), "{linear:?}");
    let (_, other) = read(1, 13, 1);
    assert!(near(other, [0, 15, 255, 255]), "{other:?}");
}

#[test]
fn deep_samples_without_subsampling() {
    let image = decode(GRADIENT).expect("decodes");
    assert_eq!((image.width, image.height), (33, 17));
    let (left, right) = (px(&image, 0, 8), px(&image, 32, 8));
    assert!(left[0] > 240 && left[1] < 40, "{left:?}");
    assert!(right[1] > 200 && right[0] < 60, "{right:?}");
    let reds: Vec<u8> = (0..33).map(|x| px(&image, x, 8)[0]).collect();
    assert!(
        reds.windows(2).filter(|w| w[0] < w[1]).count() < 4,
        "{reds:?}"
    );
}

#[test]
fn alpha_is_multiplied_in() {
    let items = [Item::tile(RED), Item::tile(HALF).with(b"auxC", ALPHA, true)];
    let auxiliary: Reference<'_> = (b"auxl", 2, &[1]);
    let image = decode(&avif(&items, &[auxiliary])).expect("decodes");
    assert!(
        near(px(&image, 5, 5), [128, 0, 0, 128]),
        "{:?}",
        px(&image, 5, 5)
    );
    // Colours that are multiplied already stay below their alpha.
    let image = decode(&avif(&items, &[auxiliary, (b"prem", 1, &[2])])).expect("decodes");
    assert!(near(px(&image, 5, 5), [128, 0, 0, 128]));
    // Something else than alpha.
    let depth = b"\0\0\0\0urn:mpeg:mpegB:cicp:systems:auxiliary:depth\0";
    let items = [Item::tile(RED), Item::tile(HALF).with(b"auxC", depth, true)];
    let image = decode(&avif(&items, &[auxiliary])).expect("decodes");
    assert!(near(px(&image, 5, 5), [255, 0, 0, 255]));
}

#[test]
fn grids_are_put_together() {
    let image = decode(&avif(&grid(), &[CELLS])).expect("decodes");
    assert_eq!((image.width, image.height), (100, 50));
    assert!(near(px(&image, 60, 49), [255, 0, 0, 255]));
    assert!(near(px(&image, 68, 0), [0, 0, 255, 255]));

    // Each cell with its own alpha.
    let mut items = grid();
    items.push(Item::tile(HALF).with(b"auxC", ALPHA, true));
    items.push(Item::tile(HALF).with(b"auxC", ALPHA, true));
    let alphas: [Reference<'_>; 3] = [CELLS, (b"auxl", 4, &[2]), (b"auxl", 5, &[3])];
    let image = decode(&avif(&items, &alphas)).expect("decodes");
    assert!(near(px(&image, 99, 49), [0, 0, 128, 128]));

    let fails = |items: &[Item], cells: &[u16]| {
        assert!(
            decode(&avif(items, &[(b"dimg", 1, cells)])).is_err(),
            "{cells:?}"
        );
    };
    fails(&grid(), &[2]);
    fails(&grid(), &[2, 2]);
    fails(&grid(), &[2, 9]);
    // Itself, and cells that leave a gap.
    fails(&grid(), &[1, 2]);
    let mut items = grid();
    items[0] = Item::new(b"grid", &[0, 0, 0, 1, 0, 129, 0, 50], (129, 50));
    fails(&items, &[2, 3]);
}

/// `irot` turns to the left, `imir` 0 swaps top and bottom, 1 left and right.
#[test]
fn images_are_turned_and_mirrored() {
    let shown = |turns: u8, mirror: Option<u8>| {
        let mut items = grid();
        let mut first = items.remove(0).with(b"irot", &[turns], true);
        if let Some(axis) = mirror {
            first = first.with(b"imir", &[axis], true);
        }
        items.insert(0, first);
        let image = decode(&avif(&items, &[CELLS])).expect("decodes");
        let (w, h) = (image.width, image.height);
        let corners = [(2, 2), (w - 3, 2), (2, h - 3), (w - 3, h - 3)];
        let red = corners.map(|(x, y)| near(px(&image, x, y), [255, 0, 0, 255]));
        ((w, h), red)
    };
    let (left, right) = ([true, false, true, false], [false, true, false, true]);
    let (top, bottom) = ([true, true, false, false], [false, false, true, true]);
    assert_eq!(shown(0, None), ((100, 50), left));
    assert_eq!(shown(1, None), ((50, 100), bottom));
    assert_eq!(shown(2, None), ((100, 50), right));
    assert_eq!(shown(3, None), ((50, 100), top));
    assert_eq!(shown(0, Some(0)), ((100, 50), left));
    assert_eq!(shown(0, Some(1)), ((100, 50), right));
    assert_eq!(shown(1, Some(0)), ((50, 100), top));
    assert_eq!(shown(1, Some(1)), ((50, 100), bottom));
}

/// As in Chrome: a crop counts when it keeps the upper left corner.
#[test]
fn crops_at_the_corner_apply() {
    let size = |clap: [u32; 8]| {
        let item = Item::tile(RED).with(b"clap", &words(&clap), true);
        let image = decode(&avif(&[item], &[])).expect("decodes");
        (image.width, image.height)
    };
    let minus = |n: i32| (-n) as u32;
    assert_eq!(size([30, 1, 20, 1, minus(17), 1, minus(22), 1]), (30, 20));
    assert_eq!(size([30, 1, 20, 1, 0, 1, 0, 1]), (64, 64));
    assert_eq!(size([90, 1, 20, 1, 13, 1, minus(22), 1]), (64, 64));
    assert_eq!(size([30, 0, 20, 1, minus(17), 1, minus(22), 0]), (64, 64));
}

#[test]
fn unknown_properties_matter_when_essential() {
    let with = |kind, essential| decode(&avif(&[Item::tile(RED).with(kind, &[0], essential)], &[]));
    assert!(with(b"what", false).is_ok());
    assert!(with(b"what", true).is_err());
    assert!(with(b"irot", false).is_err());
}

#[test]
fn sequences_play() {
    let image = decode(MOVING).expect("decodes");
    assert!(near(px(&image, 8, 8), [255, 0, 0, 255]));
    let animation = image.animation.as_ref().expect("an animation");
    let start = Instant::now();
    let at = |ms| animation.frame_pixels_at(start + Duration::from_millis(ms))[..4].to_vec();
    assert!(near(at(0).try_into().unwrap(), [255, 0, 0, 255]));
    assert!(near(at(150).try_into().unwrap(), [0, 0, 255, 255]));
}

/// A file says how large it is before anything is allocated.
#[test]
fn stated_sizes_are_checked() {
    for size in [(0, 64), (1 << 16, 1 << 16), (u32::MAX, u32::MAX)] {
        assert!(decode(&avif(&[Item::new(b"av01", RED, size)], &[])).is_err());
    }
    // The picture is another size than its item, either way.
    for size in [(32, 32), (65, 64), (4096, 4096)] {
        assert!(decode(&avif(&[Item::new(b"av01", RED, size)], &[])).is_err());
    }
}

/// Cut and damaged files give an error or an image of the size they state.
#[test]
fn damaged_files_are_harmless() {
    let mut masked = grid();
    masked.push(Item::tile(HALF).with(b"auxC", ALPHA, true));
    let files = [
        avif(&masked, &[CELLS, (b"auxl", 4, &[2])]),
        avif(&[Item::tile(RED).with(b"irot", &[1], true)], &[]),
        GRADIENT.to_vec(),
        MOVING.to_vec(),
    ];
    let try_one = |bytes: &[u8]| {
        if let Ok(image) = decode(bytes) {
            let pixels = u64::from(image.width) * u64::from(image.height);
            assert_eq!(image.pixels.len() as u64, pixels * 4);
        }
    };
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for file in &files {
        for len in 0..file.len() {
            try_one(&file[..len]);
        }
        for _ in 0..1500 {
            let mut bytes = file.clone();
            for _ in 0..=random(3) {
                let at = random(bytes.len());
                bytes[at] = [0, 1, 0x7f, 0x80, 0xff, random(256) as u8][random(6)];
            }
            try_one(&bytes);
        }
    }
}
