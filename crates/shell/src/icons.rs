//! The icons of the sites the user visits: which one a page has, and its
//! pixels. The normal profile's are in one small file (`icons.bin` next to
//! the history), read when they are drawn; an incognito profile's stay in
//! memory and go with it.
//!
//! An icon belongs to the site whose page named it. Another site that names
//! the same address fetches it itself, so neither can tell from its own
//! server that the browser has been to the other.
//!
//! The file is a log: icons, and which pages have them. The last word on
//! something counts; it is written anew without the rest when it is long.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use lumen_common::Url;
use lumen_common::image::{DecodedImage, ImageRef};
use lumen_common::msg::SiteIcon;

const MAGIC: &[u8; 8] = b"LMICONS1";
/// Icons kept; the file is written anew when it holds twice as many.
const MAX_ICONS: usize = 400;
/// Decoded icons in memory (4 KB each at most).
const MAX_DECODED: usize = 96;
/// An icon is asked for again after a week, as in Chrome.
const FRESH_SECS: u64 = 7 * 24 * 3600;

/// What is known of an icon a page names.
#[derive(Clone, Debug)]
pub enum Known {
    /// Here, and new enough.
    Fresh(ImageRef),
    /// Here, but due to be fetched again.
    Old(ImageRef),
    /// It could not be had in this session.
    Broken,
    Unknown,
}

/// Where an icon's record is.
#[derive(Clone, Copy, Debug)]
struct Slot {
    offset: u64,
    len: u32,
    fetched: u64,
}

#[derive(Debug, Default)]
pub struct Icons {
    path: Option<PathBuf>,
    /// The file was read.
    open: bool,
    /// Icon key → its record in the file.
    slots: HashMap<String, Slot>,
    /// Page key → icon key.
    pages: HashMap<String, String>,
    /// Records of icons in the file, with those replaced since.
    written: usize,
    /// Decoded icons, with when they were last asked for (and, without a
    /// file, fetched).
    decoded: HashMap<String, (ImageRef, u64, u64)>,
    clock: u64,
    broken: HashSet<String>,
    /// The normal profile's, read by an incognito one (its bookmarks).
    base: Option<Arc<Mutex<Icons>>>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// What a page's icon is filed under: its site and first folder (one host
/// may hold several applications), and the site alone.
fn page_keys(page: &Url) -> Option<[String; 2]> {
    if !matches!(page.scheme(), "http" | "https") {
        return None;
    }
    let site = page.origin().ascii_serialization();
    let folder = page.path_segments()?.next().unwrap_or("");
    Some([format!("{site}/{folder}"), site])
}

fn icon_key(page: &Url, icon: Option<&Url>, pixels: &SiteIcon) -> String {
    let site = page.origin().ascii_serialization();
    match icon {
        Some(url) => format!("{site} {url}"),
        None => {
            let mut hasher = DefaultHasher::new();
            pixels.pixels.hash(&mut hasher);
            format!("{site} {:x}", hasher.finish())
        }
    }
}

fn image(icon: &SiteIcon) -> ImageRef {
    Arc::new(DecodedImage::raster(
        icon.width,
        icon.height,
        icon.pixels.clone(),
    ))
}

impl Icons {
    /// Icons that are never written down, over the normal profile's.
    pub fn incognito(base: Arc<Mutex<Icons>>) -> Icons {
        Icons {
            base: Some(base),
            ..Icons::default()
        }
    }

    pub fn at(path: PathBuf) -> Icons {
        Icons {
            path: Some(path),
            ..Icons::default()
        }
    }

    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("icons.bin"))
    }

    fn read_index(&mut self) {
        if std::mem::replace(&mut self.open, true) {
            return;
        }
        let Some(bytes) = self.path.as_ref().and_then(|p| fs::read(p).ok()) else {
            return;
        };
        if bytes.starts_with(MAGIC) {
            let mut at = MAGIC.len();
            while let Some((end, record)) = Record::read(&bytes, at) {
                match record {
                    Record::Icon { key, fetched, .. } => {
                        self.written += 1;
                        let slot = Slot {
                            offset: at as u64,
                            len: (end - at) as u32,
                            fetched,
                        };
                        self.slots.insert(key.to_owned(), slot);
                    }
                    Record::Page { page, icon } => {
                        self.pages.insert(page.to_owned(), icon.to_owned());
                    }
                }
                at = end;
            }
            if at == bytes.len() {
                return;
            }
        }
        // (Damaged: what could be read is kept.)
        self.rewrite();
    }

    fn icon(&mut self, key: &str) -> Option<ImageRef> {
        self.clock += 1;
        if let Some((icon, used, _)) = self.decoded.get_mut(key) {
            *used = self.clock;
            return Some(icon.clone());
        }
        let slot = *self.slots.get(key)?;
        let mut bytes = vec![0; slot.len as usize];
        let mut file = File::open(self.path.as_ref()?).ok()?;
        file.seek(SeekFrom::Start(slot.offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        let icon = match Record::read(&bytes, 0)? {
            (_, Record::Icon { key: k, data, .. }) if k == key => image(&unpack(data)?),
            _ => return None,
        };
        self.remember(key, icon.clone(), slot.fetched);
        Some(icon)
    }

    fn remember(&mut self, key: &str, icon: ImageRef, fetched: u64) {
        // (Without a file this is all there is.)
        let most = if self.path.is_some() {
            MAX_DECODED
        } else {
            MAX_ICONS
        };
        if self.decoded.len() >= most
            && let Some(oldest) = self
                .decoded
                .iter()
                .min_by_key(|(_, (_, used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            self.decoded.remove(&oldest);
        }
        self.decoded
            .insert(key.to_owned(), (icon, self.clock, fetched));
    }

    /// The icon of `page`, as far as it was seen.
    pub fn of_page(&mut self, page: &Url) -> Option<ImageRef> {
        self.read_index();
        let keys = page_keys(page)?;
        let own = keys
            .iter()
            .find_map(|k| self.pages.get(k))
            .cloned()
            .and_then(|key| self.icon(&key));
        own.or_else(|| lock(self.base.as_ref()?).of_page(page))
    }

    /// The icon at `icon`, which `page` names.
    pub fn known(&mut self, page: &Url, icon: &Url) -> Known {
        self.read_index();
        let key = format!("{} {icon}", page.origin().ascii_serialization());
        if let Some(found) = self.icon(&key) {
            self.file_page(page, &key);
            let fetched = match self.slots.get(&key) {
                Some(slot) => slot.fetched,
                None => self.decoded.get(&key).map_or(0, |d| d.2),
            };
            return if now().saturating_sub(fetched) < FRESH_SECS || self.broken.contains(&key) {
                Known::Fresh(found)
            } else {
                Known::Old(found)
            };
        }
        if self.broken.contains(&key) {
            return Known::Broken;
        }
        Known::Unknown
    }

    /// `page` has this icon, from the address `url` (`None`: it holds the
    /// icon itself).
    pub fn store(&mut self, page: &Url, url: Option<&Url>, icon: &SiteIcon) -> ImageRef {
        self.read_index();
        let key = icon_key(page, url, icon);
        let found = image(icon);
        self.broken.remove(&key);
        let known = url.is_none() && self.slots.contains_key(&key);
        if !known && page_keys(page).is_some() {
            let record = Record::icon(&key, now(), icon);
            if let Some(offset) = self.append(&record) {
                let slot = Slot {
                    offset,
                    len: record.len() as u32,
                    fetched: now(),
                };
                self.written += 1;
                self.slots.insert(key.clone(), slot);
            }
            self.decoded.remove(&key);
            self.clock += 1;
            self.remember(&key, found.clone(), now());
        }
        self.file_page(page, &key);
        if self.written > 2 * MAX_ICONS {
            self.rewrite();
        }
        found
    }

    /// The icon at `url`, which `page` names, could not be had.
    pub fn failed(&mut self, page: &Url, url: &Url) {
        if self.broken.len() >= 1000 {
            self.broken.clear();
        }
        self.broken
            .insert(format!("{} {url}", page.origin().ascii_serialization()));
    }

    fn file_page(&mut self, page: &Url, icon: &str) {
        let Some([own, site]) = page_keys(page) else {
            return;
        };
        // The site has the icon of its start page, or the first one seen.
        let start = page.path() == "/" || !self.pages.contains_key(&site);
        for (key, wanted) in [(own, true), (site, start)] {
            if wanted && self.pages.get(&key).is_none_or(|i| i != icon) {
                self.append(&Record::page(&key, icon));
                self.pages.insert(key, icon.to_owned());
            }
        }
    }

    /// Where the record starts in the file; `None`: there is no file.
    fn append(&self, record: &[u8]) -> Option<u64> {
        let path = self.path.as_ref()?;
        let open = || OpenOptions::new().create(true).append(true).open(path);
        let mut file = match open() {
            Ok(file) => file,
            Err(_) => {
                fs::create_dir_all(path.parent()?).ok()?;
                open().ok()?
            }
        };
        let mut end = file.seek(SeekFrom::End(0)).ok()?;
        if end == 0 {
            file.write_all(MAGIC).ok()?;
            end = MAGIC.len() as u64;
        }
        file.write_all(record).ok()?;
        Some(end)
    }

    /// Writes the file anew with the newest [`MAX_ICONS`] and their pages.
    fn rewrite(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let old = fs::read(&path).unwrap_or_default();
        let mut slots: Vec<(String, Slot)> = std::mem::take(&mut self.slots).into_iter().collect();
        // (The last written are the last used or fetched.)
        slots.sort_by_key(|(_, s)| std::cmp::Reverse(s.offset));
        slots.truncate(MAX_ICONS);
        slots.reverse();
        let mut out = MAGIC.to_vec();
        for (key, slot) in slots {
            let from = slot.offset as usize;
            let Some(record) = old.get(from..from + slot.len as usize) else {
                continue;
            };
            let offset = out.len() as u64;
            out.extend_from_slice(record);
            self.slots.insert(key, Slot { offset, ..slot });
        }
        self.written = self.slots.len();
        let slots = &self.slots;
        self.pages.retain(|_, icon| slots.contains_key(icon));
        for (page, icon) in &self.pages {
            out.extend(Record::page(page, icon));
        }
        let tmp = path.with_extension("bin.tmp");
        let result = fs::write(&tmp, &out).and_then(|()| fs::rename(&tmp, &path));
        if let Err(e) = result {
            eprintln!("lumen: icons: {e}");
            self.slots.clear();
            self.pages.clear();
        }
    }

    /// Forgets the icons of every site `keep` does not name (by its
    /// origin): with the last trace of it in the history.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.read_index();
        let site = |icon: &str| icon.split(' ').next().unwrap_or("").to_owned();
        let before = self.pages.len() + self.slots.len();
        self.pages.retain(|_, icon| keep(&site(icon)));
        self.slots.retain(|icon, _| keep(&site(icon)));
        self.decoded.retain(|icon, _| keep(&site(icon)));
        self.broken.retain(|icon| keep(&site(icon)));
        if self.pages.len() + self.slots.len() != before {
            self.rewrite();
        }
    }
}

fn lock(icons: &Mutex<Icons>) -> std::sync::MutexGuard<'_, Icons> {
    icons.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Icons for one of the browser's own pages: a class for each, whose rules
/// (the pictures themselves) follow in a style sheet once.
pub struct IconSheet<'a> {
    icons: &'a mut Icons,
    /// (The icons are held so that no other takes the place of one.)
    classes: HashMap<*const DecodedImage, (usize, ImageRef)>,
    rules: String,
}

impl<'a> IconSheet<'a> {
    /// What every element with [`Self::class`] needs: a globe until its rule
    /// says better.
    pub const BASE: &'static str = ".ic{display:inline-block;flex:none;width:16px;height:16px;\
margin-right:10px;vertical-align:-3px;background:center/contain no-repeat \
url(\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' \
stroke='%23808080'><circle cx='8' cy='8' r='6.5'/><ellipse cx='8' cy='8' rx='3' ry='6.5'/>\
<path d='M1.5 8h13'/></svg>\")}";

    pub fn new(icons: &'a mut Icons) -> IconSheet<'a> {
        IconSheet {
            icons,
            classes: HashMap::new(),
            rules: String::new(),
        }
    }

    /// The `class` of an element with the icon of the page at `url`.
    pub fn class(&mut self, url: &str) -> String {
        let icon = Url::parse(url).ok().and_then(|u| self.icons.of_page(&u));
        let Some(icon) = icon else {
            return "ic".to_owned();
        };
        let key = Arc::as_ptr(&icon);
        if let Some((n, _)) = self.classes.get(&key) {
            return format!("ic i{n}");
        }
        let n = self.classes.len();
        if let Some(data) = data_url(&icon) {
            let _ = write!(self.rules, ".i{n}{{background-image:url({data})}}");
        }
        self.classes.insert(key, (n, icon));
        format!("ic i{n}")
    }

    /// The rules of the classes given out.
    pub fn style(&self) -> String {
        match self.rules.as_str() {
            "" => String::new(),
            rules => format!("<style>{rules}</style>"),
        }
    }
}

/// `image` as a `data:` URL for the browser's own pages.
pub fn data_url(image: &DecodedImage) -> Option<String> {
    let mut pixels = image.pixels.clone();
    for p in pixels.chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(&pixels))
        .ok()?;
    Some(format!("data:image/png;base64,{}", base64(&out)))
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .chain(std::iter::repeat(&0))
            .take(3)
            .fold(0u32, |n, b| n << 8 | u32::from(*b));
        for i in 0..4 {
            let digit = DIGITS[(n >> (18 - 6 * i)) as usize & 63];
            out.push(if i > chunk.len() { '=' } else { digit as char });
        }
    }
    out
}

/// `icon`'s pixels, packed.
fn pack(icon: &SiteIcon) -> Vec<u8> {
    let mut out = vec![icon.width as u8, icon.height as u8];
    let mut encoder = ZlibEncoder::new(&mut out, Compression::default());
    // (Writing to memory does not fail.)
    let _ = encoder.write_all(&icon.pixels);
    let _ = encoder.finish();
    out
}

fn unpack(data: &[u8]) -> Option<SiteIcon> {
    let (&[w, h], data) = data.split_first_chunk()?;
    let (w, h) = (u32::from(w), u32::from(h));
    let size = (w * h * 4) as usize;
    let mut pixels = Vec::with_capacity(size);
    ZlibDecoder::new(data)
        .take(size as u64 + 1)
        .read_to_end(&mut pixels)
        .ok()?;
    SiteIcon::new(w, h, pixels)
}

/// `length: u32, kind: u8, first's length: u16, first, rest`.
enum Record<'a> {
    Icon {
        key: &'a str,
        fetched: u64,
        data: &'a [u8],
    },
    Page {
        page: &'a str,
        icon: &'a str,
    },
}

impl<'a> Record<'a> {
    fn write(kind: u8, first: &str, rest: &[&[u8]]) -> Vec<u8> {
        let len = 3 + first.len() + rest.iter().map(|r| r.len()).sum::<usize>();
        let mut out = Vec::with_capacity(4 + len);
        out.extend((len as u32).to_le_bytes());
        out.push(kind);
        out.extend((first.len() as u16).to_le_bytes());
        out.extend(first.as_bytes());
        for r in rest {
            out.extend(*r);
        }
        out
    }

    fn icon(key: &str, fetched: u64, icon: &SiteIcon) -> Vec<u8> {
        Record::write(1, key, &[&fetched.to_le_bytes(), &pack(icon)])
    }

    fn page(page: &str, icon: &str) -> Vec<u8> {
        Record::write(2, page, &[icon.as_bytes()])
    }

    /// The record at `at` and where it ends.
    fn read(bytes: &'a [u8], at: usize) -> Option<(usize, Record<'a>)> {
        let rest = bytes.get(at..)?;
        let (len, rest) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        let (body, _) = rest.split_at_checked(len)?;
        let (&[kind, a, b], body) = body.split_first_chunk::<3>()?;
        let (first, body) = body.split_at_checked(u16::from_le_bytes([a, b]).into())?;
        let first = std::str::from_utf8(first).ok()?;
        let record = match kind {
            1 => {
                let (fetched, data) = body.split_first_chunk::<8>()?;
                Record::Icon {
                    key: first,
                    fetched: u64::from_le_bytes(*fetched),
                    data,
                }
            }
            2 => Record::Page {
                page: first,
                icon: std::str::from_utf8(body).ok()?,
            },
            _ => return None,
        };
        Some((at + 4 + len, record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    fn icon(shade: u8) -> SiteIcon {
        SiteIcon::new(2, 2, [shade, 0, 0, 255].repeat(4)).unwrap()
    }

    fn file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumen-icons-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("icons.bin")
    }

    fn shade(icon: Option<ImageRef>) -> Option<u8> {
        icon.map(|i| i.pixels[0])
    }

    #[test]
    fn icons_survive_a_restart_and_stay_with_their_site() {
        let path = file("restart");
        let shared = u("https://cdn.test/i.png");
        let mut icons = Icons::at(path.clone());
        icons.store(&u("https://a.test/"), Some(&shared), &icon(10));
        icons.store(
            &u("https://a.test/mail/x"),
            Some(&u("https://a.test/m.png")),
            &icon(20),
        );
        let mut icons = Icons::at(path);
        assert_eq!(shade(icons.of_page(&u("https://a.test/about"))), Some(10));
        assert_eq!(shade(icons.of_page(&u("https://a.test/mail/y"))), Some(20));
        assert!(matches!(
            icons.known(&u("https://a.test/z"), &shared),
            Known::Fresh(_)
        ));
        // Another site learns nothing from it.
        assert!(matches!(
            icons.known(&u("https://b.test/"), &shared),
            Known::Unknown
        ));
        assert!(icons.of_page(&u("https://b.test/")).is_none());
    }

    #[test]
    fn a_long_or_damaged_file_is_written_anew() {
        let path = file("long");
        let mut icons = Icons::at(path.clone());
        for i in 0..2 * MAX_ICONS + 1 {
            let page = u(&format!("https://s{i}.test/"));
            icons.store(&page, Some(&page.join("i.png").unwrap()), &icon(i as u8));
        }
        assert_eq!(icons.slots.len(), MAX_ICONS);
        let mut bytes = fs::read(&path).unwrap();
        assert!(bytes.len() < 100_000, "{}", bytes.len());
        bytes.truncate(bytes.len() - 3);
        fs::write(&path, bytes).unwrap();
        let mut icons = Icons::at(path);
        let last = u(&format!("https://s{}.test/", 2 * MAX_ICONS));
        assert_eq!(shade(icons.of_page(&last)), Some((2 * MAX_ICONS) as u8));
        assert!(icons.of_page(&u("https://s0.test/")).is_none());
    }

    #[test]
    fn incognito_writes_nothing_and_reads_the_bookmarks_icons() {
        let path = file("incognito");
        let mut normal = Icons::at(path.clone());
        normal.store(&u("https://a.test/"), None, &icon(1));
        let before = fs::read(&path).unwrap();
        let normal = Arc::new(Mutex::new(normal));
        let mut own = Icons::incognito(normal.clone());
        own.store(
            &u("https://b.test/"),
            Some(&u("https://b.test/i")),
            &icon(2),
        );
        assert_eq!(shade(own.of_page(&u("https://a.test/"))), Some(1));
        assert_eq!(shade(own.of_page(&u("https://b.test/"))), Some(2));
        assert!(lock(&normal).of_page(&u("https://b.test/")).is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn forgotten_sites_leave_the_file() {
        let path = file("forget");
        let mut icons = Icons::at(path.clone());
        icons.store(
            &u("https://a.test/"),
            Some(&u("https://a.test/i")),
            &icon(1),
        );
        icons.store(
            &u("https://b.test/"),
            Some(&u("https://b.test/i")),
            &icon(2),
        );
        icons.retain(|site| site == "https://b.test");
        assert!(icons.of_page(&u("https://a.test/")).is_none());
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(6).any(|w| w == b"a.test"));
        assert_eq!(
            shade(Icons::at(path).of_page(&u("https://b.test/"))),
            Some(2)
        );
    }

    #[test]
    fn data_urls_are_base64() {
        assert_eq!(base64(b"M"), "TQ==");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"Man"), "TWFu");
        assert!(
            data_url(&image(&icon(3)))
                .unwrap()
                .starts_with("data:image/png;base64,iVBORw0KGgo")
        );
    }
}
