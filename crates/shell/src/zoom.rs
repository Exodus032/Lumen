//! Page zoom levels (Chrome's steps) and the per-host zoom map: Ctrl+=/-/0
//! and Ctrl+wheel change the level of the active tab's host; hosts without
//! an entry use the default (`Settings::page_zoom`). Window-free and
//! unit-tested; the app applies the level of the active tab's host.

use std::collections::HashMap;

use lumen_common::Url;

/// Chrome's zoom levels, percent.
pub const LEVELS: [u16; 17] = [
    25, 33, 50, 67, 75, 80, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500,
];

/// How the zoom changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomStep {
    In,
    Out,
    /// Back to the default level.
    Reset,
}

/// The next level above (`up`) or below `current`; a level between two
/// steps (a custom default) moves to the neighbouring step. Stays at the
/// ends.
pub fn step(current: u16, up: bool) -> u16 {
    if up {
        LEVELS.into_iter().find(|&l| l > current).unwrap_or(current)
    } else {
        LEVELS
            .into_iter()
            .rev()
            .find(|&l| l < current)
            .unwrap_or(current)
    }
}

/// Per-host zoom levels (percent). The key is the URL's host, or its scheme
/// with the colon for host-less URLs (`about:`, `data:`, never a host), so
/// all such pages share one level.
#[derive(Clone, Debug, Default)]
pub struct ZoomMap {
    levels: HashMap<String, u16>,
}

fn key(url: &Url) -> &str {
    url.host_str()
        .filter(|h| !h.is_empty())
        .unwrap_or(&url.as_str()[..url.scheme().len() + 1])
}

impl ZoomMap {
    /// The level for `url`'s host, `default` without an entry.
    pub fn get(&self, url: &Url, default: u16) -> u16 {
        self.levels.get(key(url)).copied().unwrap_or(default)
    }

    /// Apply `step` to `url`'s host; returns the new level. A host back at
    /// the default loses its entry (so it follows later default changes).
    pub fn apply(&mut self, url: &Url, step_by: ZoomStep, default: u16) -> u16 {
        let level = match step_by {
            ZoomStep::In => step(self.get(url, default), true),
            ZoomStep::Out => step(self.get(url, default), false),
            ZoomStep::Reset => default,
        };
        if level == default {
            self.levels.remove(key(url));
        } else {
            self.levels.insert(key(url).to_owned(), level);
        }
        level
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn steps_follow_chromes_levels() {
        assert_eq!(step(100, true), 110);
        assert_eq!(step(100, false), 90);
        assert_eq!(step(33, false), 25);
        assert_eq!(step(25, false), 25, "stays at the minimum");
        assert_eq!(step(500, true), 500, "stays at the maximum");
        // A custom default between steps moves to the neighbours.
        assert_eq!(step(105, true), 110);
        assert_eq!(step(105, false), 100);
        let mut l = 25;
        let mut seen = vec![l];
        while step(l, true) != l {
            l = step(l, true);
            seen.push(l);
        }
        assert_eq!(seen, LEVELS);
    }

    #[test]
    fn levels_are_per_host_with_the_default_elsewhere() {
        let mut map = ZoomMap::default();
        let a = url("https://a.test/x");
        let a2 = url("https://a.test/other?q=1");
        let b = url("https://b.test/");
        assert_eq!(map.apply(&a, ZoomStep::In, 100), 110);
        assert_eq!(map.apply(&a2, ZoomStep::In, 100), 125, "same host");
        assert_eq!(map.get(&a, 100), 125);
        assert_eq!(map.get(&b, 100), 100);
        assert_eq!(map.get(&b, 150), 150, "unzoomed hosts follow the default");
        assert_eq!(map.apply(&b, ZoomStep::Out, 100), 90);
        assert_eq!(map.apply(&a, ZoomStep::Reset, 100), 100);
        assert_eq!(map.get(&a, 125), 125, "reset removes the entry");
        assert_eq!(map.apply(&b, ZoomStep::In, 100), 100);
        assert!(map.levels.is_empty());
        // Host-less pages share their scheme's level.
        map.apply(&url("about:newtab"), ZoomStep::In, 100);
        assert_eq!(map.get(&url("about:settings"), 100), 110);
        assert_eq!(map.get(&url("https://about/"), 100), 100);
    }
}
