//! Browser discovery and extraction.
//!
//! Profiles are located under the standard Windows locations for the
//! Chromium family (`User Data/<profile>`) and the Mozilla family
//! (`%APPDATA%\<vendor>\Profiles\<profile>`, names from `profiles.ini`).
//! Firefox's newer `cookies.sqlite` lives beside `places.sqlite` in the
//! profile; Chromium moved cookies to `Network/Cookies`.
//!
//! Every database is read through the read-only [`Db`] reader, so nothing is
//! copied and nothing is written to the other browser's directory.

use std::path::{Path, PathBuf};

use lumen_common::net::SameSite;
use lumen_common::{Error, Result};

use crate::json::{self, Json};
use crate::sqlite::Db;

/// A browser that can be imported from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    /// Stable id used in `about:settings` links (`chrome`, `firefox`, …).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    pub family: Family,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Firefox,
}

/// One profile directory of one browser.
#[derive(Clone, Debug)]
pub struct Profile {
    pub browser: Browser,
    /// Shown to the user ("Your Chrome", "default-release").
    pub label: String,
    pub dir: PathBuf,
}

/// The browsers the importer knows about, in preferred order.
pub const BROWSERS: [Browser; 8] = [
    Browser {
        id: "chrome",
        name: "Google Chrome",
        family: Family::Chromium,
    },
    Browser {
        id: "edge",
        name: "Microsoft Edge",
        family: Family::Chromium,
    },
    Browser {
        id: "brave",
        name: "Brave",
        family: Family::Chromium,
    },
    Browser {
        id: "vivaldi",
        name: "Vivaldi",
        family: Family::Chromium,
    },
    Browser {
        id: "opera",
        name: "Opera",
        family: Family::Chromium,
    },
    Browser {
        id: "chromium",
        name: "Chromium",
        family: Family::Chromium,
    },
    Browser {
        id: "firefox",
        name: "Firefox",
        family: Family::Firefox,
    },
    Browser {
        id: "librewolf",
        name: "LibreWolf",
        family: Family::Firefox,
    },
];

impl Browser {
    pub fn by_id(id: &str) -> Option<Browser> {
        BROWSERS.iter().find(|b| b.id == id).cloned()
    }

    fn user_data(&self) -> Option<PathBuf> {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
        let roaming = std::env::var_os("APPDATA").map(PathBuf::from);
        // Chromium family: the profile root is `<vendor dir>/User Data`.
        // Opera puts profiles directly in "Opera Stable" (no User Data).
        Some(match self.id {
            "chrome" => local.join("Google/Chrome/User Data"),
            "edge" => local.join("Microsoft/Edge/User Data"),
            "brave" => local.join("BraveSoftware/Brave-Browser/User Data"),
            "vivaldi" => local.join("Vivaldi/User Data"),
            "chromium" => local.join("Chromium/User Data"),
            "opera" => roaming?.join("Opera Software/Opera Stable"),
            _ => return None,
        })
    }

    fn mozilla_root(&self) -> Option<PathBuf> {
        let roaming = std::env::var_os("APPDATA").map(PathBuf::from)?;
        Some(match self.id {
            "firefox" => roaming.join("Mozilla/Firefox"),
            "librewolf" => roaming.join("librewolf"),
            _ => return None,
        })
    }
}

/// Detect installed profiles of every known browser.
pub fn detect() -> Vec<Profile> {
    let mut out = Vec::new();
    for browser in BROWSERS {
        match browser.family {
            Family::Chromium => out.extend(chromium_profiles(&browser)),
            Family::Firefox => out.extend(firefox_profiles(&browser)),
        }
    }
    out
}

/// Detect profiles of one browser id.
pub fn detect_browser(id: &str) -> Vec<Profile> {
    Browser::by_id(id).map_or_else(Vec::new, |b| match b.family {
        Family::Chromium => chromium_profiles(&b),
        Family::Firefox => firefox_profiles(&b),
    })
}

fn chromium_profiles(browser: &Browser) -> Vec<Profile> {
    let Some(root) = browser.user_data() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    if !root.is_dir() {
        return Vec::new();
    }
    let names = profile_labels(&root);
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // Profile dirs are "Default" / "Profile N".
        if name != "Default" && !name.starts_with("Profile ") {
            continue;
        }
        if !dir.join("Bookmarks").exists()
            && !dir.join("History").exists()
            && !dir.join("Network/Cookies").exists()
        {
            continue;
        }
        let label = names
            .iter()
            .find(|(d, _)| d == &name)
            .map(|(_, l)| l.clone())
            .unwrap_or(name);
        out.push(Profile {
            browser: browser.clone(),
            label,
            dir,
        });
    }
    distinct(&mut out);
    out
}

/// Profiles of the same name get that of their folder, too: a profile is
/// chosen by its label.
fn distinct(profiles: &mut [Profile]) {
    let labels: Vec<String> = profiles.iter().map(|p| p.label.clone()).collect();
    for p in profiles {
        if labels.iter().filter(|l| **l == p.label).count() > 1
            && let Some(folder) = p.dir.file_name()
        {
            p.label = format!("{} ({})", p.label, folder.to_string_lossy());
        }
    }
}

/// Profile directory → user-chosen name, from `Local State`.
fn profile_labels(root: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(root.join("Local State")) else {
        return Vec::new();
    };
    let Ok(json) = json::parse(&text) else {
        return Vec::new();
    };
    json.get("profile")
        .and_then(|p| p.get("info_cache"))
        .map(|cache| match cache {
            Json::Object(pairs) => pairs
                .iter()
                .filter_map(|(dir, info)| {
                    let name = info.get("name")?.as_str()?.to_owned();
                    Some((dir.clone(), name))
                })
                .collect(),
            _ => Vec::new(),
        })
        .unwrap_or_default()
}

fn firefox_profiles(browser: &Browser) -> Vec<Profile> {
    let Some(root) = browser.mozilla_root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Ok(text) = std::fs::read_to_string(root.join("profiles.ini")) {
        let mut label: Option<String> = None;
        let mut path: Option<String> = None;
        for line in text.lines().chain(std::iter::once("[end]")) {
            let line = line.trim();
            if line.starts_with('[') {
                if let (Some(l), Some(p)) = (label.take(), path.take())
                    && let Some(profile) = firefox_profile(browser, &root, &l, &p)
                {
                    out.push(profile);
                }
                continue;
            }
            if let Some(v) = line.strip_prefix("Name=") {
                label = Some(v.to_owned());
            } else if let Some(v) = line.strip_prefix("Path=") {
                path = Some(v.to_owned());
            }
        }
    }
    // Installs that never wrote profiles.ini.
    if out.is_empty()
        && let Ok(entries) = std::fs::read_dir(root.join("Profiles"))
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.path().is_dir()
                && let Some(p) = firefox_profile(browser, &root, &name, &format!("Profiles/{name}"))
            {
                out.push(p);
            }
        }
    }
    distinct(&mut out);
    out
}

fn firefox_profile(browser: &Browser, root: &Path, label: &str, rel: &str) -> Option<Profile> {
    let dir = root.join(rel);
    dir.join("places.sqlite").exists().then(|| Profile {
        browser: browser.clone(),
        label: label.to_owned(),
        dir,
    })
}

/// How much of a profile to import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bookmarks,
    History,
    Cookies,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "bookmarks" => Kind::Bookmarks,
            "history" => Kind::History,
            "cookies" => Kind::Cookies,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Bookmarks => "bookmarks",
            Kind::History => "history",
            Kind::Cookies => "cookies",
        }
    }
}

/// One bookmark row.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    /// Folder path, outermost first, without the root folder name.
    pub folder: Vec<String>,
    pub title: String,
    pub url: String,
}

/// One history row.
#[derive(Clone, Debug, PartialEq)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub visits: u32,
    /// Unix seconds.
    pub last_visit: u64,
}

/// One cookie row.
#[derive(Clone, Debug, PartialEq)]
pub struct Cookie {
    pub host: String,
    pub path: String,
    pub name: String,
    pub value: String,
    /// Unix seconds; `None` = session cookie.
    pub expires: Option<u64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
}

/// What a profile import produced.
#[derive(Debug, Default)]
pub struct Extracted {
    pub bookmarks: Vec<Bookmark>,
    pub visits: Vec<Visit>,
    pub cookies: Vec<Cookie>,
    /// Human-readable notes (skipped counts).
    pub notes: Vec<String>,
    /// The kinds that failed, with the reason; the others are complete.
    pub errors: Vec<(Kind, Error)>,
}

/// Import `kinds` from `profile`.
pub fn extract(profile: &Profile, kinds: &[Kind]) -> Extracted {
    let mut out = Extracted::default();
    for &kind in kinds {
        let result = match (kind, profile.browser.family) {
            (Kind::Bookmarks, _) => extract_bookmarks(profile, &mut out),
            (Kind::History, _) => extract_history(profile, &mut out),
            (Kind::Cookies, Family::Chromium) => extract_chromium_cookies(profile, &mut out),
            (Kind::Cookies, Family::Firefox) => extract_firefox_cookies(profile, &mut out),
        };
        if let Err(e) = result {
            out.errors.push((kind, e));
        }
    }
    out
}

fn extract_bookmarks(profile: &Profile, out: &mut Extracted) -> Result<()> {
    match profile.browser.family {
        Family::Chromium => {
            let path = profile.dir.join("Bookmarks");
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.is_empty() {
                return Ok(());
            }
            let json = json::parse(&text)?;
            let mut roots = Vec::new();
            if let Some(root) = json.get("roots") {
                for key in ["bookmark_bar", "other", "synced"] {
                    if let Some(node) = root.get(key) {
                        roots.push((root_folder_name(key), node));
                    }
                }
            }
            for (name, node) in roots {
                walk_chromium(node, vec![name], out);
            }
            Ok(())
        }
        Family::Firefox => {
            let Some(mut db) = open_db(&profile.dir, "places.sqlite")? else {
                return Ok(());
            };
            // Places are collected first (only bookmarked ones), then the
            // folder chain of each bookmark resolves from a map.
            let mut folders = std::collections::HashMap::new();
            db.scan(
                "moz_bookmarks",
                &["id", "parent", "title", "type", "guid"],
                |row| {
                    let Some(id) = row[0].as_i64() else {
                        return true;
                    };
                    if row[3].as_i64() == Some(2) {
                        folders.insert(
                            id,
                            (
                                row[1].as_i64().unwrap_or(0),
                                // (The roots have names for programs.)
                                match row[4].as_str() {
                                    Some("toolbar_____") => "Bookmarks bar",
                                    Some("menu________") => "Bookmarks menu",
                                    Some("unfiled_____") => "Other bookmarks",
                                    Some("mobile______") => "Mobile bookmarks",
                                    Some("root________") => "",
                                    _ => row[2].as_str().unwrap_or(""),
                                }
                                .to_owned(),
                            ),
                        );
                    }
                    true
                },
            )?;
            let mut titles = std::collections::HashMap::new();
            db.scan("moz_bookmarks", &["fk", "title", "parent"], |row| {
                if let Some(fk) = row[0].as_i64() {
                    titles.insert(
                        fk,
                        (
                            row[1].as_str().unwrap_or("").to_owned(),
                            row[2].as_i64().unwrap_or(0),
                        ),
                    );
                }
                true
            })?;
            db.scan("moz_places", &["id", "url"], |row| {
                let (Some(id), Some(url)) = (row[0].as_i64(), row[1].as_str()) else {
                    return true;
                };
                let Some((title, parent)) = titles.get(&id) else {
                    return true;
                };
                if !http_url(url) {
                    return true;
                }
                let mut folder = Vec::new();
                let mut cursor = *parent;
                for _ in 0..64 {
                    let Some((up, name)) = folders.get(&cursor) else {
                        break;
                    };
                    if !name.is_empty() {
                        folder.push(name.clone());
                    }
                    cursor = *up;
                }
                folder.reverse();
                out.bookmarks.push(Bookmark {
                    folder,
                    title: if title.is_empty() {
                        url.to_owned()
                    } else {
                        title.clone()
                    },
                    url: url.to_owned(),
                });
                true
            })?;
            Ok(())
        }
    }
}

fn root_folder_name(key: &str) -> String {
    match key {
        "bookmark_bar" => "Bookmarks bar",
        "other" => "Other bookmarks",
        _ => "Mobile bookmarks",
    }
    .to_owned()
}

fn walk_chromium(node: &Json, folder: Vec<String>, out: &mut Extracted) {
    for child in node.get("children").map_or(&[][..], Json::as_array) {
        match child.get("type").and_then(Json::as_str) {
            Some("url") => {
                if let (Some(url), title) = (
                    child.get("url").and_then(Json::as_str),
                    child.get("name").and_then(Json::as_str).unwrap_or(""),
                ) && http_url(url)
                {
                    out.bookmarks.push(Bookmark {
                        folder: folder.clone(),
                        title: if title.is_empty() {
                            url.to_owned()
                        } else {
                            title.to_owned()
                        },
                        url: url.to_owned(),
                    });
                }
            }
            Some("folder") => {
                let name = child.get("name").and_then(Json::as_str).unwrap_or("");
                let mut sub = folder.clone();
                if !name.is_empty() {
                    sub.push(name.to_owned());
                }
                walk_chromium(child, sub, out);
            }
            _ => {}
        }
    }
}

/// Chromium times count microseconds from 1601-01-01; Firefox from the epoch.
const CHROMIUM_EPOCH_OFFSET: u64 = 11_644_473_600;

fn extract_history(profile: &Profile, out: &mut Extracted) -> Result<()> {
    match profile.browser.family {
        Family::Chromium => {
            let Some(mut db) = open_db(&profile.dir, "History")? else {
                return Ok(());
            };
            db.scan(
                "urls",
                &["url", "title", "visit_count", "last_visit_time"],
                |row| {
                    let (Some(url), visits, last) =
                        (row[0].as_str(), row[2].as_i64(), row[3].as_i64())
                    else {
                        return true;
                    };
                    if !http_url(url) {
                        return true;
                    }
                    out.visits.push(Visit {
                        url: url.to_owned(),
                        title: row[1].as_str().unwrap_or("").to_owned(),
                        visits: visits.unwrap_or(1).clamp(1, u32::MAX as i64) as u32,
                        last_visit: chromium_time(last.unwrap_or(0)),
                    });
                    true
                },
            )?;
            Ok(())
        }
        Family::Firefox => {
            let Some(mut db) = open_db(&profile.dir, "places.sqlite")? else {
                return Ok(());
            };
            db.scan(
                "moz_places",
                &["url", "title", "visit_count", "last_visit_date"],
                |row| {
                    let (Some(url), visits, last) =
                        (row[0].as_str(), row[2].as_i64(), row[3].as_i64())
                    else {
                        return true;
                    };
                    if !http_url(url) {
                        return true;
                    }
                    out.visits.push(Visit {
                        url: url.to_owned(),
                        title: row[1].as_str().unwrap_or("").to_owned(),
                        visits: visits.unwrap_or(1).clamp(1, u32::MAX as i64) as u32,
                        last_visit: firefox_time(last.unwrap_or(0)),
                    });
                    true
                },
            )?;
            Ok(())
        }
    }
}

fn chromium_time(us: i64) -> u64 {
    u64::try_from(us)
        .map_or(0, |us| us / 1_000_000)
        .saturating_sub(CHROMIUM_EPOCH_OFFSET)
}

fn firefox_time(us: i64) -> u64 {
    u64::try_from(us).map_or(0, |us| us / 1_000_000)
}

/// `moz_cookies.expiry` is in seconds in older Firefox versions and in
/// milliseconds in newer ones: such a number of seconds would be past the
/// year 5000.
fn firefox_cookie_time(expiry: i64) -> u64 {
    let expiry = u64::try_from(expiry).unwrap_or(0);
    if expiry > 100_000_000_000 {
        expiry / 1_000
    } else {
        expiry
    }
}

fn extract_chromium_cookies(profile: &Profile, out: &mut Extracted) -> Result<()> {
    let path = profile.dir.join("Network/Cookies");
    let path = if path.exists() {
        path
    } else {
        profile.dir.join("Cookies")
    };
    if !path.exists() {
        return Ok(());
    }
    let key = match chromium_key(&profile.dir) {
        Ok(key) => key,
        Err(note) => {
            out.notes.push(note);
            return Ok(());
        }
    };
    let mut db = Db::open(&path)?;
    // From version 24 on, values begin with a hash of their host.
    let mut version = 0;
    db.scan("meta", &["key", "value"], |row| {
        let here = row[0].as_str() == Some("version");
        if here {
            let text = row[1].as_str().and_then(|v| v.parse().ok());
            version = text.or(row[1].as_i64()).unwrap_or(0);
        }
        !here
    })?;
    let hashed = version >= 24;
    let mut skipped = 0usize;
    db.scan(
        "cookies",
        &[
            "host_key",
            "path",
            "name",
            "value",
            "encrypted_value",
            "expires_utc",
            "is_secure",
            "is_httponly",
            "samesite",
        ],
        |row| {
            let (Some(host), Some(name)) = (row[0].as_str(), row[2].as_str()) else {
                return true;
            };
            let value = row[3].as_str().unwrap_or("");
            let sealed = row[4].as_bytes().unwrap_or(&[]);
            let value = if !value.is_empty() {
                value.to_owned()
            } else if let Some(plain) = decrypt_value(&key, sealed, hashed) {
                plain
            } else {
                skipped += 1;
                return true;
            };
            out.cookies.push(Cookie {
                host: host.to_owned(),
                path: row[1].as_str().unwrap_or("/").to_owned(),
                name: name.to_owned(),
                value,
                // (0: a session cookie. Negative times are long over.)
                expires: row[5].as_i64().filter(|t| *t != 0).map(chromium_time),
                secure: row[6].as_i64() == Some(1),
                http_only: row[7].as_i64() == Some(1),
                same_site: same_site(row[8].as_i64()),
            });
            true
        },
    )?;
    if skipped > 0 {
        out.notes.push(format!(
            "{skipped} cookies use app-bound encryption (Chrome 127+); sign in again or use Firefox"
        ));
    }
    Ok(())
}

/// `cookies.samesite` and `moz_cookies.sameSite` use the same numbers;
/// anything else (Chromium -1, Firefox 256) is no attribute.
fn same_site(value: Option<i64>) -> SameSite {
    match value {
        Some(0) => SameSite::None,
        Some(1) => SameSite::Lax,
        Some(2) => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

fn extract_firefox_cookies(profile: &Profile, out: &mut Extracted) -> Result<()> {
    let Some(mut db) = open_db(&profile.dir, "cookies.sqlite")? else {
        return Ok(());
    };
    db.scan(
        "moz_cookies",
        &[
            "host",
            "path",
            "name",
            "value",
            "expiry",
            "isSecure",
            "isHttpOnly",
            "sameSite",
        ],
        |row| {
            let (Some(host), Some(name)) = (row[0].as_str(), row[2].as_str()) else {
                return true;
            };
            out.cookies.push(Cookie {
                host: host.to_owned(),
                path: row[1].as_str().unwrap_or("/").to_owned(),
                name: name.to_owned(),
                value: row[3].as_str().unwrap_or("").to_owned(),
                expires: row[4].as_i64().map(firefox_cookie_time),
                secure: row[5].as_i64() == Some(1),
                http_only: row[6].as_i64() == Some(1),
                same_site: same_site(row[7].as_i64()),
            });
            true
        },
    )?;
    Ok(())
}

/// Decrypt a Chromium cookie value (`v10`: sealed, `v20`: skipped).
/// `hashed`: the SHA-256 of its host is in front of it.
fn decrypt_value(key: &[u8], sealed: &[u8], hashed: bool) -> Option<String> {
    let body = sealed.strip_prefix(b"v10")?;
    let mut plain = crate::crypto::aes_gcm_open(key, body).ok()?;
    if hashed {
        plain = plain.get(32..)?.to_vec();
    }
    String::from_utf8(plain).ok()
}

/// The AES key from `Local State` (`os_crypt.encrypted_key`, DPAPI-wrapped).
fn chromium_key(profile_dir: &Path) -> std::result::Result<Vec<u8>, String> {
    let root = profile_dir.parent().ok_or("no profile root")?;
    let text = std::fs::read_to_string(root.join("Local State"))
        .map_err(|_| "Local State unreadable".to_owned())?;
    let json = json::parse(&text).map_err(|e| e.to_string())?;
    let encoded = json
        .get("os_crypt")
        .and_then(|c| c.get("encrypted_key"))
        .and_then(Json::as_str)
        .ok_or("no encrypted_key")?;
    let mut blob = Vec::new();
    base64_into(encoded, &mut blob);
    let blob = blob.strip_prefix(b"DPAPI").ok_or("not a DPAPI blob")?;
    #[cfg(windows)]
    let key = crate::dpapi::unprotect(blob).ok_or("DPAPI refused the key")?;
    #[cfg(not(windows))]
    let key = blob.to_vec();
    if key.len() != 32 && key.len() != 16 {
        return Err("unexpected key length".into());
    }
    Ok(key)
}

fn base64_into(text: &str, out: &mut Vec<u8>) {
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in text.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
}

/// `None`: the profile has no such file (nothing was ever kept in it).
fn open_db(dir: &Path, name: &str) -> Result<Option<Db>> {
    let path = dir.join(name);
    path.exists().then(|| Db::open(&path)).transpose()
}

fn http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}
