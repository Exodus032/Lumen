//! Playlists of HTTP Live Streaming (RFC 8216): what `.m3u8` files say.

use std::sync::Arc;

use lumen_common::Url;

/// What an address with a playlist has.
#[derive(Clone, Debug, PartialEq)]
pub enum Playlist {
    Master(Master),
    Media(Media),
}

/// The same film in several qualities.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Master {
    pub variants: Vec<Variant>,
    /// Sound with files of its own.
    pub sounds: Vec<Sound>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    pub url: Url,
    /// Bits per second.
    pub bandwidth: u64,
    pub height: Option<u32>,
    /// `None`: not stated.
    pub codecs: Option<String>,
    /// The group of [`Sound`]s it goes with.
    pub audio: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    pub group: String,
    /// `None`: it is in the variant's own files.
    pub url: Option<Url>,
    pub default: bool,
}

/// One quality: its parts in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    /// Longest part in seconds.
    pub target: f64,
    /// Nothing will be added.
    pub ended: bool,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub place: Place,
    /// The same number in every version of the list.
    pub number: u64,
    /// Seconds: from the first part of the first list on, and how long.
    pub at: f64,
    pub len: f64,
    /// Parts with the same number have one clock.
    pub clock: u64,
    pub key: Option<Key>,
    /// What comes before it (`EXT-X-MAP`).
    pub header: Option<Arc<Place>>,
}

/// A file, or `(offset, length)` of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub url: Url,
    pub bytes: Option<(u64, u64)>,
}

/// The file is encrypted as a whole, with AES-128 in CBC mode.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub url: Arc<Url>,
    pub iv: [u8; 16],
}

/// The list's most parts: a week of two seconds each.
const MAX_PARTS: usize = 400_000;
/// Bytes of its addresses, which may all be short names behind a long base.
const MAX_ADDRESSES: usize = 128 << 20;

/// `NAME=value,NAME="value, too"`.
fn attributes(mut text: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    while let Some((name, rest)) = text.split_once('=') {
        let (value, rest) = match rest.strip_prefix('"') {
            Some(quoted) => {
                let (value, rest) = quoted.split_once('"').unwrap_or((quoted, ""));
                (value, rest.strip_prefix(',').unwrap_or(rest))
            }
            None => rest.split_once(',').unwrap_or((rest, "")),
        };
        out.push((name.trim(), value.trim()));
        text = rest;
    }
    out
}

fn attribute<'a>(all: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    all.iter()
        .find(|(n, _)| *n == name)
        .map(|(_, value)| *value)
}

/// `length@offset`; without an offset it follows `next`.
fn byte_range(text: &str, next: u64) -> Option<(u64, u64)> {
    let (len, offset) = match text.trim().split_once('@') {
        Some((len, offset)) => (len, offset.trim().parse().ok()?),
        None => (text.trim(), next),
    };
    Some((offset, len.parse().ok()?))
}

fn hex(text: &str) -> Option<[u8; 16]> {
    let digits = text.strip_prefix("0x").or(text.strip_prefix("0X"))?;
    Some(u128::from_str_radix(digits, 16).ok()?.to_be_bytes())
}

/// Read the playlist `text` that came from `base`.
pub fn parse(text: &str, base: &Url) -> Result<Playlist, String> {
    let text = text.trim_start_matches('\u{feff}');
    if !text.starts_with("#EXTM3U") {
        return Err("no playlist".to_owned());
    }
    let mut left = MAX_ADDRESSES;
    let mut url = |to: &str| {
        let url = base.join(to).map_err(|e| format!("address: {e}"))?;
        left = left
            .checked_sub(url.as_str().len())
            .ok_or("addresses too long")?;
        Ok::<Url, String>(url)
    };
    let mut master = Master::default();
    let mut media = Media {
        target: 0.0,
        ended: false,
        parts: Vec::new(),
    };
    let (mut first, mut clock) = (0u64, 0u64);
    let (mut at, mut len) = (0.0, None);
    let mut range = None;
    let mut variant: Option<Vec<(&str, &str)>> = None;
    let mut key: Option<(Arc<Url>, Option<[u8; 16]>)> = None;
    let mut header = None;
    for line in text.lines().map(str::trim) {
        let (tag, value) = line.split_once(':').unwrap_or((line, ""));
        match tag {
            "" => {}
            "#EXT-X-STREAM-INF" => variant = Some(attributes(value)),
            "#EXT-X-MEDIA" => {
                let all = attributes(value);
                if attribute(&all, "TYPE") == Some("AUDIO") {
                    master.sounds.push(Sound {
                        group: attribute(&all, "GROUP-ID").unwrap_or_default().to_owned(),
                        url: attribute(&all, "URI").map(&mut url).transpose()?,
                        default: attribute(&all, "DEFAULT") == Some("YES"),
                    });
                }
            }
            "#EXT-X-TARGETDURATION" => media.target = value.parse().unwrap_or(0.0),
            "#EXT-X-MEDIA-SEQUENCE" => first = value.parse().unwrap_or(0),
            "#EXT-X-DISCONTINUITY-SEQUENCE" => clock = value.parse().unwrap_or(0),
            "#EXT-X-DISCONTINUITY" => clock = clock.saturating_add(1),
            "#EXT-X-ENDLIST" => media.ended = true,
            "#EXTINF" => {
                let seconds = value.split(',').next().unwrap_or_default();
                let seconds = seconds.trim().parse::<f64>().ok();
                len = seconds.filter(|s| s.is_finite() && *s >= 0.0);
            }
            "#EXT-X-BYTERANGE" => range = Some(value),
            "#EXT-X-KEY" => {
                let all = attributes(value);
                key = match attribute(&all, "METHOD") {
                    Some("NONE") | None => None,
                    Some("AES-128") => {
                        let from = attribute(&all, "URI").ok_or("a key without address")?;
                        Some((url(from)?.into(), attribute(&all, "IV").and_then(hex)))
                    }
                    Some(other) => return Err(format!("encrypted with {other}")),
                };
            }
            "#EXT-X-MAP" => {
                let all = attributes(value);
                let from = attribute(&all, "URI").ok_or("a header without address")?;
                header = Some(Arc::new(Place {
                    url: url(from)?,
                    bytes: attribute(&all, "BYTERANGE").and_then(|r| byte_range(r, 0)),
                }));
            }
            _ if line.starts_with('#') => {}
            _ => {
                let url = url(line)?;
                if let Some(all) = variant.take() {
                    let height = attribute(&all, "RESOLUTION")
                        .and_then(|size| size.split_once('x'))
                        .and_then(|(_, height)| height.parse().ok());
                    master.variants.push(Variant {
                        url,
                        bandwidth: attribute(&all, "BANDWIDTH")
                            .and_then(|b| b.parse().ok())
                            .unwrap_or(0),
                        height,
                        codecs: attribute(&all, "CODECS").map(str::to_owned),
                        audio: attribute(&all, "AUDIO").map(str::to_owned),
                    });
                    continue;
                }
                let Some(len) = len.take() else {
                    continue;
                };
                if media.parts.len() == MAX_PARTS {
                    return Err("too many parts".to_owned());
                }
                let number = first.saturating_add(media.parts.len() as u64);
                let bytes = range.take().and_then(|r| {
                    let before = media.parts.last().map(|p: &Part| &p.place);
                    let before = before.filter(|p| p.url == url).and_then(|p| p.bytes);
                    let next = |(offset, len): (u64, u64)| offset.saturating_add(len);
                    byte_range(r, before.map_or(0, next))
                });
                media.parts.push(Part {
                    place: Place { url, bytes },
                    number,
                    at,
                    len,
                    clock,
                    key: key.clone().map(|(url, iv)| Key {
                        url,
                        iv: iv.unwrap_or_else(|| u128::from(number).to_be_bytes()),
                    }),
                    header: header.clone(),
                });
                at += len;
            }
        }
    }
    if !master.variants.is_empty() {
        return Ok(Playlist::Master(master));
    }
    if media.target <= 0.0 {
        media.target = media.parts.iter().map(|p| p.len).fold(1.0, f64::max);
    }
    Ok(Playlist::Media(media))
}

impl Media {
    /// Where the last part ends.
    pub fn end(&self) -> f64 {
        self.parts.last().map_or(0.0, |p| p.at + p.len)
    }

    /// Move all parts so that they lie where they lie in `known`, another
    /// version or quality of the same list.
    pub fn align(&mut self, known: &Media) {
        // (Numbers go up by one: the first common part begins one of them.)
        let common = self.parts.first().zip(known.parts.first());
        let common = common.and_then(|(own, other)| {
            let own = self
                .parts
                .get(other.number.saturating_sub(own.number) as usize)?;
            let other = known
                .parts
                .get(own.number.checked_sub(other.number)? as usize)?;
            Some(other.at - own.at)
        });
        let start = self.parts.first().map_or(0.0, |p| p.at);
        let shift = common.unwrap_or(known.end() - start);
        for part in &mut self.parts {
            part.at += shift;
        }
    }

    /// The part to begin with, for one that is not over: three of the longest
    /// before its end, as a player must.
    pub fn live_start(&self) -> usize {
        let from = self.end() - 3.0 * self.target;
        let after = self.parts.iter().position(|p| p.at >= from);
        after.unwrap_or(self.parts.len().saturating_sub(1))
    }

    /// The part that has the moment `time`.
    pub fn part_at(&self, time: f64) -> usize {
        let after = self.parts.partition_point(|p| p.at <= time + 1e-3);
        after.saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(text: &str) -> Media {
        let base = Url::parse("https://a.test/x/list.m3u8?q").unwrap();
        match parse(text, &base).unwrap() {
            Playlist::Media(media) => media,
            master => panic!("{master:?}"),
        }
    }

    #[test]
    fn a_list_of_qualities() {
        let base = Url::parse("https://a.test/x/all.m3u8").unwrap();
        let text = "#EXTM3U\r\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"One, two\",DEFAULT=YES,URI=\"a/s.m3u8\"\r\n\
            #EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"t\",URI=\"t.m3u8\"\r\n\
            #EXT-X-STREAM-INF:BANDWIDTH=800000,CODECS=\"avc1.4d401f,mp4a.40.2\",RESOLUTION=640x360,AUDIO=\"a\"\r\n\
            low.m3u8\r\n\
            #EXT-X-STREAM-INF:BANDWIDTH=90\r\n\r\n\
            /high.m3u8\r\n";
        let Playlist::Master(master) = parse(text, &base).unwrap() else {
            panic!("no master");
        };
        assert_eq!(master.sounds.len(), 1);
        let sound = &master.sounds[0];
        assert_eq!((sound.group.as_str(), sound.default), ("a", true));
        assert_eq!(
            sound.url.as_ref().unwrap().as_str(),
            "https://a.test/x/a/s.m3u8"
        );
        let [low, high] = &master.variants[..] else {
            panic!("{master:?}");
        };
        assert_eq!((low.bandwidth, low.height), (800_000, Some(360)));
        assert_eq!(low.codecs.as_deref(), Some("avc1.4d401f,mp4a.40.2"));
        assert_eq!(high.url.as_str(), "https://a.test/high.m3u8");
        assert!(parse("<html>", &base).is_err());
    }

    #[test]
    fn a_list_of_parts() {
        let list = media(
            "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:7\n\
             #EXT-X-MAP:URI=\"i.mp4\",BYTERANGE=\"100@5\"\n\
             #EXTINF:5.5,title\n#EXT-X-BYTERANGE:10@20\nf.mp4\n\
             #EXTINF:6,\n#EXT-X-BYTERANGE:30\nf.mp4\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXT-X-DISCONTINUITY\n\
             #EXTINF:4,\ng.ts\n\
             #EXT-X-KEY:METHOD=AES-128,URI=\"k\",IV=0x0102\n#EXTINF:1,\nh.ts\n\
             #EXT-X-ENDLIST\n",
        );
        assert!(list.ended);
        assert_eq!((list.target, list.end()), (6.0, 16.5));
        let [a, b, c, d] = &list.parts[..] else {
            panic!("{list:?}");
        };
        assert_eq!(
            (a.place.bytes, b.place.bytes),
            (Some((20, 10)), Some((30, 30)))
        );
        assert_eq!(a.header.as_ref().unwrap().bytes, Some((5, 100)));
        assert_eq!((b.number, b.at, b.clock, c.clock), (8, 5.5, 0, 1));
        assert!(b.key.is_none());
        // Without an IV the number is one.
        assert_eq!(c.key.as_ref().unwrap().iv, 9u128.to_be_bytes());
        assert_eq!(d.key.as_ref().unwrap().iv[14..], [1, 2]);
        assert_eq!(
            [0.0, 5.49, 5.5, 99.0].map(|t| list.part_at(t)),
            [0, 0, 1, 3]
        );
    }

    #[test]
    fn numbers_at_the_end_of_their_range_are_numbers() {
        let most = u64::MAX;
        let list = media(&format!(
            "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{most}\n#EXT-X-DISCONTINUITY-SEQUENCE:{most}\n\
             #EXT-X-BYTERANGE:{most}@{most}\n#EXTINF:1,\na\n#EXT-X-DISCONTINUITY\n\
             #EXT-X-BYTERANGE:5\n#EXTINF:1,\na\n"
        ));
        assert_eq!(list.parts.len(), 2);
    }

    /// A short list cannot ask for its one long address thousands of times.
    #[test]
    fn long_addresses_are_kept_once() {
        let long = "k".repeat(100_000);
        let mut text = format!(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"{long}\"\n#EXT-X-MAP:URI=\"{long}\"\n"
        );
        text += &"#EXTINF:1,\na\n".repeat(1000);
        let list = media(&text);
        let [first, .., last] = &list.parts[..] else {
            panic!("no parts");
        };
        let address = |part: &Part| {
            let (key, header) = (part.key.as_ref().unwrap(), part.header.as_ref().unwrap());
            (key.url.as_str().as_ptr(), header.url.as_str().as_ptr())
        };
        assert_eq!(address(first), address(last));

        // Nor does each part bring the address of the list along.
        let base = Url::parse(&format!("https://a.test/{long}/x.m3u8")).unwrap();
        let text = format!("#EXTM3U\n{}", "#EXTINF:1,\na\n".repeat(3000));
        assert!(parse(&text, &base).is_err());
    }

    #[test]
    fn long_lists_are_aligned_at_once() {
        let list = |first: u32| {
            let parts = "#EXTINF:2,\na\n".repeat(50_000);
            media(&format!("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:{first}\n{parts}"))
        };
        let (old, mut new) = (list(1), list(1_000_000));
        let began = std::time::Instant::now();
        new.align(&old);
        assert!(began.elapsed().as_secs() < 3, "{:?}", began.elapsed());
        assert_eq!(new.parts[0].at, 100_000.0);
    }

    #[test]
    fn a_live_list_goes_on() {
        let list = |first: u32, count: u32| {
            let mut text =
                format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
            for i in 0..count {
                text += &format!("#EXTINF:2,\n{}.ts\n", first + i);
            }
            media(&text)
        };
        let old = list(10, 5);
        assert_eq!((old.ended, old.live_start()), (false, 2));
        let mut new = list(13, 5);
        new.align(&old);
        assert_eq!((new.parts[0].at, new.end()), (6.0, 16.0));
        // Nothing in common: it goes on at the end.
        let mut late = list(90, 2);
        late.align(&new);
        assert_eq!(late.parts[0].at, 16.0);
    }
}
