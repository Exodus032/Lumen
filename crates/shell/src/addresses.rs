//! Saved addresses (Chrome's address profiles): names, postal addresses,
//! email addresses and phone numbers the user submitted in forms, offered
//! in fields of the same kind on any site. One file per profile,
//! `%APPDATA%\Lumen\addresses.tsv`: a line `a\t<hex DPAPI blob>\tlast_used`
//! per address, the blob being escaped `token\tvalue` lines encrypted for
//! the Windows user, like saved passwords. Payment cards are never saved.
//! Incognito windows offer the saved addresses but save none.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lumen_common::address::{Address, AddressField};

use crate::autofill::{decrypt, encrypt, escape, lock, lower, unescape, write_atomic};

/// Addresses kept at most; the least recently used go first.
const MAX_ADDRESSES: usize = 50;

struct Saved {
    address: Address,
    last_used: u64,
}

/// The saved addresses of a profile.
pub struct AddressStore {
    saved: Mutex<Vec<Saved>>,
    /// `None`: memory only (tests).
    path: Option<PathBuf>,
}

impl std::fmt::Debug for AddressStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressStore")
            .field("saved", &lock(&self.saved).len())
            .finish_non_exhaustive()
    }
}

/// Values compared without case, spaces and punctuation.
fn key(value: &str) -> String {
    lower(value)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Whether `new` describes the address `old` (every field both know is the
/// same, and they share at least two).
fn same(old: &Address, new: &Address) -> bool {
    let mut shared = 0;
    for (field, value) in new.iter() {
        if let Some(known) = old.get(field) {
            if key(&known) != key(value) {
                return false;
            }
            shared += 1;
        }
    }
    shared >= 2
}

/// Names an address in the settings page's links without showing it.
pub fn id(address: &Address) -> String {
    let mut h = DefaultHasher::new();
    for (field, value) in address.iter() {
        (field.token(), value).hash(&mut h);
    }
    format!("{:016x}", h.finish())
}

/// One line about an address: up to `parts` of its values, `except` left
/// out.
pub fn summary(address: &Address, except: Option<&str>, parts: usize) -> String {
    use AddressField as F;
    let mut shown: Vec<String> = Vec::new();
    for field in [
        F::FullName,
        F::Line1,
        F::City,
        F::PostalCode,
        F::Email,
        F::Tel,
        F::Organization,
    ] {
        if let Some(v) = address.get(field)
            && Some(v.as_str()) != except
            && !shown.contains(&v)
        {
            shown.push(v);
        }
    }
    shown.truncate(parts);
    shown.join(", ")
}

impl AddressStore {
    /// `%APPDATA%\Lumen\addresses.tsv`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("addresses.tsv"))
    }

    /// Load `path`; what does not decrypt is skipped.
    pub fn load(path: Option<PathBuf>) -> AddressStore {
        let mut saved = Vec::new();
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let mut f = line.split('\t');
                let (Some("a"), Some(blob), Some(used)) = (f.next(), f.next(), f.next()) else {
                    continue;
                };
                let Some(plain) = decrypt(blob) else { continue };
                let mut address = Address::default();
                for (token, value) in plain.lines().filter_map(|l| l.split_once('\t')) {
                    if let Some(field) = AddressField::from_token(token) {
                        address.add(field, unescape(value));
                    }
                }
                if !address.is_empty() {
                    saved.push(Saved {
                        address,
                        last_used: used.parse().unwrap_or(0),
                    });
                }
            }
        }
        AddressStore {
            saved: Mutex::new(saved),
            path,
        }
    }

    /// Remember a submitted address: it updates the saved one it
    /// describes, else it is a new one.
    pub fn record(&self, address: &Address, now: u64) {
        if address.is_empty() {
            return;
        }
        let mut saved = lock(&self.saved);
        match saved.iter_mut().find(|s| same(&s.address, address)) {
            Some(s) => {
                for (field, value) in address.iter() {
                    if s.address.get(field).is_none() {
                        s.address.add(field, value.to_owned());
                    }
                }
                s.last_used = now;
            }
            None => saved.push(Saved {
                address: address.clone(),
                last_used: now,
            }),
        }
        saved.sort_by_key(|s| std::cmp::Reverse(s.last_used));
        saved.truncate(MAX_ADDRESSES);
        self.write(&saved);
    }

    /// Addresses with a value for `field` starting with `prefix`
    /// (case-insensitive), most recently used first.
    pub fn suggestions(&self, field: AddressField, prefix: &str) -> Vec<(String, Address)> {
        let prefix = lower(prefix);
        lock(&self.saved)
            .iter()
            .filter_map(|s| Some((s.address.get(field)?, s.address.clone())))
            .filter(|(v, _)| lower(v).starts_with(&prefix))
            .collect()
    }

    /// Every saved address, most recently used first.
    pub fn all(&self) -> Vec<Address> {
        lock(&self.saved)
            .iter()
            .map(|s| s.address.clone())
            .collect()
    }

    /// The address was filled in: it becomes the most recent one.
    pub fn touch(&self, address: &Address, now: u64) {
        let mut saved = lock(&self.saved);
        if let Some(s) = saved.iter_mut().find(|s| s.address == *address) {
            s.last_used = now;
            saved.sort_by_key(|s| std::cmp::Reverse(s.last_used));
            self.write(&saved);
        }
    }

    /// Forget the address called `id` ([`id`]).
    pub fn remove(&self, name: &str) -> bool {
        let mut saved = lock(&self.saved);
        let before = saved.len();
        saved.retain(|s| id(&s.address) != name);
        let removed = saved.len() != before;
        if removed {
            self.write(&saved);
        }
        removed
    }

    pub fn clear(&self) {
        let mut saved = lock(&self.saved);
        saved.clear();
        self.write(&saved);
    }

    fn write(&self, saved: &[Saved]) {
        let Some(path) = &self.path else { return };
        let mut text = String::new();
        for s in saved {
            let plain: String = s
                .address
                .iter()
                .map(|(f, v)| format!("{}\t{}\n", f.token(), escape(v)))
                .collect();
            // Without an encrypted copy nothing of it is written.
            if let Some(blob) = encrypt(&plain) {
                text.push_str(&format!("a\t{blob}\t{}\n", s.last_used));
            }
        }
        write_atomic(path, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(values: &[(&str, &str)]) -> Address {
        let mut a = Address::default();
        for (token, value) in values {
            a.add(AddressField::from_token(token).unwrap(), (*value).into());
        }
        a
    }

    #[cfg(windows)]
    #[test]
    fn addresses_are_encrypted_merged_and_removable() {
        let dir = std::env::temp_dir().join(format!("lumen-addresses-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("addresses.tsv");
        let _ = std::fs::remove_file(&path);
        let store = AddressStore::load(Some(path.clone()));
        store.record(
            &address(&[
                ("name", "Ada Lovelace"),
                ("street-address", "12 Dock St\nFlat 3"),
                ("address-level2", "London"),
            ]),
            1,
        );
        // The same person with an email address: one entry, completed.
        store.record(
            &address(&[
                ("name", "ada lovelace"),
                ("address-level2", "London"),
                ("email", "ada@example.org"),
            ]),
            2,
        );
        // Somebody else.
        store.record(
            &address(&[
                ("name", "Alan Turing"),
                ("address-level2", "London"),
                ("email", "alan@example.org"),
            ]),
            3,
        );
        let file = std::fs::read_to_string(&path).unwrap();
        assert_eq!(file.lines().count(), 2);
        for secret in ["Ada", "Dock", "London", "example"] {
            assert!(!file.contains(secret), "{secret} is readable on disk");
        }
        let store = AddressStore::load(Some(path));
        let found = store.suggestions(AddressField::FullName, "a");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "Alan Turing", "most recent first");
        let ada = &store.suggestions(AddressField::Email, "ADA")[0].1;
        assert_eq!(ada.get(AddressField::Line2).as_deref(), Some("Flat 3"));
        assert_eq!(
            summary(ada, Some("ada@example.org"), 2),
            "Ada Lovelace, 12 Dock St"
        );
        assert!(store.remove(&id(ada)));
        assert!(!store.remove(&id(ada)), "a repeated link removes nothing");
        assert_eq!(store.all().len(), 1);
        store.clear();
        assert!(store.all().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
