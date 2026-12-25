//! The container: boxes, items with their properties and references, and the
//! tracks of sequences. Everything is untrusted; sizes and counts are checked
//! against the bytes that are there, or limited.

use std::borrow::Cow;
use std::time::Duration;

use super::super::colour::{Cicp, Icc};
use super::Colours;

/// Of one file. An item takes a few bytes; a grid has 65,536 cells at most.
const MAX_ITEMS: usize = 1 << 16;
/// Extents may take no space at all.
const MAX_EXTENTS: usize = 1 << 17;
/// Frames of a sequence that are looked at; more never fit the budget.
const MAX_SAMPLES: u32 = 1 << 14;

pub type Parsed<T> = std::result::Result<T, String>;

fn cut<T>() -> Parsed<T> {
    Err("truncated".to_owned())
}

/// A big-endian reader.
#[derive(Clone, Copy)]
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Parsed<&'a [u8]> {
        let Some((head, tail)) = self.0.split_at_checked(count) else {
            return cut();
        };
        self.0 = tail;
        Ok(head)
    }

    /// A number of `size` bytes, 0 to 8.
    fn uint(&mut self, size: usize) -> Parsed<u64> {
        let bytes = self.take(size)?;
        Ok(bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b)))
    }

    fn u8(&mut self) -> Parsed<u8> {
        Ok(self.uint(1)? as u8)
    }

    fn u16(&mut self) -> Parsed<u16> {
        Ok(self.uint(2)? as u16)
    }

    fn u32(&mut self) -> Parsed<u32> {
        Ok(self.uint(4)? as u32)
    }

    /// The version and the flags of a full box.
    fn version(&mut self) -> Parsed<(u8, u32)> {
        let word = self.u32()?;
        Ok(((word >> 24) as u8, word & 0xff_ffff))
    }

    /// An id or count of 16 bits, or of 32 in later versions.
    fn id(&mut self, wide: bool) -> Parsed<u32> {
        Ok(self.uint(if wide { 4 } else { 2 })? as u32)
    }

    /// The next box; `None` at the end.
    fn child(&mut self) -> Parsed<Option<([u8; 4], &'a [u8])>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let whole = self.0;
        let size = u64::from(self.u32()?);
        let kind = self.uint(4)? as u32;
        let size = match size {
            0 => whole.len() as u64,
            1 => self.uint(8)?,
            size => size,
        };
        let header = whole.len() - self.0.len();
        let Some(body) = usize::try_from(size)
            .ok()
            .and_then(|size| whole.get(header..size))
        else {
            return cut();
        };
        self.0 = &whole[size as usize..];
        Ok(Some((kind.to_be_bytes(), body)))
    }

    /// The first child box of a kind.
    fn find(mut self, kind: &[u8; 4]) -> Parsed<Option<&'a [u8]>> {
        while let Some((found, body)) = self.child()? {
            if found == *kind {
                return Ok(Some(body));
            }
        }
        Ok(None)
    }

    fn need(self, kind: &[u8; 4]) -> Parsed<Bytes<'a>> {
        match self.find(kind)? {
            Some(body) => Ok(Bytes(body)),
            None => Err(format!("no {} box", String::from_utf8_lossy(kind))),
        }
    }
}

/// The brands of a file, the major one first.
pub fn brands(file: &[u8]) -> Option<impl Iterator<Item = &[u8; 4]>> {
    let size = u32::from_be_bytes(*file.first_chunk()?) as usize;
    if file.get(4..8)? != b"ftyp" || size < 16 {
        return None;
    }
    let brands = file.get(8..size.min(file.len()))?.as_chunks::<4>().0;
    // (The second word is the minor version.)
    let compatible = brands.iter().skip(2);
    Some(brands.first().into_iter().chain(compatible))
}

/// The first box of a kind at the top of the file. The end may be missing.
fn top<'a>(file: &'a [u8], kind: &[u8; 4]) -> Option<Bytes<'a>> {
    let mut rest = Bytes(file);
    while let Ok(Some((found, body))) = rest.child() {
        if found == *kind {
            return Some(Bytes(body));
        }
    }
    None
}

#[derive(Default)]
pub struct Item {
    id: u32,
    kind: [u8; 4],
    /// The data is in the `idat` box, not in the file.
    inside: bool,
    /// Where it is (offset, length; 0: to the end).
    extents: Vec<(u64, u64)>,
    /// Properties by index, and whether they have to be understood.
    properties: Vec<(u16, bool)>,
}

struct Reference {
    kind: [u8; 4],
    from: u32,
    to: Vec<u32>,
}

pub struct File<'a> {
    bytes: &'a [u8],
    idat: &'a [u8],
    primary: u32,
    /// By id.
    items: Vec<Item>,
    properties: Vec<([u8; 4], &'a [u8])>,
    references: Vec<Reference>,
    /// Images with an alpha item, and that item; by image.
    alphas: Vec<(u32, u32)>,
}

#[derive(Clone, Copy)]
pub struct Grid {
    pub columns: u32,
    rows: u32,
    pub width: u32,
    pub height: u32,
}

impl Grid {
    /// The cells cover the image, and none is outside.
    pub fn check(&self, cells: usize, tile: (u32, u32)) -> Parsed<()> {
        let covers = |count: u32, tile: u32, whole: u32| {
            let (count, tile, whole) = (u64::from(count), u64::from(tile), u64::from(whole));
            count * tile >= whole && (count - 1) * tile < whole
        };
        if cells as u64 != u64::from(self.columns) * u64::from(self.rows)
            || !covers(self.columns, tile.0, self.width)
            || !covers(self.rows, tile.1, self.height)
        {
            return Err("a grid that does not fit its cells".to_owned());
        }
        Ok(())
    }
}

/// Which of the pictures in one item is the image.
pub struct Layers {
    pub operating_point: u8,
    pub layer: Option<u8>,
}

impl Layers {
    pub fn plain(&self) -> bool {
        self.operating_point == 0 && self.layer.is_none()
    }
}

/// Applied to a decoded image, in this order.
#[derive(Default)]
pub struct Transformations {
    /// `clap`: width, height and the offset of the center, as fractions.
    pub crop: Option<[u32; 8]>,
    /// Quarter turns to the left.
    pub turns: u8,
    /// `imir`: 0 swaps top and bottom, 1 left and right.
    pub mirror: Option<u8>,
}

/// The items with the alpha of an image.
pub struct Alpha<'f> {
    pub cells: Vec<&'f Item>,
    pub grid: Option<Grid>,
    pub premultiplied: bool,
}

impl<'a> File<'a> {
    pub fn parse(bytes: &'a [u8]) -> Parsed<File<'a>> {
        let mut meta = top(bytes, b"meta").ok_or("no meta box")?;
        meta.version()?;
        let mut file = File {
            bytes,
            idat: meta.find(b"idat")?.unwrap_or_default(),
            primary: 0,
            items: Vec::new(),
            properties: Vec::new(),
            references: Vec::new(),
            alphas: Vec::new(),
        };
        let mut pitm = meta.need(b"pitm")?;
        let wide = pitm.version()?.0 > 0;
        file.primary = pitm.id(wide)?;
        file.infos(meta.need(b"iinf")?)?;
        file.locations(meta.need(b"iloc")?)?;
        let iprp = meta.need(b"iprp")?;
        let mut ipco = iprp.need(b"ipco")?;
        while let Some(property) = ipco.child()? {
            file.properties.push(property);
        }
        let mut rest = iprp;
        while let Some((kind, body)) = rest.child()? {
            if kind == *b"ipma" {
                file.associations(Bytes(body))?;
            }
        }
        if let Some(iref) = meta.find(b"iref")? {
            file.references(Bytes(iref))?;
        }
        Ok(file)
    }

    fn infos(&mut self, mut iinf: Bytes<'_>) -> Parsed<()> {
        let wide = iinf.version()?.0 > 0;
        iinf.id(wide)?;
        while let Some((kind, body)) = iinf.child()? {
            let mut infe = Bytes(body);
            let (version, _) = infe.version()?;
            if kind != *b"infe" || version < 2 {
                continue;
            }
            if self.items.len() == MAX_ITEMS {
                return Err("too many items".to_owned());
            }
            let id = infe.id(version > 2)?;
            // (Its protection is 0 for none; encrypted items stay unread.)
            let clear = infe.u16()? == 0;
            let kind = (infe.u32()?).to_be_bytes();
            self.items.push(Item {
                id,
                kind: if clear { kind } else { *b"----" },
                ..Item::default()
            });
        }
        self.items.sort_by_key(|item| item.id);
        if self.items.windows(2).any(|two| two[0].id == two[1].id) {
            return Err("two items with one id".to_owned());
        }
        Ok(())
    }

    fn index(&self, id: u32) -> Option<usize> {
        self.items.binary_search_by_key(&id, |item| item.id).ok()
    }

    fn item(&self, id: u32) -> Option<&Item> {
        self.index(id).map(|index| &self.items[index])
    }

    fn locations(&mut self, mut iloc: Bytes<'_>) -> Parsed<()> {
        let (version, _) = iloc.version()?;
        if version > 2 {
            return Err("an unknown iloc box".to_owned());
        }
        let sizes = iloc.u16()?;
        let size = |shift: u16| usize::from(sizes >> shift & 15);
        let (offset, length, base) = (size(12), size(8), size(4));
        let index = if version > 0 { size(0) } else { 0 };
        if [offset, length, base, index].iter().any(|size| *size > 8) {
            return Err("a damaged iloc box".to_owned());
        }
        let mut total = 0;
        for _ in 0..iloc.id(version > 1)? {
            let id = iloc.id(version > 1)?;
            let method = if version > 0 { iloc.u16()? & 15 } else { 0 };
            iloc.u16()?;
            let from = iloc.uint(base)?;
            let count = usize::from(iloc.u16()?);
            total += count;
            if total > MAX_EXTENTS {
                return Err("too many extents".to_owned());
            }
            let mut extents = Vec::with_capacity(count);
            for _ in 0..count {
                iloc.uint(index)?;
                let at = from.saturating_add(iloc.uint(offset)?);
                extents.push((at, iloc.uint(length)?));
            }
            if let Some(at) = self.index(id) {
                let item = &mut self.items[at];
                item.inside = method == 1;
                // (Data made from other items is read by nobody.)
                item.extents = if method < 2 { extents } else { Vec::new() };
            }
        }
        Ok(())
    }

    fn associations(&mut self, mut ipma: Bytes<'_>) -> Parsed<()> {
        let (version, flags) = ipma.version()?;
        for _ in 0..ipma.u32()? {
            let id = ipma.id(version > 0)?;
            let count = ipma.u8()?;
            let mut properties = Vec::with_capacity(usize::from(count));
            for _ in 0..count {
                let wide = flags & 1 != 0;
                let value = ipma.uint(1 + usize::from(wide))? as u16;
                let essential = if wide { 0x8000 } else { 0x80 };
                properties.push((value & (essential - 1), value & essential != 0));
            }
            if let Some(at) = self.index(id) {
                self.items[at].properties = properties;
            }
        }
        Ok(())
    }

    fn references(&mut self, mut iref: Bytes<'_>) -> Parsed<()> {
        let wide = iref.version()?.0 > 0;
        while let Some((kind, body)) = iref.child()? {
            let mut body = Bytes(body);
            let from = body.id(wide)?;
            let count = body.u16()?;
            let to = (0..count).map(|_| body.id(wide)).collect::<Parsed<_>>()?;
            self.references.push(Reference { kind, from, to });
        }
        let mut alphas = Vec::new();
        for reference in self.references.iter().filter(|r| r.kind == *b"auxl") {
            let item = self.item(reference.from);
            if item.is_some_and(|item| self.is_alpha(item)) {
                alphas.extend(reference.to.iter().map(|image| (*image, reference.from)));
            }
        }
        alphas.sort_unstable();
        alphas.dedup_by_key(|(image, _)| *image);
        self.alphas = alphas;
        Ok(())
    }

    fn is_alpha(&self, item: &Item) -> bool {
        self.property(item, b"auxC").is_some_and(|b| is_alpha(b.0))
    }

    pub fn primary(&self) -> Parsed<&Item> {
        self.item(self.primary)
            .ok_or_else(|| "no primary item".to_owned())
    }

    /// The body of an item's property.
    fn property(&self, item: &Item, kind: &[u8; 4]) -> Option<Bytes<'a>> {
        let mut own = self.own(item);
        own.find(|(found, ..)| found == kind)
            .map(|(_, body, _)| Bytes(body))
    }

    fn own(&self, item: &Item) -> impl Iterator<Item = ([u8; 4], &'a [u8], bool)> {
        item.properties.iter().filter_map(|&(index, essential)| {
            let (kind, body) = self.properties.get(usize::from(index).checked_sub(1)?)?;
            Some((*kind, *body, essential))
        })
    }

    /// An image has a size, and nothing about it that is not understood.
    pub fn size(&self, item: &Item) -> Parsed<(u32, u32)> {
        for (kind, _, essential) in self.own(item) {
            let known = matches!(
                &kind,
                b"ispe"
                    | b"pixi"
                    | b"av1C"
                    | b"colr"
                    | b"pasp"
                    | b"auxC"
                    | b"clap"
                    | b"irot"
                    | b"imir"
                    | b"a1op"
                    | b"lsel"
                    | b"a1lx"
                    | b"clli"
                    | b"mdcv"
                    | b"amve"
            );
            if essential && !known {
                let kind = String::from_utf8_lossy(&kind).into_owned();
                return Err(format!("the property {kind} is not supported"));
            }
            if !essential && matches!(&kind, b"clap" | b"irot" | b"imir" | b"a1op" | b"lsel") {
                return Err("a transformation that may be left out".to_owned());
            }
        }
        let mut ispe = self
            .property(item, b"ispe")
            .ok_or("an image without size")?;
        ispe.version()?;
        Ok((ispe.u32()?, ispe.u32()?))
    }

    /// The coded data of an item.
    pub fn data(&self, item: &Item) -> Parsed<Cow<'a, [u8]>> {
        if item.kind != *b"av01" {
            return Err("an item that is no AV1 image".to_owned());
        }
        self.raw(item)
    }

    fn raw(&self, item: &Item) -> Parsed<Cow<'a, [u8]>> {
        let source = if item.inside { self.idat } else { self.bytes };
        let part = |&(at, len): &(u64, u64)| {
            let from = usize::try_from(at).ok()?;
            match usize::try_from(len).ok()? {
                0 => source.get(from..),
                len => source.get(from..from.checked_add(len)?),
            }
        };
        let missing = || "image data outside the file".to_owned();
        if let [extent] = item.extents.as_slice() {
            return part(extent).map(Cow::Borrowed).ok_or_else(missing);
        }
        let mut data = Vec::new();
        for extent in &item.extents {
            let part = part(extent).ok_or_else(missing)?;
            // The same bytes may be named again and again.
            if data.len() + part.len() > source.len() {
                return Err("more image data than there is".to_owned());
            }
            data.extend_from_slice(part);
        }
        Ok(Cow::Owned(data))
    }

    /// The layout of a derived image that is a grid.
    pub fn grid(&self, item: &Item) -> Parsed<Option<Grid>> {
        if item.kind != *b"grid" {
            return Ok(None);
        }
        let data = self.raw(item)?;
        let mut data = Bytes(&data);
        data.u8()?;
        let wide = data.u8()? & 1 != 0;
        let (rows, columns) = (u32::from(data.u8()?) + 1, u32::from(data.u8()?) + 1);
        let (width, height) = (data.id(wide)?, data.id(wide)?);
        if self.size(item)? != (width, height) {
            return Err("a grid of another size than its item".to_owned());
        }
        let mut ids: Vec<u32> = self.named(item.id, b"dimg").collect();
        ids.sort_unstable();
        if ids.windows(2).any(|two| two[0] == two[1]) {
            return Err("a grid that repeats a cell".to_owned());
        }
        Ok(Some(Grid {
            columns,
            rows,
            width,
            height,
        }))
    }

    fn named(&self, from: u32, kind: &[u8; 4]) -> impl Iterator<Item = u32> {
        let matching = move |r: &&Reference| r.from == from && r.kind == *kind;
        self.references
            .iter()
            .filter(matching)
            .flat_map(|r| r.to.iter().copied())
    }

    /// The images a grid is made of, row by row.
    pub fn cells(&self, item: &Item) -> Vec<&Item> {
        let cells = self.named(item.id, b"dimg");
        cells.filter_map(|id| self.item(id)).collect()
    }

    fn alpha_of(&self, id: u32) -> Option<&Item> {
        let at = self.alphas.binary_search_by_key(&id, |(image, _)| *image);
        self.item(self.alphas[at.ok()?].1)
    }

    /// The alpha of an image; of a grid each cell may have its own.
    pub fn alpha(&self, item: &Item) -> Parsed<Option<Alpha<'_>>> {
        if let Some(alpha) = self.alpha_of(item.id) {
            if self.size(alpha)? != self.size(item)? {
                return Err("alpha of another size".to_owned());
            }
            let grid = self.grid(alpha)?;
            return Ok(Some(Alpha {
                cells: match grid {
                    Some(_) => self.cells(alpha),
                    None => vec![alpha],
                },
                grid,
                premultiplied: self.named(item.id, b"prem").any(|id| id == alpha.id),
            }));
        }
        let Some(grid) = self.grid(item)? else {
            return Ok(None);
        };
        let cells = self.cells(item);
        if cells
            .first()
            .is_none_or(|cell| self.alpha_of(cell.id).is_none())
        {
            return Ok(None);
        }
        let mut of = Vec::new();
        for cell in &cells {
            of.push(self.alpha_of(cell.id).ok_or("a cell without alpha")?);
        }
        Ok(Some(Alpha {
            cells: of,
            grid: Some(grid),
            premultiplied: false,
        }))
    }

    pub fn layers(&self, item: &Item) -> Parsed<Layers> {
        let operating_point = match self.property(item, b"a1op") {
            Some(mut a1op) => a1op.u8()?,
            None => 0,
        };
        let layer = match self.property(item, b"lsel") {
            Some(mut lsel) => Some(lsel.u16()?).filter(|layer| *layer != 0xffff),
            None => None,
        };
        if operating_point > 31 || layer.is_some_and(|layer| layer > 3) {
            return Err("a layer that cannot be there".to_owned());
        }
        Ok(Layers {
            operating_point,
            layer: layer.map(|layer| layer as u8),
        })
    }

    pub fn colours(&self, item: &Item) -> Parsed<Colours> {
        let colr = |item| self.own(item).filter(|(kind, ..)| kind == b"colr");
        let mut colours = colours_of(colr(item).map(|(_, body, _)| body));
        // A grid may leave it to its cells.
        if colours.is_empty()
            && let Some(cell) = self.cells(item).first()
        {
            colours = colours_of(colr(cell).map(|(_, body, _)| body));
        }
        Ok(colours)
    }

    pub fn transformations(&self, item: &Item) -> Parsed<Transformations> {
        let crop = match self.property(item, b"clap") {
            Some(mut clap) => {
                let mut values = [0; 8];
                for value in &mut values {
                    *value = clap.u32()?;
                }
                Some(values)
            }
            None => None,
        };
        let turns = match self.property(item, b"irot") {
            Some(mut irot) => irot.u8()? & 3,
            None => 0,
        };
        let mirror = match self.property(item, b"imir") {
            Some(mut imir) => Some(imir.u8()? & 1),
            None => None,
        };
        Ok(Transformations {
            crop,
            turns,
            mirror,
        })
    }
}

/// The body of an `auxC` or `auxi` box: a full box with a name.
fn is_alpha(body: &[u8]) -> bool {
    let name = body.get(4..).unwrap_or_default();
    name.starts_with(b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0")
        || name.starts_with(b"urn:mpeg:hevc:2015:auxid:1\0")
}

fn colours_of<'a>(boxes: impl Iterator<Item = &'a [u8]>) -> Colours {
    let mut colours = Colours::default();
    for body in boxes {
        let mut body = Bytes(body);
        let Ok(kind) = body.take(4) else {
            continue;
        };
        match kind {
            b"nclx" => {
                let mut read = || -> Parsed<Cicp> {
                    Ok(Cicp {
                        primaries: body.u16()?,
                        transfer: body.u16()?,
                        matrix: body.u16()?,
                        full_range: body.u8()? & 0x80 != 0,
                    })
                };
                colours.cicp = colours.cicp.or(read().ok());
            }
            b"prof" | b"rICC" => colours.icc = colours.icc.or_else(|| Icc::parse(body.0)),
            _ => {}
        }
    }
    colours
}

/// A frame of a sequence.
pub struct Sample<'a> {
    pub data: &'a [u8],
    pub delay: Duration,
}

pub struct Track<'a> {
    id: u32,
    handler: [u8; 4],
    /// The track this one is the alpha of.
    of: Option<u32>,
    premultiplied_by: Option<u32>,
    pub size: (u32, u32),
    pub colours: Colours,
    pub samples: Vec<Sample<'a>>,
    plays: u32,
}

/// The frames of an image sequence (`avis`).
pub struct Sequence<'a> {
    pub colour: Track<'a>,
    pub alpha: Option<Track<'a>>,
    pub premultiplied: bool,
    /// 0: forever.
    pub plays: u32,
}

impl<'a> Sequence<'a> {
    /// `None`: there is no track with pictures.
    pub fn parse(bytes: &'a [u8]) -> Parsed<Option<Sequence<'a>>> {
        let Some(mut moov) = top(bytes, b"moov") else {
            return Ok(None);
        };
        let mut colour: Option<Track<'a>> = None;
        let mut alpha = None;
        // (The alpha comes after the colours.)
        while let Some((kind, body)) = moov.child()? {
            if kind != *b"trak" {
                continue;
            }
            let Some(track) = Track::parse(Bytes(body), bytes)? else {
                continue;
            };
            match &colour {
                None if track.handler == *b"pict" && track.of.is_none() => colour = Some(track),
                Some(colour) if alpha.is_none() && track.of == Some(colour.id) => {
                    alpha = Some(track);
                }
                _ => {}
            }
        }
        Ok(colour.map(|colour| Sequence {
            premultiplied: alpha
                .as_ref()
                .is_some_and(|alpha| colour.premultiplied_by == Some(alpha.id)),
            plays: colour.plays,
            colour,
            alpha,
        }))
    }
}

impl<'a> Track<'a> {
    fn parse(trak: Bytes<'a>, file: &'a [u8]) -> Parsed<Option<Track<'a>>> {
        let mut tkhd = trak.need(b"tkhd")?;
        let long = tkhd.version()?.0 == 1;
        let word = if long { 8 } else { 4 };
        tkhd.take(2 * word)?;
        let id = tkhd.u32()?;
        tkhd.take(4)?;
        let duration = tkhd.uint(word)?;
        let unlimited = duration == if long { u64::MAX } else { u64::from(u32::MAX) };

        let mdia = trak.need(b"mdia")?;
        let mut hdlr = mdia.need(b"hdlr")?;
        hdlr.take(8)?;
        let handler = hdlr.u32()?.to_be_bytes();
        let mut mdhd = mdia.need(b"mdhd")?;
        let word = if mdhd.version()?.0 == 1 { 8 } else { 4 };
        mdhd.take(2 * word)?;
        let timescale = mdhd.u32()?.max(1);

        let stbl = mdia.need(b"minf")?.need(b"stbl")?;
        let mut stsd = stbl.need(b"stsd")?;
        stsd.take(8)?;
        let Some((codec, mut entry)) = stsd.child()?.map(|(kind, body)| (kind, Bytes(body))) else {
            return Ok(None);
        };
        if codec != *b"av01" || !matches!(&handler, b"pict" | b"auxv") {
            return Ok(None);
        }
        // A VisualSampleEntry: the size after 24 bytes, boxes after 78.
        entry.take(24)?;
        let size = (u32::from(entry.u16()?), u32::from(entry.u16()?));
        entry.take(50)?;
        let mut colr = Vec::new();
        while let Some((kind, body)) = entry.child()? {
            match &kind {
                b"colr" => colr.push(body),
                // Another kind of auxiliary track, such as depth.
                b"auxi" if !is_alpha(body) => return Ok(None),
                _ => {}
            }
        }

        let mut of = None;
        let mut premultiplied_by = None;
        if let Some(tref) = trak.find(b"tref")? {
            let tref = Bytes(tref);
            let first = |body: Option<&[u8]>| body.map(|b| Bytes(b).u32()).transpose();
            of = first(tref.find(b"auxl")?)?;
            premultiplied_by = first(tref.find(b"prem")?)?;
        }

        let mut plays = 0;
        if let Some(edts) = trak.find(b"edts")?
            && let Some(elst) = Bytes(edts).find(b"elst")?
        {
            let mut elst = Bytes(elst);
            let (version, flags) = elst.version()?;
            elst.u32()?;
            let segment = elst.uint(if version == 1 { 8 } else { 4 })?.max(1);
            plays = match (flags & 1 != 0, unlimited) {
                (false, _) => 1,
                (true, true) => 0,
                (true, false) => u32::try_from(duration.div_ceil(segment)).unwrap_or(0),
            };
        }
        Ok(Some(Track {
            id,
            handler,
            of,
            premultiplied_by,
            size,
            colours: colours_of(colr.into_iter()),
            samples: samples(stbl, file, timescale)?,
            plays,
        }))
    }
}

/// The sample table: sizes, chunks and times.
fn samples<'a>(stbl: Bytes<'a>, file: &'a [u8], timescale: u32) -> Parsed<Vec<Sample<'a>>> {
    let mut stsz = stbl.need(b"stsz")?;
    stsz.version()?;
    let uniform = stsz.u32()?;
    let count = stsz.u32()?.min(MAX_SAMPLES);
    let (mut offsets, word) = match stbl.find(b"stco")? {
        Some(stco) => (Bytes(stco), 4),
        None => (stbl.need(b"co64")?, 8),
    };
    offsets.version()?;
    offsets.u32()?;
    let mut stsc = stbl.need(b"stsc")?;
    stsc.version()?;
    stsc.u32()?;
    let mut stts = stbl.need(b"stts")?;
    stts.version()?;
    stts.u32()?;

    // The next run of chunks: its first one, and the samples in each.
    let run = |stsc: &mut Bytes<'_>| -> Option<(u32, u32)> {
        let next = (stsc.u32().ok()?, stsc.u32().ok()?);
        stsc.u32().ok().map(|_| next)
    };
    let mut next = run(&mut stsc);
    let (mut chunk, mut in_chunk, mut left, mut at) = (0u32, 0, 0, 0u64);
    let (mut same, mut ticks) = (0, 0);
    let mut out = Vec::new();
    for _ in 0..count {
        let size = if uniform > 0 { uniform } else { stsz.u32()? };
        while left == 0 {
            chunk += 1;
            at = offsets.uint(word)?;
            if let Some((_, samples)) = next.filter(|(first, _)| *first == chunk) {
                in_chunk = samples;
                next = run(&mut stsc);
            }
            left = in_chunk;
        }
        left -= 1;
        if same == 0 {
            (same, ticks) = (stts.u32()?, stts.u32()?);
        }
        same = same.saturating_sub(1);
        let from = usize::try_from(at).unwrap_or(usize::MAX);
        let data = file.get(from..from.saturating_add(size as usize));
        out.push(Sample {
            data: data.ok_or("a frame outside the file")?,
            delay: Duration::from_secs_f64(f64::from(ticks) / f64::from(timescale)),
        });
        at = at.saturating_add(u64::from(size));
    }
    Ok(out)
}
