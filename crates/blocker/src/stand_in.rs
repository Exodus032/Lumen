//! Harmless files that take the place of blocked ones, by the names rules
//! give them (`rewrite=abp-resource:…`, `redirect=…`). Lumen's own: they
//! offer what pages call, and do nothing.

/// A file to answer with.
#[derive(Debug, PartialEq, Eq)]
pub struct StandIn {
    /// Every name rules use for it.
    names: &'static [&'static str],
    pub content_type: &'static str,
    pub body: Body,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Body {
    Bytes(&'static [u8]),
    /// A transparent picture so large.
    Picture(u16, u16),
    /// A tenth of a second of silence.
    Silence,
}

const SCRIPT: &str = "text/javascript; charset=utf-8";

const fn script(names: &'static [&'static str], source: &'static str) -> StandIn {
    StandIn {
        names,
        content_type: SCRIPT,
        body: Body::Bytes(source.as_bytes()),
    }
}

const fn text(
    names: &'static [&'static str],
    content_type: &'static str,
    body: &'static str,
) -> StandIn {
    StandIn {
        names,
        content_type,
        body: Body::Bytes(body.as_bytes()),
    }
}

const fn picture(names: &'static [&'static str], width: u16, height: u16) -> StandIn {
    StandIn {
        names,
        content_type: "image/gif",
        body: Body::Picture(width, height),
    }
}

static ALL: &[StandIn] = &[
    script(&["noopjs", "noop.js", "blank-js"], "(function(){})();\n"),
    text(&["noopcss", "noop.css", "blank-css"], "text/css", ""),
    text(&["nooptext", "noop.txt", "blank-text"], "text/plain", ""),
    text(&["noopjson", "noop.json"], "application/json", "{}"),
    text(
        &["noopframe", "noop.html", "blank-html"],
        "text/html",
        "<!DOCTYPE html><html><head><title></title></head><body></body></html>",
    ),
    text(
        &["noopvast-2.0", "noop-vast2.xml"],
        "text/xml",
        "<VAST version=\"2.0\"></VAST>",
    ),
    text(
        &["noopvast-3.0", "noop-vast3.xml"],
        "text/xml",
        "<VAST version=\"3.0\"></VAST>",
    ),
    text(
        &["noopvast-4.0", "noop-vast4.xml"],
        "text/xml",
        "<VAST version=\"4.0\"></VAST>",
    ),
    picture(
        &["1x1.gif", "1x1-transparent.gif", "1x1-transparent-gif"],
        1,
        1,
    ),
    picture(
        &["2x2.png", "2x2-transparent.png", "2x2-transparent-png"],
        2,
        2,
    ),
    picture(
        &["3x2.png", "3x2-transparent.png", "3x2-transparent-png"],
        3,
        2,
    ),
    picture(
        &[
            "32x32.png",
            "32x32-transparent.png",
            "32x32-transparent-png",
        ],
        32,
        32,
    ),
    StandIn {
        names: &["noopmp3-0.1s", "noop-0.1s.mp3", "blank-mp3"],
        content_type: "audio/mpeg",
        body: Body::Silence,
    },
    StandIn {
        names: &["noopmp4-1s", "noop-1s.mp4", "blank-mp4"],
        content_type: "video/mp4",
        body: Body::Bytes(include_bytes!("blank.mp4")),
    },
    script(
        &["googletagmanager_gtm.js", "googletagmanager.com/gtm.js"],
        include_str!("stand_in/gtm.js"),
    ),
    script(
        &[
            "google-analytics_analytics.js",
            "google-analytics.com/analytics.js",
        ],
        include_str!("stand_in/analytics.js"),
    ),
    script(
        &["google-analytics_ga.js", "google-analytics.com/ga.js"],
        include_str!("stand_in/ga.js"),
    ),
    script(
        &["googletagservices_gpt.js", "googletagservices.com/gpt.js"],
        include_str!("stand_in/gpt.js"),
    ),
    script(
        &[
            "googlesyndication_adsbygoogle.js",
            "googlesyndication.com/adsbygoogle.js",
        ],
        include_str!("stand_in/adsbygoogle.js"),
    ),
    script(
        &["chartbeat.js", "static.chartbeat.com/chartbeat.js"],
        include_str!("stand_in/chartbeat.js"),
    ),
    script(
        &[
            "scorecardresearch_beacon.js",
            "scorecardresearch.com/beacon.js",
        ],
        "window.COMSCORE={purge:function(){window._comscore=[]},beacon:function(){}};\n",
    ),
    script(
        &["fingerprint2.js", "fingerprint.js"],
        include_str!("stand_in/fingerprint2.js"),
    ),
    script(
        &["fingerprint3.js"],
        "window.FingerprintJS={load:function(){return Promise.resolve({get:function(){\
         return Promise.resolve({visitorId:\"\",components:{}})}})}};\n",
    ),
];

/// The file rules call `name`.
pub fn find(name: &str) -> Option<&'static StandIn> {
    number(name).map(|i| &ALL[usize::from(i)])
}

pub(crate) fn number(name: &str) -> Option<u8> {
    let of = |s: &StandIn| s.names.contains(&name);
    ALL.iter().position(of).map(|i| i as u8)
}

pub(crate) fn by_number(number: u8) -> Option<&'static StandIn> {
    ALL.get(usize::from(number))
}

impl StandIn {
    pub fn bytes(&self) -> Vec<u8> {
        match self.body {
            Body::Bytes(bytes) => bytes.to_vec(),
            Body::Picture(width, height) => gif(width, height),
            Body::Silence => silence(),
        }
    }
}

/// One transparent pixel on a canvas so large.
fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend(width.to_le_bytes());
    out.extend(height.to_le_bytes());
    // Two colours; the first is the transparent one.
    out.extend([0x80, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff]);
    out.extend([0x21, 0xf9, 4, 1, 0, 0, 0, 0]);
    out.extend([0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 1, 0, 0x3b]);
    out
}

/// Frames of MPEG-1 layer III, 128 kbit/s, 44.1 kHz, mono: without side
/// information there is nothing to hear.
fn silence() -> Vec<u8> {
    const FRAME: usize = 417;
    let mut out = vec![0; FRAME * 4];
    for frame in out.chunks_exact_mut(FRAME) {
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0xc4]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_has_one_file() {
        let mut names: Vec<&str> = ALL.iter().flat_map(|s| s.names).copied().collect();
        let all = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), all);
        assert!(ALL.len() < usize::from(u8::MAX));
        assert_eq!(find("noop.js"), find("blank-js"));
        assert_eq!(find("unheard-of.js"), None);
        assert!(find("blank-mp4").unwrap().bytes().starts_with(&[0, 0, 0]));
    }
}
