//! Saved addresses (Chrome's address profiles): names, postal addresses,
//! email addresses and phone numbers the user submitted in forms, offered
//! in fields of the same kind on any site. One file per profile,
//! `%APPDATA%\Lumen\addresses.tsv`: a line `a\t<hex DPAPI blob>\tlast_used`
//! per address, the blob being escaped `token\tvalue` lines encrypted for
//! the Windows user, like saved passwords; `n\torigin` per "Never" site and
//! `d\torigin\tcount` per site whose offers were declined. Payment cards are
//! never saved. Incognito windows offer the saved addresses but save none.
//!
//! Nothing is saved without the user's yes: [`AddressStore::offer`] says
//! whether a submitted address is worth the question.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lumen_common::address::{Address, AddressField};

use crate::autofill::{decrypt, encrypt, escape, lock, lower, unescape, write_atomic};

/// Addresses kept at most; the least recently used go first.
const MAX_ADDRESSES: usize = 50;

/// After so many "No thanks" a site's addresses are not asked about any more
/// (Chrome's strikes).
const MAX_DECLINED: u32 = 3;

/// What a submitted address means for the store.
#[derive(Clone, Debug, PartialEq)]
pub enum AddressOffer {
    /// Known, incomplete or invalid, or the site is not to be asked about.
    Nothing,
    /// "Save address?"
    Save(Address),
    /// "Update address?": `saved` becomes `address`.
    Update { address: Address, saved: Address },
}

struct Saved {
    address: Address,
    last_used: u64,
}

#[derive(Default)]
struct Inner {
    saved: Vec<Saved>,
    never: Vec<String>,
    /// Sites and how often their offers were declined.
    declined: Vec<(String, u32)>,
}

/// The saved addresses of a profile.
pub struct AddressStore {
    inner: Mutex<Inner>,
    /// `None`: memory only (tests).
    path: Option<PathBuf>,
}

impl std::fmt::Debug for AddressStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddressStore")
            .field("saved", &lock(&self.inner).saved.len())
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

/// What keeps `address` from being saved: a place needs a street, a city and
/// a postal code or region, and what is there must be able to be right.
pub fn problem(address: &Address) -> Option<&'static str> {
    use AddressField as F;
    let get = |f| address.get(f).unwrap_or_default();
    let letters = |s: &str| s.chars().any(char::is_alphabetic);
    if !letters(&get(F::Line1)) {
        return Some("Enter a street address");
    }
    if !letters(&get(F::City)) {
        return Some("Enter a city");
    }
    let (region, code) = (get(F::Region), get(F::PostalCode));
    if region.is_empty() && code.is_empty() {
        return Some("Enter a postal code");
    }
    let postal = |c: char| c.is_alphanumeric() || matches!(c, ' ' | '-');
    let digit = code.chars().any(|c| c.is_ascii_digit());
    if !code.is_empty() && !(digit && code.chars().count() <= 12 && code.chars().all(postal)) {
        return Some("Check the postal code");
    }
    let email = get(F::Email);
    if !email.is_empty() && !is_email(&email) {
        return Some("Check the email address");
    }
    let phone = get(F::Tel);
    (!phone.is_empty() && !is_phone(&phone)).then_some("Check the phone number")
}

fn is_email(s: &str) -> bool {
    s.split_once('@').is_some_and(|(user, host)| {
        !user.is_empty()
            && !s.contains(char::is_whitespace)
            && !host.contains('@')
            && host.split('.').count() >= 2
            && host.split('.').all(|label| !label.is_empty())
    })
}

fn is_phone(s: &str) -> bool {
    let digits = s.chars().filter(char::is_ascii_digit).count();
    let allowed = |c: char| c.is_ascii_digit() || " +-().,/#x".contains(c);
    (5..=20).contains(&digits) && s.chars().all(allowed)
}

/// `new` against the saved address `old`, both with split streets.
fn compare(old: &Address, new: &Address) -> AddressOffer {
    use AddressField as F;
    let equal = |f| match (old.get(f), new.get(f)) {
        (Some(a), Some(b)) => Some(key(&a) == key(&b)),
        _ => None,
    };
    let differs = |f| equal(f) == Some(false);
    // Somebody else, or the same person at another place, is a new address.
    let place = equal(F::Line1) == Some(true) && (!differs(F::City) || !differs(F::PostalCode));
    if differs(F::FullName) || !place {
        return AddressOffer::Save(new.clone());
    }
    let news: Vec<F> = new
        .iter()
        .map(|(f, _)| f)
        .filter(|&f| equal(f) != Some(true))
        .collect();
    if news.is_empty() {
        return AddressOffer::Nothing;
    }
    let mut address = old.clone();
    for f in news {
        address.replace(f, &new.get(f).unwrap_or_default());
    }
    AddressOffer::Update {
        address,
        saved: old.clone(),
    }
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
        let mut inner = Inner::default();
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                let (blob, used) = match f.as_slice() {
                    ["a", blob, used, ..] => (*blob, *used),
                    ["n", origin] => {
                        inner.never.push(unescape(origin));
                        continue;
                    }
                    ["d", origin, count] => {
                        let count = count.parse().unwrap_or(0);
                        inner.declined.push((unescape(origin), count));
                        continue;
                    }
                    _ => continue,
                };
                let Some(plain) = decrypt(blob) else { continue };
                let mut address = Address::default();
                for (token, value) in plain.lines().filter_map(|l| l.split_once('\t')) {
                    if let Some(field) = AddressField::from_token(token) {
                        address.add(field, unescape(value));
                    }
                }
                if !address.is_empty() {
                    inner.saved.push(Saved {
                        address,
                        last_used: used.parse().unwrap_or(0),
                    });
                }
            }
        }
        AddressStore {
            inner: Mutex::new(inner),
            path,
        }
    }

    /// What to ask about `address`, submitted on `origin`.
    pub fn offer(&self, origin: &str, address: &Address) -> AddressOffer {
        let mut address = address.clone();
        address.split_street();
        // (A phone number in a form of its own is dropped, as in Chrome;
        // anything else that cannot be right spoils the address.)
        if !is_phone(&address.get(AddressField::Tel).unwrap_or_default()) {
            address.replace(AddressField::Tel, "");
        }
        let inner = lock(&self.inner);
        if inner.never.iter().any(|o| o == origin)
            || inner
                .declined
                .iter()
                .any(|(o, n)| o == origin && *n >= MAX_DECLINED)
            || problem(&address).is_some()
        {
            return AddressOffer::Nothing;
        }
        let mut best = AddressOffer::Save(address.clone());
        for s in &inner.saved {
            let mut old = s.address.clone();
            old.split_street();
            match compare(&old, &address) {
                AddressOffer::Nothing => return AddressOffer::Nothing,
                AddressOffer::Save(_) => {}
                update => {
                    if matches!(best, AddressOffer::Save(_)) {
                        best = update;
                    }
                }
            }
        }
        best
    }

    /// The user's yes: `address` is saved, in place of `replaced`.
    pub fn save(&self, address: Address, replaced: Option<&Address>, now: u64) {
        if address.is_empty() {
            return;
        }
        let mut inner = lock(&self.inner);
        if let Some(replaced) = replaced {
            let mut replaced = replaced.clone();
            replaced.split_street();
            inner.saved.retain(|s| {
                let mut old = s.address.clone();
                old.split_street();
                old != replaced
            });
        }
        inner.saved.retain(|s| s.address != address);
        inner.saved.insert(
            0,
            Saved {
                address,
                last_used: now,
            },
        );
        inner.saved.sort_by_key(|s| std::cmp::Reverse(s.last_used));
        inner.saved.truncate(MAX_ADDRESSES);
        self.write(&inner);
    }

    /// "No thanks" on `origin`.
    pub fn decline(&self, origin: &str) {
        let mut inner = lock(&self.inner);
        match inner.declined.iter_mut().find(|(o, _)| o == origin) {
            Some((_, n)) => *n = n.saturating_add(1),
            None => inner.declined.push((origin.to_owned(), 1)),
        }
        self.write(&inner);
    }

    /// "Never for this site".
    pub fn add_never(&self, origin: &str) {
        let mut inner = lock(&self.inner);
        if !inner.never.iter().any(|o| o == origin) {
            inner.never.push(origin.to_owned());
            self.write(&inner);
        }
    }

    /// Ask about addresses of `origin` again.
    pub fn remove_never(&self, origin: &str) {
        let mut inner = lock(&self.inner);
        inner.never.retain(|o| o != origin);
        inner.declined.retain(|(o, _)| o != origin);
        self.write(&inner);
    }

    /// Sites that are not asked about: chosen, or declined often enough.
    pub fn never_sites(&self) -> Vec<String> {
        let inner = lock(&self.inner);
        let declined = inner.declined.iter().filter(|(_, n)| *n >= MAX_DECLINED);
        let mut sites = inner.never.clone();
        sites.extend(declined.map(|(o, _)| o.clone()));
        sites.sort();
        sites.dedup();
        sites
    }

    /// Addresses with a value for `field` starting with `prefix`
    /// (case-insensitive), most recently used first.
    pub fn suggestions(&self, field: AddressField, prefix: &str) -> Vec<(String, Address)> {
        let prefix = lower(prefix);
        lock(&self.inner)
            .saved
            .iter()
            .filter_map(|s| Some((s.address.get(field)?, s.address.clone())))
            .filter(|(v, _)| lower(v).starts_with(&prefix))
            .collect()
    }

    /// Every saved address, most recently used first.
    pub fn all(&self) -> Vec<Address> {
        lock(&self.inner)
            .saved
            .iter()
            .map(|s| s.address.clone())
            .collect()
    }

    /// The address was filled in: it becomes the most recent one.
    pub fn touch(&self, address: &Address, now: u64) {
        let mut inner = lock(&self.inner);
        if let Some(s) = inner.saved.iter_mut().find(|s| s.address == *address) {
            s.last_used = now;
            inner.saved.sort_by_key(|s| std::cmp::Reverse(s.last_used));
            self.write(&inner);
        }
    }

    /// The address called `name` ([`id`]).
    pub fn find(&self, name: &str) -> Option<Address> {
        let inner = lock(&self.inner);
        let found = inner.saved.iter().find(|s| id(&s.address) == name)?;
        Some(found.address.clone())
    }

    /// Forget the address called `name` ([`id`]).
    pub fn remove(&self, name: &str) -> bool {
        let mut inner = lock(&self.inner);
        let before = inner.saved.len();
        inner.saved.retain(|s| id(&s.address) != name);
        let removed = inner.saved.len() != before;
        if removed {
            self.write(&inner);
        }
        removed
    }

    /// "Clear browsing data": the addresses and the sites not asked about.
    pub fn clear(&self) {
        let mut inner = lock(&self.inner);
        *inner = Inner::default();
        self.write(&inner);
    }

    fn write(&self, inner: &Inner) {
        let Some(path) = &self.path else { return };
        let mut text = String::new();
        for s in &inner.saved {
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
        for origin in &inner.never {
            text.push_str(&format!("n\t{}\n", escape(origin)));
        }
        for (origin, count) in &inner.declined {
            text.push_str(&format!("d\t{}\t{count}\n", escape(origin)));
        }
        write_atomic(path, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOP: &str = "https://shop.test";

    fn address(values: &[(&str, &str)]) -> Address {
        let mut a = Address::default();
        for (token, value) in values {
            a.add(AddressField::from_token(token).unwrap(), (*value).into());
        }
        a
    }

    fn ada() -> Address {
        address(&[
            ("name", "Ada Lovelace"),
            ("street-address", "12 Dock St\nFlat 3"),
            ("address-level2", "London"),
            ("postal-code", "E1 6AN"),
            ("email", "ada@example.org"),
        ])
    }

    fn with(mut a: Address, token: &str, value: &str) -> Address {
        a.replace(AddressField::from_token(token).unwrap(), value);
        a
    }

    #[test]
    fn only_new_or_different_addresses_are_asked_about() {
        let store = AddressStore::load(None);
        assert!(matches!(store.offer(SHOP, &ada()), AddressOffer::Save(_)));
        assert!(store.all().is_empty(), "asking saves nothing");
        store.save(ada(), None, 1);
        // The same again, in other spelling, in parts, or less of it.
        let parts = address(&[
            ("given-name", "ADA"),
            ("family-name", "Lovelace"),
            ("address-line1", "12 Dock St."),
            ("address-level2", "london"),
            ("postal-code", "E16AN"),
        ]);
        for known in [ada(), parts] {
            assert_eq!(store.offer(SHOP, &known), AddressOffer::Nothing);
        }
        // Another email address, or a phone number it did not have.
        for (token, value) in [("email", "ada@new.example"), ("tel", "020 7946 0958")] {
            let field = AddressField::from_token(token).unwrap();
            match store.offer(SHOP, &with(ada(), token, value)) {
                AddressOffer::Update { address, saved } => {
                    assert_eq!(address.get(field).as_deref(), Some(value));
                    assert_eq!(address.get(AddressField::Line2).unwrap(), "Flat 3");
                    store.save(address, Some(&saved), 2);
                    assert_eq!(store.all().len(), 1, "{token}: replaced");
                }
                other => panic!("{token}: {other:?}"),
            }
        }
        // Somebody else there, and she somewhere else, are new.
        let moved = with(
            with(ada(), "street-address", "1 Elm Rd"),
            "address-level2",
            "Bath",
        );
        for new in [with(ada(), "name", "Alan Turing"), moved] {
            assert!(matches!(store.offer(SHOP, &new), AddressOffer::Save(_)));
        }
    }

    #[test]
    fn incomplete_and_invalid_addresses_are_not_asked_about() {
        let store = AddressStore::load(None);
        for (token, value) in [
            ("street-address", ""),
            ("street-address", "12"),
            ("address-level2", ""),
            ("address-level2", "123"),
            ("postal-code", ""),
            ("postal-code", "none"),
            ("postal-code", "<b>1</b>"),
            ("email", "ada"),
            ("email", "ada@example"),
            ("email", "a b@example.org"),
        ] {
            let bad = with(ada(), token, value);
            assert_eq!(
                store.offer(SHOP, &bad),
                AddressOffer::Nothing,
                "{token} {value}"
            );
        }
        // Contact details are no address; a region stands for a postal code;
        // a phone number that is none is left out.
        let contact = address(&[
            ("name", "Ada"),
            ("email", "ada@example.org"),
            ("tel", "020 7946 0958"),
        ]);
        assert_eq!(store.offer(SHOP, &contact), AddressOffer::Nothing);
        let region = with(with(ada(), "postal-code", ""), "address-level1", "Kent");
        let AddressOffer::Save(saved) = store.offer(SHOP, &with(region, "tel", "none")) else {
            panic!("a complete address");
        };
        assert_eq!(saved.get(AddressField::Tel), None);
    }

    #[test]
    fn a_site_is_left_alone_when_told_so_or_declined_three_times() {
        let store = AddressStore::load(None);
        store.add_never(SHOP);
        assert_eq!(store.offer(SHOP, &ada()), AddressOffer::Nothing);
        let other = "https://other.test";
        for n in 0..MAX_DECLINED {
            assert_ne!(store.offer(other, &ada()), AddressOffer::Nothing, "{n}");
            store.decline(other);
        }
        assert_eq!(store.offer(other, &ada()), AddressOffer::Nothing);
        assert_eq!(store.never_sites(), [other, SHOP]);
        store.remove_never(other);
        store.remove_never(SHOP);
        assert!(store.never_sites().is_empty());
        for site in [other, SHOP] {
            assert_ne!(store.offer(site, &ada()), AddressOffer::Nothing);
        }
    }

    #[cfg(windows)]
    #[test]
    fn addresses_are_encrypted_and_removable() {
        let dir = std::env::temp_dir().join(format!("lumen-addresses-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("addresses.tsv");
        let _ = std::fs::remove_file(&path);
        let store = AddressStore::load(Some(path.clone()));
        store.save(ada(), None, 1);
        store.save(with(ada(), "name", "Alan Turing"), None, 3);
        store.add_never("https://no.test");
        store.decline(SHOP);
        let file = std::fs::read_to_string(&path).unwrap();
        assert_eq!(file.lines().count(), 4);
        for secret in ["Ada", "Dock", "London", "example"] {
            assert!(!file.contains(secret), "{secret} is readable on disk");
        }
        let store = AddressStore::load(Some(path));
        assert_eq!(store.never_sites(), ["https://no.test"]);
        let found = store.suggestions(AddressField::FullName, "a");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, "Alan Turing", "most recent first");
        let ada = &found[1].1;
        assert_eq!(ada.get(AddressField::Line2).as_deref(), Some("Flat 3"));
        assert_eq!(
            summary(ada, Some("ada@example.org"), 2),
            "Ada Lovelace, 12 Dock St"
        );
        assert!(store.find(&id(ada)).is_some() && store.remove(&id(ada)));
        assert!(!store.remove(&id(ada)), "a repeated link removes nothing");
        assert_eq!(store.all().len(), 1);
        store.clear();
        assert!(store.all().is_empty() && store.never_sites().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
