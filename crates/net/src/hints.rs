//! Origins that asked for the user's colour scheme (`Accept-CH:
//! Sec-CH-Prefers-Color-Scheme`, User Preference Media Features Client Hints):
//! the documents of tabs say it from then on. google.com is dark only for those
//! that do.

use std::collections::BTreeSet;
use std::path::PathBuf;

use lumen_common::Url;

use crate::hsts::write_file;

pub(crate) const COLOR_SCHEME: &str = "sec-ch-prefers-color-scheme";

/// Origins remembered.
const MAX_ORIGINS: usize = 500;

#[derive(Debug, Default)]
pub(crate) struct Hints {
    origins: BTreeSet<String>,
    path: Option<PathBuf>,
}

impl Hints {
    /// The origins written down at `path`.
    pub fn load(path: PathBuf) -> Hints {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        Hints {
            origins: text.lines().take(MAX_ORIGINS).map(str::to_owned).collect(),
            path: Some(path),
        }
    }

    fn save(&self) {
        if let Some(path) = &self.path {
            let mut text = String::new();
            for origin in &self.origins {
                text.push_str(origin);
                text.push('\n');
            }
            write_file(path, &text);
        }
    }

    /// Whether the origin of `url` asked.
    pub fn asked(&self, url: &Url) -> bool {
        !self.origins.is_empty() && self.origins.contains(&url.origin().ascii_serialization())
    }

    /// `accept` is the `Accept-CH` of an answer of `url`: what the origin
    /// asks for from now on. Returns whether it asks for the scheme for the
    /// first time.
    pub fn learn(&mut self, url: &Url, accept: &str) -> bool {
        let origin = url.origin().ascii_serialization();
        let asks = accept
            .split(',')
            .any(|hint| hint.trim().eq_ignore_ascii_case(COLOR_SCHEME));
        let changed = if !asks {
            self.origins.remove(&origin)
        } else if self.origins.len() < MAX_ORIGINS {
            self.origins.insert(origin)
        } else {
            false
        };
        if changed {
            self.save();
        }
        changed && asks
    }

    pub fn clear(&mut self) {
        self.origins.clear();
        self.save();
    }
}
