//! Form autofill in the shell (Chrome's autofill popup, "Autocomplete
//! entries" and the password manager), window-free: the profile stores, the
//! suggestion list model (rows, highlight, keys, geometry) and the
//! "Save password?" bubble model. The engine reports fields and
//! submissions ([`lumen_common::autofill`]); `app_autofill` glues this to
//! the window and `chrome` draws it.
//!
//! Stores, per profile (`%APPDATA%\Lumen`):
//! - `autocomplete.tsv`: `e\t<hex DPAPI blob>` of
//!   `name\tvalue\tcount\tlast_used` lines (escaped TSV; files of older
//!   versions hold the lines themselves and are encrypted by the next save),
//!   at most [`MAX_ENTRIES`] entries, least recently used dropped first,
//!   entries unused for [`RETENTION_SECS`] expire (Chrome: 13 months).
//! - `addresses.tsv`: see [`crate::addresses`].
//! - `passwords.tsv`: `p\torigin\t<hex DPAPI blob>\tlast_used` per
//!   credential and `n\torigin` per "Never" site; the blob is
//!   `username\tpassword` (escaped), encrypted for the Windows user with
//!   `CryptProtectData`. Files of older versions hold
//!   `c\torigin\tusername\t<hex DPAPI blob of the password>\tlast_used`
//!   lines, which are read and rewritten in the new form on the next save.
//!
//! Incognito: its own in-memory autocomplete store (never on disk); the
//! normal profile's passwords are listed there but fill only on an explicit
//! choice (never on load, as Chrome), and an incognito window never offers
//! to save (Chrome would save into the profile) and never touches the
//! store, so nothing of it reaches the disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use lumen_common::address::Address;
use lumen_common::autofill::{AutofillQuery, DatalistOption, Fill, LoginRole, Trigger};
use lumen_common::msg::{Key, Modifiers, NamedKey, TabId};
use lumen_common::{Point, Rect};

use crate::addresses::{self, AddressStore};

/// Autocomplete entries kept at most.
pub const MAX_ENTRIES: usize = 2000;
/// Entries not used for this long expire (≈ 13 months).
pub const RETENTION_SECS: u64 = 395 * 24 * 3600;
/// Autocomplete entries offered at once (Chrome shows a handful).
const MAX_ENTRY_ROWS: usize = 6;

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `\`, tab and line breaks escaped for one TSV field.
pub(crate) fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

/// Write `text` to `path` through a temporary file (no half-written store).
pub(crate) fn write_atomic(path: &Path, text: &str) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub(crate) fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// `plain` encrypted for the Windows user, in hex.
pub(crate) fn encrypt(plain: &str) -> Option<String> {
    crate::sys::protect_data(plain.as_bytes()).map(|b| hex(&b))
}

/// What [`encrypt`] made `blob` of; `None` for another user's or damaged
/// data.
pub(crate) fn decrypt(blob: &str) -> Option<String> {
    unhex(blob)
        .and_then(|b| crate::sys::unprotect_data(&b))
        .and_then(|p| String::from_utf8(p).ok())
}

// --- autocomplete entries -----------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    value: String,
    count: u32,
    last_used: u64,
    /// Its line in the file ([`encrypt`]ed), while that is current.
    sealed: Option<String>,
}

impl Entry {
    /// The entry of a clear line `name \t value \t count \t last_used`.
    fn parse(line: &str) -> Option<Entry> {
        let f: Vec<&str> = line.split('\t').collect();
        let [name, value, count, used] = f.as_slice() else {
            return None;
        };
        Some(Entry {
            name: unescape(name),
            value: unescape(value),
            count: count.parse().ok()?,
            last_used: used.parse().ok()?,
            sealed: None,
        })
    }

    fn seal(&mut self) -> Option<&str> {
        if self.sealed.is_none() {
            self.sealed = encrypt(&format!(
                "{}\t{}\t{}\t{}",
                escape(&self.name),
                escape(&self.value),
                self.count,
                self.last_used
            ));
        }
        self.sealed.as_deref()
    }
}

/// Values typed into named fields of submitted forms (Chrome's
/// "Autocomplete entries"), keyed by field name across sites.
#[derive(Debug)]
pub struct AutocompleteStore {
    /// Read by a thread of its own (Windows takes 0.2 ms to decrypt one);
    /// whoever needs them earlier waits.
    entries: Arc<OnceLock<Mutex<Vec<Entry>>>>,
    /// `None`: memory only (incognito, tests).
    path: Option<PathBuf>,
}

impl AutocompleteStore {
    /// `%APPDATA%\Lumen\autocomplete.tsv`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("autocomplete.tsv"))
    }

    pub fn in_memory() -> AutocompleteStore {
        AutocompleteStore {
            entries: Arc::default(),
            path: None,
        }
    }

    /// Load `path` (damaged lines are skipped, expired entries dropped). A
    /// file of an older version, with clear lines or all entries in one, is
    /// rewritten at once.
    pub fn load(path: Option<PathBuf>) -> AutocompleteStore {
        let entries = Arc::<OnceLock<_>>::default();
        if let Some(path) = path.clone() {
            let read = Arc::clone(&entries);
            let start = move || {
                read.get_or_init(|| Mutex::new(AutocompleteStore::read(&path)));
            };
            let thread = std::thread::Builder::new().name("lumen-autofill".to_owned());
            // (Without a thread it is read at the first use.)
            let _ = thread.spawn(start);
        }
        AutocompleteStore { entries, path }
    }

    fn entries(&self) -> MutexGuard<'_, Vec<Entry>> {
        lock(self.entries.get_or_init(|| {
            Mutex::new(
                self.path
                    .as_deref()
                    .map(AutocompleteStore::read)
                    .unwrap_or_default(),
            )
        }))
    }

    fn read(path: &Path) -> Vec<Entry> {
        let now = now_secs();
        let mut entries = Vec::new();
        let mut old = false;
        let file = std::fs::read(path).unwrap_or_default();
        for line in String::from_utf8_lossy(&file).lines() {
            let sealed = line.strip_prefix("e\t").filter(|l| !l.contains('\t'));
            let clear = match sealed {
                Some(blob) => decrypt(blob).unwrap_or_default(),
                None => line.to_owned(),
            };
            let single = sealed.filter(|_| !clear.contains('\n'));
            old |= single.is_none();
            for mut entry in clear.lines().filter_map(Entry::parse) {
                if now.saturating_sub(entry.last_used) <= RETENTION_SECS {
                    entry.sealed = single.map(str::to_owned);
                    entries.push(entry);
                }
            }
        }
        entries.truncate(MAX_ENTRIES);
        if old {
            AutocompleteStore::save(path, &mut entries);
        }
        entries
    }

    /// Whether the store writes to disk.
    pub fn persistent(&self) -> bool {
        self.path.is_some()
    }

    pub fn len(&self) -> usize {
        self.entries().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remember submitted `(name, value)` pairs at time `now`; the least
    /// recently used entries go beyond [`MAX_ENTRIES`].
    pub fn record(&self, pairs: &[(String, String)], now: u64) {
        if pairs.is_empty() {
            return;
        }
        let mut entries = self.entries();
        for (name, value) in pairs {
            match entries
                .iter_mut()
                .find(|e| e.name == *name && e.value == *value)
            {
                Some(e) => {
                    e.count = e.count.saturating_add(1);
                    e.last_used = now;
                    e.sealed = None;
                }
                None => entries.push(Entry {
                    name: name.clone(),
                    value: value.clone(),
                    count: 1,
                    last_used: now,
                    sealed: None,
                }),
            }
        }
        if entries.len() > MAX_ENTRIES {
            entries.sort_by_key(|e| std::cmp::Reverse(e.last_used));
            entries.truncate(MAX_ENTRIES);
        }
        self.save_all(&mut entries);
    }

    /// Values of field `name` starting with `prefix` (case-insensitive),
    /// most used first, at most `limit`.
    pub fn suggestions(&self, name: &str, prefix: &str, limit: usize) -> Vec<String> {
        let prefix = lower(prefix);
        let entries = self.entries();
        let mut found: Vec<&Entry> = entries
            .iter()
            .filter(|e| e.name == name && lower(&e.value).starts_with(&prefix))
            .collect();
        found.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_used.cmp(&a.last_used)));
        found
            .into_iter()
            .take(limit)
            .map(|e| e.value.clone())
            .collect()
    }

    /// Shift+Delete on a suggestion.
    pub fn remove(&self, name: &str, value: &str) -> bool {
        let mut entries = self.entries();
        let before = entries.len();
        entries.retain(|e| !(e.name == name && e.value == value));
        let removed = entries.len() != before;
        if removed {
            self.save_all(&mut entries);
        }
        removed
    }

    /// "Clear browsing data" → autofill form data.
    pub fn clear(&self) {
        let mut entries = self.entries();
        entries.clear();
        self.save_all(&mut entries);
    }

    fn save_all(&self, entries: &mut [Entry]) {
        if let Some(path) = &self.path {
            AutocompleteStore::save(path, entries);
        }
    }

    fn save(path: &Path, entries: &mut [Entry]) {
        let mut text = String::new();
        for e in entries {
            // Without an encrypted copy an entry is not written.
            if let Some(blob) = e.seal() {
                text.push_str("e\t");
                text.push_str(blob);
                text.push('\n');
            }
        }
        write_atomic(path, &text);
    }
}

// --- passwords ------------------------------------------------------------------------------

/// One saved credential.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential {
    pub origin: String,
    pub username: String,
    pub password: String,
    pub last_used: u64,
}

/// What submitting a credential means for the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOffer {
    /// Already saved as is (or the site is on the "Never" list).
    Nothing,
    /// New username for the site: "Save password?".
    Save,
    /// Known username with another password: "Update password?".
    Update,
}

#[derive(Default)]
struct Passwords {
    credentials: Vec<Credential>,
    never: Vec<String>,
}

/// Saved passwords per origin, encrypted on disk with DPAPI.
#[derive(Debug)]
pub struct PasswordStore {
    inner: Mutex<Passwords>,
    path: Option<PathBuf>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

impl PasswordStore {
    /// `%APPDATA%\Lumen\passwords.tsv`.
    pub fn default_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|d| Path::new(&d).join("Lumen").join("passwords.tsv"))
    }

    pub fn in_memory() -> PasswordStore {
        PasswordStore {
            inner: Mutex::default(),
            path: None,
        }
    }

    /// Load `path`; credentials that do not decrypt (another Windows user,
    /// damaged lines) are skipped.
    pub fn load(path: Option<PathBuf>) -> PasswordStore {
        let mut inner = Passwords::default();
        if let Some(text) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
            for line in text.lines() {
                let f: Vec<&str> = line.split('\t').collect();
                let (origin, credential, used) = match f.as_slice() {
                    ["p", origin, blob, used] => {
                        let credential = decrypt(blob).and_then(|plain| {
                            let (user, password) = plain.split_once('\t')?;
                            Some((unescape(user), unescape(password)))
                        });
                        (origin, credential, used)
                    }
                    ["c", origin, username, blob, used] => {
                        let credential = decrypt(blob).map(|p| (unescape(username), p));
                        (origin, credential, used)
                    }
                    ["n", origin] => {
                        inner.never.push(unescape(origin));
                        continue;
                    }
                    _ => continue,
                };
                if let Some((username, password)) = credential {
                    inner.credentials.push(Credential {
                        origin: unescape(origin),
                        username,
                        password,
                        last_used: used.parse().unwrap_or(0),
                    });
                }
            }
        }
        PasswordStore {
            inner: Mutex::new(inner),
            path,
        }
    }

    /// Credentials of `origin`, most recently used first.
    pub fn for_origin(&self, origin: &str) -> Vec<Credential> {
        let mut found: Vec<Credential> = lock(&self.inner)
            .credentials
            .iter()
            .filter(|c| c.origin == origin)
            .cloned()
            .collect();
        found.sort_by_key(|c| std::cmp::Reverse(c.last_used));
        found
    }

    /// The credential to fill into a login form of `origin` when its page
    /// loads: the only saved one, never in incognito.
    pub fn fill_on_load(&self, origin: &str, incognito: bool) -> Option<Credential> {
        if incognito {
            return None;
        }
        let mut saved = self.for_origin(origin);
        if saved.len() == 1 { saved.pop() } else { None }
    }

    /// Every saved credential, by origin then username.
    pub fn all(&self) -> Vec<Credential> {
        let mut all = lock(&self.inner).credentials.clone();
        all.sort_by(|a, b| a.origin.cmp(&b.origin).then(a.username.cmp(&b.username)));
        all
    }

    /// Sites the user chose "Never" for.
    pub fn never_sites(&self) -> Vec<String> {
        let mut v = lock(&self.inner).never.clone();
        v.sort();
        v
    }

    pub fn is_never(&self, origin: &str) -> bool {
        lock(&self.inner).never.iter().any(|o| o == origin)
    }

    /// What to offer after `username`/`password` were submitted on `origin`.
    pub fn offer(&self, origin: &str, username: &str, password: &str) -> SaveOffer {
        let inner = lock(&self.inner);
        if inner.never.iter().any(|o| o == origin) {
            return SaveOffer::Nothing;
        }
        match inner
            .credentials
            .iter()
            .find(|c| c.origin == origin && c.username == username)
        {
            Some(c) if c.password == password => SaveOffer::Nothing,
            Some(_) => SaveOffer::Update,
            None => SaveOffer::Save,
        }
    }

    /// Save or update a credential.
    pub fn save(&self, origin: &str, username: &str, password: &str, now: u64) {
        let mut inner = lock(&self.inner);
        match inner
            .credentials
            .iter_mut()
            .find(|c| c.origin == origin && c.username == username)
        {
            Some(c) => {
                c.password = password.to_owned();
                c.last_used = now;
            }
            None => inner.credentials.push(Credential {
                origin: origin.to_owned(),
                username: username.to_owned(),
                password: password.to_owned(),
                last_used: now,
            }),
        }
        self.write(&inner);
    }

    /// Save or update all of `entries` at once.
    pub fn save_all(&self, entries: &[crate::passwords_csv::Entry], now: u64) {
        let mut inner = lock(&self.inner);
        let mut known: HashMap<(String, String), usize> = HashMap::new();
        for (i, c) in inner.credentials.iter().enumerate() {
            known.insert((c.origin.clone(), c.username.clone()), i);
        }
        for e in entries {
            let key = (e.origin.clone(), e.username.clone());
            let next = inner.credentials.len();
            match *known.entry(key).or_insert(next) {
                i if i < next => inner.credentials[i].password.clone_from(&e.password),
                _ => inner.credentials.push(Credential {
                    origin: e.origin.clone(),
                    username: e.username.clone(),
                    password: e.password.clone(),
                    last_used: now,
                }),
            }
        }
        self.write(&inner);
    }

    /// "Never" for this site: no more save offers.
    pub fn add_never(&self, origin: &str) {
        let mut inner = lock(&self.inner);
        if !inner.never.iter().any(|o| o == origin) {
            inner.never.push(origin.to_owned());
            self.write(&inner);
        }
    }

    pub fn remove_never(&self, origin: &str) -> bool {
        let mut inner = lock(&self.inner);
        let before = inner.never.len();
        inner.never.retain(|o| o != origin);
        let removed = inner.never.len() != before;
        if removed {
            self.write(&inner);
        }
        removed
    }

    /// A credential was filled: it becomes the most recent one.
    pub fn touch(&self, origin: &str, username: &str, now: u64) {
        let mut inner = lock(&self.inner);
        if let Some(c) = inner
            .credentials
            .iter_mut()
            .find(|c| c.origin == origin && c.username == username)
        {
            c.last_used = now;
            self.write(&inner);
        }
    }

    pub fn remove(&self, origin: &str, username: &str) -> bool {
        let mut inner = lock(&self.inner);
        let before = inner.credentials.len();
        inner
            .credentials
            .retain(|c| !(c.origin == origin && c.username == username));
        let removed = inner.credentials.len() != before;
        if removed {
            self.write(&inner);
        }
        removed
    }

    /// "Clear browsing data" → passwords (and the "Never" list).
    pub fn clear(&self) {
        let mut inner = lock(&self.inner);
        *inner = Passwords::default();
        self.write(&inner);
    }

    fn write(&self, inner: &Passwords) {
        let Some(path) = &self.path else { return };
        let mut text = String::new();
        for c in &inner.credentials {
            // Without an encrypted copy nothing of the credential is written.
            let plain = format!("{}\t{}", escape(&c.username), escape(&c.password));
            let Some(blob) = encrypt(&plain) else {
                continue;
            };
            text.push_str(&format!(
                "p\t{}\t{}\t{}\n",
                escape(&c.origin),
                blob,
                c.last_used
            ));
        }
        for o in &inner.never {
            text.push_str(&format!("n\t{}\n", escape(o)));
        }
        write_atomic(path, &text);
    }
}

/// A profile's autofill stores.
#[derive(Debug)]
pub struct Stores {
    pub entries: AutocompleteStore,
    pub passwords: std::sync::Arc<PasswordStore>,
    pub addresses: std::sync::Arc<AddressStore>,
}

// --- the suggestion list --------------------------------------------------------------------

/// Height of a one-line row (CSS px).
pub const ROW_H: f32 = 32.0;
/// Height of a row with a second (label) line.
pub const ROW2_H: f32 = 44.0;
/// Height of the hairline between groups.
pub const SEPARATOR_H: f32 = 9.0;
/// Horizontal padding inside rows.
pub const ROW_PAD: f32 = 16.0;
/// Most list height before it scrolls.
const MAX_H: f32 = 320.0;
/// Text shown for password dots.
pub const DOTS: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

#[derive(Clone, PartialEq, Eq)]
pub enum RowKind {
    Entry,
    Datalist,
    Credential {
        password: String,
    },
    /// A made-up password (the label) for a new account.
    NewPassword,
    /// "Manage passwords" footer: opens the settings' Passwords section.
    ManagePasswords,
    /// A saved address: fills the form's address fields.
    Address(Address),
    /// "Manage addresses" footer: opens the settings' Addresses section.
    ManageAddresses,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    pub value: String,
    /// Second line (muted), or empty.
    pub label: String,
    pub kind: RowKind,
}

impl Row {
    pub fn height(&self) -> f32 {
        if self.label.is_empty() { ROW_H } else { ROW2_H }
    }

    /// What choosing the row fills in; `None` for a footer.
    pub fn fill(&self) -> Option<(String, Fill)> {
        let fill = match &self.kind {
            RowKind::Entry => Fill::Entry,
            RowKind::Datalist => Fill::Datalist,
            RowKind::Credential { password } => Fill::Credential {
                password: password.clone(),
            },
            RowKind::Address(address) => Fill::Address(address.clone()),
            RowKind::NewPassword => return Some((self.label.clone(), Fill::NewPassword)),
            RowKind::ManagePasswords | RowKind::ManageAddresses => return None,
        };
        Some((self.value.clone(), fill))
    }

    /// The automation marker text of this row; a credential's username and
    /// an address stay out of it.
    pub fn marker(&self) -> String {
        match &self.kind {
            RowKind::Credential { .. } => "[password]".to_owned(),
            RowKind::NewPassword => "[suggested password]".to_owned(),
            RowKind::ManagePasswords => "[Manage passwords]".to_owned(),
            RowKind::Address(_) => "[address]".to_owned(),
            RowKind::ManageAddresses => "[Manage addresses]".to_owned(),
            _ if self.label.is_empty() => self.value.clone(),
            _ => format!("{} ({})", self.value, self.label),
        }
    }
}

/// A password for a new account, like Chrome's: 15 characters with some of
/// each kind, none that look alike.
pub fn suggest_password() -> String {
    const KINDS: [&[u8]; 4] = [
        b"abcdefghijkmnpqrstuvwxyz",
        b"ABCDEFGHJKLMNPQRSTUVWXYZ",
        b"23456789",
        b"-_.:!",
    ];
    loop {
        let all: Vec<u8> = KINDS.concat();
        // (What is left of a byte above the last full round is not fair.)
        let fair = 256 / all.len() * all.len();
        let random = lumen_net::random_bytes::<64>();
        let password: Vec<u8> = random
            .iter()
            .filter(|&&b| usize::from(b) < fair)
            .map(|&b| all[usize::from(b) % all.len()])
            .take(15)
            .collect();
        let some_of = |kind: &&[u8]| password.iter().any(|c| kind.contains(c));
        if password.len() == 15 && KINDS.iter().all(some_of) {
            return String::from_utf8(password).expect("ASCII");
        }
    }
}

/// Rows for `query`: saved credentials on login fields, else saved
/// addresses on address fields, else autocomplete entries (minus datalist
/// values) then the datalist, as Chrome's `AutofillExternalDelegate`.
/// Empty: show nothing.
pub fn build_rows(
    query: &AutofillQuery,
    Stores {
        entries,
        passwords,
        addresses,
    }: &Stores,
) -> Vec<Row> {
    let mut rows = Vec::new();
    if matches!(query.login, Some(LoginRole::Username | LoginRole::Password)) {
        let typed = lower(&query.value);
        let filter = query.login == Some(LoginRole::Username) && query.trigger == Trigger::Typing;
        rows.extend(
            passwords
                .for_origin(&query.origin)
                .into_iter()
                .filter(|c| !filter || lower(&c.username).starts_with(&typed))
                .map(|c| Row {
                    value: c.username,
                    label: DOTS.to_owned(),
                    kind: RowKind::Credential {
                        password: c.password,
                    },
                }),
        );
        if !rows.is_empty() {
            rows.push(Row {
                value: "Manage passwords".to_owned(),
                label: String::new(),
                kind: RowKind::ManagePasswords,
            });
            return rows;
        }
    }
    if let Some(field) = query.address {
        for (value, address) in addresses.suggestions(field, &query.value) {
            let row = Row {
                label: addresses::summary(&address, Some(&value), 3),
                value: value.replace('\n', ", "),
                kind: RowKind::Address(address),
            };
            // (Completing what is typed in full offers nothing.)
            let typed = query.trigger == Trigger::Typing && row.value == query.value;
            if !typed && rows.len() < MAX_ENTRY_ROWS {
                rows.push(row);
            }
        }
        if !rows.is_empty() {
            rows.push(Row {
                value: "Manage addresses".to_owned(),
                label: String::new(),
                kind: RowKind::ManageAddresses,
            });
            return rows;
        }
    }
    if query.entries {
        rows.extend(
            entries
                .suggestions(&query.name, &query.value, MAX_ENTRY_ROWS)
                .into_iter()
                .filter(|v| !query.datalist.iter().any(|o| o.value == *v))
                .map(|value| Row {
                    value,
                    label: String::new(),
                    kind: RowKind::Entry,
                }),
        );
    }
    rows.extend(
        query
            .datalist
            .iter()
            .map(|DatalistOption { value, label }| Row {
                value: value.clone(),
                label: label.clone(),
                kind: RowKind::Datalist,
            }),
    );
    // The only suggestion being what is typed shows nothing (Chrome).
    if rows.len() == 1 && rows[0].value == query.value {
        rows.clear();
    }
    rows
}

/// What a key or click asks of the shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestInput {
    /// Not the list's key: the page gets it.
    Pass,
    /// Highlight or scroll changed: redraw.
    Changed,
    /// Fill row `i` (`pass`: the key still goes to the page — Tab).
    Accept { row: usize, pass: bool },
    /// An accepting key right after the list appeared ([`ACCEPT_DELAY`]):
    /// nothing is filled (`pass`: the key still goes to the page).
    TooEarly { pass: bool },
    /// Close the list (`pass`: the key still goes to the page).
    Hide { pass: bool },
    /// Shift+Delete: forget entry row `i`.
    Delete(usize),
}

/// Clicks and keys accept nothing until the list has been shown this long,
/// so a page cannot make the user hit a list that pops up under the pointer
/// or an Enter already on its way (Chrome's
/// `kIgnoreEarlyClicksOnSuggestionsDuration`).
pub const ACCEPT_DELAY: Duration = Duration::from_millis(500);

/// The open suggestion list of one tab.
#[derive(Clone, Debug)]
pub struct Suggestions {
    pub tab: TabId,
    pub token: u64,
    /// The field's border box, document px.
    pub anchor: Rect,
    pub name: String,
    pub origin: String,
    pub rows: Vec<Row>,
    highlighted: Option<usize>,
    /// First visible row.
    top: usize,
    /// When the list appeared.
    shown: Instant,
}

/// Where the list is drawn (window CSS px): its rect, each visible row's
/// rect and the separators.
#[derive(Clone, Debug, PartialEq)]
pub struct SuggestGeometry {
    pub rect: Rect,
    pub rows: Vec<(usize, Rect)>,
    pub separators: Vec<Rect>,
    pub scrollbar: bool,
}

impl Suggestions {
    pub fn new(tab: TabId, query: &AutofillQuery, rows: Vec<Row>, now: Instant) -> Suggestions {
        Suggestions {
            tab,
            token: query.token,
            anchor: query.anchor,
            name: query.name.clone(),
            origin: query.origin.clone(),
            rows,
            highlighted: None,
            top: 0,
            shown: now,
        }
    }

    /// Whether the list has been shown for [`ACCEPT_DELAY`].
    fn accepts(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.shown) >= ACCEPT_DELAY
    }

    /// The row a press at `p` starts on; none while the list is too new.
    pub fn press(&self, g: &SuggestGeometry, p: Point, now: Instant) -> Option<usize> {
        Suggestions::row_at(g, p).filter(|_| self.accepts(now))
    }

    /// New rows for the same field: the highlight stays on the same value.
    pub fn update(&mut self, query: &AutofillQuery, rows: Vec<Row>) {
        let keep = self
            .highlighted
            .and_then(|h| self.rows.get(h))
            .and_then(|r| rows.iter().position(|n| n == r));
        self.anchor = query.anchor;
        self.rows = rows;
        self.highlighted = keep;
        self.top = self.top.min(self.rows.len().saturating_sub(1));
    }

    pub fn highlighted(&self) -> Option<usize> {
        self.highlighted
    }

    /// A separator goes above row `i` (between entries/credentials and the
    /// datalist or the footer).
    pub fn separator_before(&self, i: usize) -> bool {
        i > 0
            && matches!(
                (&self.rows[i - 1].kind, &self.rows[i].kind),
                (RowKind::Entry, RowKind::Datalist)
                    | (_, RowKind::ManagePasswords | RowKind::ManageAddresses)
            )
    }

    /// Placement under `anchor` (window px; above when there is no room
    /// below) inside `window`, at least as wide as the field and its widest
    /// row (`content_w`).
    pub fn place(&mut self, anchor: Rect, window: Rect, content_w: f32) -> SuggestGeometry {
        let width = (content_w + 2.0 * ROW_PAD)
            .max(anchor.width)
            .max(160.0)
            .min(window.width - 8.0)
            .max(0.0);
        let below = window.max_y() - anchor.max_y() - 4.0;
        let above = anchor.y - window.y - 4.0;
        let full: f32 = (0..self.rows.len())
            .map(|i| self.rows[i].height() + self.sep_h(i))
            .sum::<f32>()
            + 2.0 * 4.0;
        let room = if full <= below || below >= above {
            below
        } else {
            above
        };
        let max_h = room.clamp(ROW_H + 8.0, MAX_H);
        // Rows from `top` that fit; the highlight stays visible.
        if let Some(h) = self.highlighted {
            if h < self.top {
                self.top = h;
            }
            while self.top < h && self.height_from(self.top, h + 1) > max_h {
                self.top += 1;
            }
        }
        let mut rows = Vec::new();
        let mut separators = Vec::new();
        let mut y = 4.0;
        let mut i = self.top;
        while i < self.rows.len() {
            let sep = if i > self.top { self.sep_h(i) } else { 0.0 };
            let h = self.rows[i].height();
            if y + sep + h + 4.0 > max_h && !rows.is_empty() {
                break;
            }
            if sep > 0.0 {
                separators.push(Rect::new(0.0, y, width, sep));
            }
            y += sep;
            rows.push((i, Rect::new(0.0, y, width, h)));
            y += h;
            i += 1;
        }
        // Pull the list back if the last rows would leave space at the end.
        if self.top > 0 && i == self.rows.len() {
            let extra = self.sep_h(self.top) + self.rows[self.top - 1].height();
            if y + extra + 4.0 <= max_h {
                self.top -= 1;
                return self.place(anchor, window, content_w);
            }
        }
        let height = y + 4.0;
        let scrollbar = self.top > 0 || i < self.rows.len();
        let x = anchor.x.min(window.max_x() - width - 4.0).max(window.x);
        let top_y = if room == below || full <= below {
            anchor.max_y()
        } else {
            anchor.y - height
        };
        let origin = Point::new(x, top_y);
        let shift = |r: Rect| Rect::new(r.x + origin.x, r.y + origin.y, r.width, r.height);
        SuggestGeometry {
            rect: Rect::new(x, top_y, width, height),
            rows: rows.into_iter().map(|(i, r)| (i, shift(r))).collect(),
            separators: separators.into_iter().map(shift).collect(),
            scrollbar,
        }
    }

    fn sep_h(&self, i: usize) -> f32 {
        if self.separator_before(i) {
            SEPARATOR_H
        } else {
            0.0
        }
    }

    fn height_from(&self, from: usize, to: usize) -> f32 {
        (from..to)
            .map(|i| self.rows[i].height() + if i > from { self.sep_h(i) } else { 0.0 })
            .sum::<f32>()
            + 8.0
    }

    /// The row under `p`.
    pub fn row_at(g: &SuggestGeometry, p: Point) -> Option<usize> {
        g.rows.iter().find(|(_, r)| r.contains(p)).map(|&(i, _)| i)
    }

    /// The pointer is over `row` (`None`: off the rows).
    pub fn hover(&mut self, row: Option<usize>) -> bool {
        if row.is_some() && row != self.highlighted {
            self.highlighted = row;
            return true;
        }
        false
    }

    /// Scroll by `rows` rows (wheel).
    pub fn scroll(&mut self, rows: isize) -> bool {
        let max = self.rows.len().saturating_sub(1) as isize;
        let top = (self.top as isize + rows).clamp(0, max) as usize;
        let changed = top != self.top;
        self.top = top;
        changed
    }

    /// A key while the list is shown (Chrome's
    /// `AutofillPopupController::HandleKeyPressEvent`).
    pub fn key(&mut self, key: &Key, m: Modifiers, now: Instant) -> SuggestInput {
        let n = self.rows.len();
        if n == 0 || m.ctrl || m.alt || m.meta {
            return SuggestInput::Pass;
        }
        match key {
            Key::Named(NamedKey::ArrowDown) => {
                self.highlighted = Some(self.highlighted.map_or(0, |h| (h + 1) % n));
                SuggestInput::Changed
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.highlighted = Some(self.highlighted.map_or(n - 1, |h| (h + n - 1) % n));
                SuggestInput::Changed
            }
            Key::Named(NamedKey::PageDown) => {
                self.highlighted = Some(n - 1);
                SuggestInput::Changed
            }
            Key::Named(NamedKey::PageUp) => {
                self.highlighted = Some(0);
                SuggestInput::Changed
            }
            Key::Named(NamedKey::Escape) => SuggestInput::Hide { pass: false },
            Key::Named(named @ (NamedKey::Enter | NamedKey::Tab)) => {
                let pass = *named == NamedKey::Tab;
                match self.highlighted {
                    Some(_) if !self.accepts(now) => SuggestInput::TooEarly { pass },
                    Some(row) => SuggestInput::Accept { row, pass },
                    None => SuggestInput::Hide { pass: true },
                }
            }
            Key::Named(NamedKey::Delete) if m.shift => match self.highlighted {
                Some(row) if self.rows[row].kind == RowKind::Entry => SuggestInput::Delete(row),
                _ => SuggestInput::Pass,
            },
            _ => SuggestInput::Pass,
        }
    }

    /// Drop row `i` (a deleted entry); `false` when no row is left.
    pub fn remove_row(&mut self, i: usize) -> bool {
        if i < self.rows.len() {
            self.rows.remove(i);
        }
        self.highlighted = match self.highlighted {
            Some(h) if h >= self.rows.len() => self.rows.len().checked_sub(1),
            h => h,
        };
        !self.rows.is_empty()
    }

    /// `lumen-suggestions: a|b (label)|…` for automation.
    pub fn marker(&self) -> String {
        let rows: Vec<String> = self.rows.iter().map(Row::marker).collect();
        format!("lumen-suggestions: {}", rows.join("|"))
    }
}

// --- the save bubble ---------------------------------------------------------------------

/// A "Save password?" / "Update password?" offer of one tab.
#[derive(Clone, PartialEq, Eq)]
pub struct SaveBubble {
    pub tab: TabId,
    pub origin: String,
    pub username: String,
    pub password: String,
    pub update: bool,
    /// Shown open (else only the omnibox key icon is left).
    pub open: bool,
}

/// A credential submitted by a tab, waiting for its navigation.
struct PendingSave {
    tab: TabId,
    origin: String,
    username: String,
    password: String,
    update: bool,
    /// The navigation committed; the offer shows when its load finishes.
    committed: bool,
}

/// Chrome's provisional save: a submitted credential the store does not
/// hold yet is offered once that tab's navigation commits and finishes
/// loading; a login form of the same origin reported before the load ends
/// means the sign-in failed (no offer); a failed load drops it.
#[derive(Debug, Default)]
pub struct SaveFlow {
    pending: Vec<PendingSave>,
}

impl SaveFlow {
    /// A form with a credential was submitted (`offer` from
    /// [`PasswordStore::offer`]).
    pub fn submitted(
        &mut self,
        tab: TabId,
        origin: &str,
        credential: &lumen_common::autofill::SubmittedCredential,
        offer: SaveOffer,
    ) {
        self.pending.retain(|p| p.tab != tab);
        if offer == SaveOffer::Nothing {
            return;
        }
        self.pending.push(PendingSave {
            tab,
            origin: origin.to_owned(),
            username: credential.username.clone(),
            password: credential.password.clone(),
            update: offer == SaveOffer::Update,
            committed: false,
        });
    }

    /// Whether `tab` has an offer in flight.
    pub fn has(&self, tab: TabId) -> bool {
        self.pending.iter().any(|p| p.tab == tab)
    }

    pub fn committed(&mut self, tab: TabId) {
        for p in self.pending.iter_mut().filter(|p| p.tab == tab) {
            p.committed = true;
        }
    }

    /// The new document of `tab` has a login form on `origin`.
    pub fn login_form(&mut self, tab: TabId, origin: &str) {
        self.pending
            .retain(|p| !(p.tab == tab && p.committed && p.origin == origin));
    }

    pub fn failed(&mut self, tab: TabId) {
        self.pending.retain(|p| p.tab != tab);
    }

    /// Drop the offers of tabs that are gone.
    pub fn sweep(&mut self, exists: impl Fn(TabId) -> bool) {
        self.pending.retain(|p| exists(p.tab));
    }

    /// `tab` finished loading: the bubble to show, if any.
    pub fn load_finished(&mut self, tab: TabId) -> Option<SaveBubble> {
        let i = self
            .pending
            .iter()
            .position(|p| p.tab == tab && p.committed)?;
        let p = self.pending.remove(i);
        Some(SaveBubble {
            tab,
            origin: p.origin,
            username: p.username,
            password: p.password,
            update: p.update,
            open: true,
        })
    }
}

/// An answer to the bubble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BubbleAnswer {
    /// Save / Update.
    Save,
    /// Never (save offers only) / "Not now" (update offers).
    Never,
    /// ✕ or a click elsewhere: collapse to the key icon.
    Dismiss,
}

impl SaveBubble {
    pub fn title(&self) -> &'static str {
        if self.update {
            "Update password?"
        } else {
            "Save password?"
        }
    }

    /// Button labels: (primary, secondary).
    pub fn buttons(&self) -> (&'static str, &'static str) {
        if self.update {
            ("Update", "Not now")
        } else {
            ("Save", "Never")
        }
    }

    /// `lumen-password-bubble: save|update <origin>` (no credential).
    pub fn marker(&self) -> String {
        format!(
            "lumen-password-bubble: {} {}",
            if self.update { "update" } else { "save" },
            self.origin
        )
    }
}

/// Parts of the open bubble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BubbleHit {
    Close,
    Primary,
    Secondary,
    /// The editable username field.
    Username,
    /// The password's Show/Hide toggle.
    Reveal,
    Body,
}

/// The bubble's layout (window CSS px) under the key icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BubbleLayout {
    pub rect: Rect,
    pub title: Rect,
    pub close: Rect,
    /// Username / password rows: label column and value column (the
    /// username value is an editable field).
    pub user_label: Rect,
    pub user_value: Rect,
    pub pass_label: Rect,
    pub pass_value: Rect,
    /// "Show"/"Hide" toggle at the password row's end.
    pub reveal: Rect,
    pub primary: Rect,
    pub secondary: Rect,
}

/// Bubble width.
pub const BUBBLE_W: f32 = 320.0;

impl BubbleLayout {
    /// Under `icon` (the omnibox key icon), right-aligned with it, inside a
    /// window `width` wide; `primary_w`/`secondary_w` are the button label
    /// widths.
    pub fn new(icon: Rect, width: f32, primary_w: f32, secondary_w: f32) -> BubbleLayout {
        let w = BUBBLE_W;
        let x = (icon.max_x() + 8.0 - w).min(width - w - 8.0).max(0.0);
        let rect = Rect::new(x, icon.max_y() + 8.0, w, 168.0);
        let pad = 16.0;
        let label_w = 80.0;
        let row = |y: f32| {
            (
                Rect::new(rect.x + pad, rect.y + y, label_w, 28.0),
                Rect::new(
                    rect.x + pad + label_w,
                    rect.y + y,
                    w - 2.0 * pad - label_w,
                    28.0,
                ),
            )
        };
        let (user_label, user_value) = row(52.0);
        let (pass_label, pass_row) = row(84.0);
        let reveal = Rect::new(pass_row.max_x() - 48.0, pass_row.y, 48.0, pass_row.height);
        let pass_value = Rect::new(
            pass_row.x,
            pass_row.y,
            (pass_row.width - reveal.width - 8.0).max(0.0),
            pass_row.height,
        );
        let bw = |t: f32| (t + 32.0).max(72.0);
        let primary = Rect::new(
            rect.max_x() - pad - bw(primary_w),
            rect.y + 124.0,
            bw(primary_w),
            32.0,
        );
        let secondary = Rect::new(
            primary.x - 8.0 - bw(secondary_w),
            primary.y,
            bw(secondary_w),
            32.0,
        );
        BubbleLayout {
            rect,
            title: Rect::new(rect.x + pad, rect.y + 12.0, w - 2.0 * pad - 32.0, 28.0),
            close: Rect::new(rect.max_x() - 40.0, rect.y + 12.0, 28.0, 28.0),
            user_label,
            user_value,
            pass_label,
            pass_value,
            reveal,
            primary,
            secondary,
        }
    }

    pub fn hit(&self, p: Point) -> Option<BubbleHit> {
        if !self.rect.contains(p) {
            return None;
        }
        Some(if self.close.contains(p) {
            BubbleHit::Close
        } else if self.primary.contains(p) {
            BubbleHit::Primary
        } else if self.secondary.contains(p) {
            BubbleHit::Secondary
        } else if self.user_value.contains(p) {
            BubbleHit::Username
        } else if self.reveal.contains(p) {
            BubbleHit::Reveal
        } else {
            BubbleHit::Body
        })
    }
}

// Credentials never reach debug output.

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Row {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Row({})", self.marker())
    }
}

impl std::fmt::Debug for Passwords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Passwords")
            .field("credentials", &self.credentials.len())
            .field("never", &self.never)
            .finish()
    }
}

impl std::fmt::Debug for RowKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RowKind::Entry => "Entry",
            RowKind::Datalist => "Datalist",
            RowKind::Credential { .. } => "Credential",
            RowKind::NewPassword => "NewPassword",
            RowKind::ManagePasswords => "ManagePasswords",
            RowKind::Address(_) => "Address",
            RowKind::ManageAddresses => "ManageAddresses",
        })
    }
}

impl std::fmt::Debug for SaveBubble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveBubble")
            .field("tab", &self.tab)
            .field("origin", &self.origin)
            .field("update", &self.update)
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PendingSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingSave")
            .field("tab", &self.tab)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lumen-autofill-{name}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn query(name: &str, value: &str) -> AutofillQuery {
        AutofillQuery {
            token: 1,
            anchor: Rect::new(10.0, 10.0, 200.0, 24.0),
            origin: "https://example.com".into(),
            name: name.into(),
            value: value.into(),
            entries: true,
            datalist: Vec::new(),
            login: None,
            address: None,
            trigger: Trigger::Click,
        }
    }

    #[test]
    fn entries_persist_rank_and_filter_by_prefix() {
        let dir = temp("entries");
        let path = dir.join("autocomplete.tsv");
        let store = AutocompleteStore::load(Some(path.clone()));
        let t = now_secs();
        store.record(&[("city".into(), "Paris".into())], t - 30);
        store.record(&[("city".into(), "Prague".into())], t - 20);
        store.record(&[("city".into(), "Paris".into())], t - 10);
        store.record(&[("q".into(), "tab\there\nnewline".into())], t);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("Paris"));
        let store = AutocompleteStore::load(Some(path));
        assert_eq!(
            store.suggestions("city", "p", 6),
            ["Paris", "Prague"],
            "most used first"
        );
        assert_eq!(store.suggestions("city", "PR", 6), ["Prague"]);
        assert_eq!(store.suggestions("q", "", 6), ["tab\there\nnewline"]);
        assert!(
            store.suggestions("other", "", 6).is_empty(),
            "keyed by name"
        );
        assert!(store.remove("city", "Paris"));
        assert_eq!(store.suggestions("city", "", 6), ["Prague"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Files of older versions (a clear line per entry; one encrypted line
    /// with all) are encrypted entry by entry when they are first read, and a
    /// damaged line loses only itself.
    #[test]
    fn older_entry_files_are_rewritten_and_damage_stays_small() {
        let dir = temp("older-entries");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("autocomplete.tsv");
        let t = now_secs();
        let clear = format!("city\tParis\t2\t{t}\nnonsense\ncity\tPrague\t1\t{t}\n");
        let whole = format!("e\t{}\n", encrypt(&clear).unwrap());
        for old in [clear, whole] {
            std::fs::write(&path, old).unwrap();
            let store = AutocompleteStore::load(Some(path.clone()));
            assert_eq!(store.suggestions("city", "", 6), ["Paris", "Prague"]);
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains("Paris"), "{text}");
            assert_eq!(text.lines().count(), 2);
        }
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[40..44].copy_from_slice(b"\xff\xffzz");
        std::fs::write(&path, bytes).unwrap();
        let store = AutocompleteStore::load(Some(path));
        assert_eq!(store.suggestions("city", "", 6), ["Prague"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn entry_store_is_bounded_and_expires() {
        let store = AutocompleteStore::in_memory();
        let pairs: Vec<(String, String)> = (0..MAX_ENTRIES + 10)
            .map(|i| ("n".to_owned(), format!("v{i}")))
            .collect();
        for (i, p) in pairs.iter().enumerate() {
            store.record(std::slice::from_ref(p), i as u64 + 1);
        }
        assert_eq!(store.len(), MAX_ENTRIES);
        assert!(
            store.suggestions("n", "v0", 100).iter().all(|v| v != "v0"),
            "oldest dropped"
        );
        let dir = temp("expiry");
        let path = dir.join("autocomplete.tsv");
        let old = now_secs() - RETENTION_SECS - 10;
        std::fs::write(
            &path,
            format!("a\told\t1\t{old}\na\tnew\t1\t{}\nbroken\n", now_secs()),
        )
        .unwrap();
        let store = AutocompleteStore::load(Some(path));
        assert_eq!(store.suggestions("a", "", 6), ["new"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn incognito_entries_never_touch_disk() {
        let dir = temp("incognito");
        let store = AutocompleteStore::in_memory();
        assert!(!store.persistent());
        store.record(&[("q".into(), "secret".into())], 1);
        assert_eq!(store.suggestions("q", "", 6), ["secret"]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_and_encrypted_file() {
        let blob = crate::sys::protect_data(b"hunter2").expect("protect");
        assert!(!blob.windows(7).any(|w| w == b"hunter2"));
        assert_eq!(
            crate::sys::unprotect_data(&blob).as_deref(),
            Some(&b"hunter2"[..])
        );
        assert_eq!(crate::sys::unprotect_data(b"garbage"), None);

        let dir = temp("passwords");
        let path = dir.join("passwords.tsv");
        let store = PasswordStore::load(Some(path.clone()));
        assert_eq!(
            store.offer("https://a.test", "alice", "pw1"),
            SaveOffer::Save
        );
        store.save("https://a.test", "alice", "pw1\t\\x", 10);
        store.add_never("https://b.test");
        assert_eq!(
            store.offer("https://a.test", "alice", "pw1\t\\x"),
            SaveOffer::Nothing
        );
        assert_eq!(
            store.offer("https://a.test", "alice", "pw2"),
            SaveOffer::Update
        );
        assert_eq!(store.offer("https://b.test", "x", "y"), SaveOffer::Nothing);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("pw1") && !text.contains("alice"),
            "the credential is encrypted: {text}"
        );
        // A line of the older format (clear username) loads, too, and is
        // rewritten encrypted.
        std::fs::write(
            &path,
            format!("{text}c\thttps://c.test\tcarol\t{}\t5\n", hex(&blob)),
        )
        .unwrap();
        let store = PasswordStore::load(Some(path.clone()));
        let old = store.for_origin("https://c.test");
        assert_eq!(
            (old[0].username.as_str(), old[0].password.as_str()),
            ("carol", "hunter2")
        );
        store.touch("https://c.test", "carol", 6);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("carol"));
        let store = PasswordStore::load(Some(path));
        assert_eq!(store.for_origin("https://c.test").len(), 1);
        let creds = store.for_origin("https://a.test");
        assert_eq!(creds.len(), 1);
        assert_eq!(
            (creds[0].username.as_str(), creds[0].password.as_str()),
            ("alice", "pw1\t\\x")
        );
        assert!(store.is_never("https://b.test"));
        assert!(store.remove("https://a.test", "alice"));
        assert!(store.for_origin("https://a.test").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rows_merge_entries_datalist_and_credentials() {
        let entries = AutocompleteStore::in_memory();
        entries.record(
            &[("b".into(), "Chrome".into()), ("b".into(), "Lynx".into())],
            1,
        );
        let stores = Stores {
            entries,
            passwords: PasswordStore::in_memory().into(),
            addresses: AddressStore::load(None).into(),
        };
        let mut q = query("b", "");
        q.datalist = vec![
            DatalistOption {
                value: "Chrome".into(),
                label: String::new(),
            },
            DatalistOption {
                value: "Edge".into(),
                label: "Microsoft Edge".into(),
            },
        ];
        let rows = build_rows(&q, &stores);
        let v: Vec<&str> = rows.iter().map(|r| r.value.as_str()).collect();
        assert_eq!(
            v,
            ["Lynx", "Chrome", "Edge"],
            "entries minus datalist values first"
        );
        let s = Suggestions::new(TabId(1), &q, rows, Instant::now());
        assert!(s.separator_before(1) && !s.separator_before(2));
        assert_eq!(
            s.marker(),
            "lumen-suggestions: Lynx|Chrome|Edge (Microsoft Edge)"
        );

        // Only suggestion equal to the typed text: nothing.
        let q = query("b", "Lynx");
        let only = build_rows(&q, &stores);
        assert!(only.is_empty());

        stores
            .passwords
            .save("https://example.com", "alice", "pw", 1);
        stores
            .passwords
            .save("https://example.com", "bob", "pw2", 2);
        let mut q = query("user", "a");
        q.login = Some(LoginRole::Username);
        let rows = build_rows(&q, &stores);
        let v: Vec<&str> = rows.iter().map(|r| r.value.as_str()).collect();
        assert_eq!(v, ["bob", "alice", "Manage passwords"]);
        let v: Vec<String> = rows.iter().map(Row::marker).collect();
        assert_eq!(v, ["[password]", "[password]", "[Manage passwords]"]);
        q.trigger = Trigger::Typing;
        let rows = build_rows(&q, &stores);
        assert_eq!(rows.len(), 2, "typing filters by username prefix");
    }

    #[test]
    fn address_fields_offer_saved_addresses_instead_of_entries() {
        use lumen_common::address::AddressField;
        let stores = Stores {
            entries: AutocompleteStore::in_memory(),
            passwords: PasswordStore::in_memory().into(),
            addresses: AddressStore::load(None).into(),
        };
        stores
            .entries
            .record(&[("who".into(), "Ada (entry)".into())], 1);
        let mut ada = Address::default();
        ada.add(AddressField::FullName, "Ada Lovelace".into());
        ada.add(AddressField::City, "London".into());
        ada.add(AddressField::Email, "ada@example.org".into());
        stores.addresses.save(ada.clone(), None, 1);
        let mut q = query("who", "a");
        q.address = Some(AddressField::FullName);
        let rows = build_rows(&q, &stores);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].value, "Ada Lovelace");
        assert_eq!(rows[0].label, "London, ada@example.org");
        assert!(rows[0].fill() == Some(("Ada Lovelace".into(), Fill::Address(ada))));
        assert!(rows[1].fill().is_none(), "the footer fills nothing");
        let s = Suggestions::new(TabId(1), &q, rows, Instant::now());
        assert_eq!(
            s.marker(),
            "lumen-suggestions: [address]|[Manage addresses]",
            "no personal data in markers"
        );
        // Nobody by that name: the field's own entries.
        q.value = "Ada (".into();
        assert_eq!(build_rows(&q, &stores)[0].value, "Ada (entry)");
    }

    #[test]
    fn save_offer_waits_for_a_successful_navigation() {
        use lumen_common::autofill::SubmittedCredential;
        let cred = SubmittedCredential {
            username: "alice".into(),
            password: "pw".into(),
            new_password: false,
        };
        let (a, b) = (TabId(1), TabId(2));
        let o = "https://a.test";
        let mut flow = SaveFlow::default();
        // Success: submit → commit → load finished shows the bubble once.
        flow.submitted(a, o, &cred, SaveOffer::Save);
        assert_eq!(flow.load_finished(a), None, "not before the commit");
        flow.committed(a);
        flow.login_form(a, "https://other.test");
        let bubble = flow.load_finished(a).expect("offer");
        assert!(bubble.open && !bubble.update);
        assert_eq!(bubble.title(), "Save password?");
        assert_eq!(bubble.buttons(), ("Save", "Never"));
        assert_eq!(
            bubble.marker(),
            "lumen-password-bubble: save https://a.test"
        );
        assert_eq!(flow.load_finished(a), None);
        // The tab closes while the navigation is under way.
        flow.submitted(a, o, &cred, SaveOffer::Save);
        flow.submitted(b, o, &cred, SaveOffer::Save);
        flow.sweep(|t| t == b);
        assert!(!flow.has(a) && flow.has(b));
        flow.failed(b);
        // The login form comes back: the sign-in failed.
        flow.submitted(a, o, &cred, SaveOffer::Update);
        flow.committed(a);
        flow.login_form(a, o);
        assert_eq!(flow.load_finished(a), None);
        // A failed load or an already saved credential: nothing.
        flow.submitted(b, o, &cred, SaveOffer::Save);
        flow.failed(b);
        flow.committed(b);
        assert_eq!(flow.load_finished(b), None);
        flow.submitted(b, o, &cred, SaveOffer::Nothing);
        assert!(!flow.has(b));
        // Update offers say so.
        flow.submitted(b, o, &cred, SaveOffer::Update);
        flow.committed(b);
        let bubble = flow.load_finished(b).unwrap();
        assert_eq!(
            (bubble.title(), bubble.buttons()),
            ("Update password?", ("Update", "Not now"))
        );
    }

    #[test]
    fn bubble_parts_are_hit_where_drawn() {
        let l = BubbleLayout::new(Rect::new(900.0, 44.0, 28.0, 28.0), 1280.0, 40.0, 40.0);
        let mid = |r: Rect| Point::new(r.x + r.width / 2.0, r.y + r.height / 2.0);
        assert_eq!(l.hit(mid(l.user_value)), Some(BubbleHit::Username));
        assert_eq!(l.hit(mid(l.reveal)), Some(BubbleHit::Reveal));
        assert_eq!(l.hit(mid(l.primary)), Some(BubbleHit::Primary));
        assert_eq!(l.hit(mid(l.secondary)), Some(BubbleHit::Secondary));
        assert_eq!(l.hit(mid(l.close)), Some(BubbleHit::Close));
        assert_eq!(l.hit(mid(l.pass_value)), Some(BubbleHit::Body));
        assert_eq!(l.hit(Point::new(0.0, 0.0)), None);
        assert!(
            l.pass_value.max_x() <= l.reveal.x,
            "the toggle does not cover the dots"
        );
        assert!(l.rect.max_x() <= 1280.0 - 8.0 + 0.01, "inside the window");
    }

    #[test]
    fn debug_output_hides_saved_credentials() {
        let store = PasswordStore::in_memory();
        store.save("https://a.test", "alice", "hunter2", 1);
        let bubble = SaveBubble {
            tab: TabId(1),
            origin: "https://a.test".into(),
            username: "alice".into(),
            password: "hunter2".into(),
            update: false,
            open: true,
        };
        let row = Row {
            value: "alice".into(),
            label: DOTS.into(),
            kind: RowKind::Credential {
                password: "hunter2".into(),
            },
        };
        for s in [
            format!("{store:?}"),
            format!("{:?}", store.all()),
            format!("{bubble:?}"),
            format!("{row:?}"),
        ] {
            assert!(!s.contains("hunter2") && !s.contains("alice"), "{s}");
        }
    }

    #[test]
    fn only_one_saved_credential_fills_on_load_and_never_in_incognito() {
        let store = PasswordStore::in_memory();
        let o = "https://a.test";
        assert!(store.fill_on_load(o, false).is_none());
        store.save(o, "alice", "pw", 1);
        assert_eq!(store.fill_on_load(o, false).unwrap().username, "alice");
        assert!(store.fill_on_load("https://b.test", false).is_none());
        assert!(store.fill_on_load(o, true).is_none());
        // Still listed for an explicit choice.
        assert_eq!(store.for_origin(o).len(), 1);
        store.save(o, "bob", "pw", 2);
        assert!(store.fill_on_load(o, false).is_none(), "ambiguous");
    }

    #[test]
    fn a_new_list_ignores_accepting_input() {
        let q = query("b", "");
        let rows = vec![Row {
            value: "a".into(),
            label: String::new(),
            kind: RowKind::Entry,
        }];
        let t = Instant::now();
        let mut s = Suggestions::new(TabId(1), &q, rows.clone(), t);
        let g = s.place(
            Rect::new(10.0, 100.0, 200.0, 24.0),
            Rect::new(0.0, 0.0, 800.0, 600.0),
            50.0,
        );
        let on_row = Point::new(g.rows[0].1.x + 5.0, g.rows[0].1.y + 5.0);
        let none = Modifiers::default();
        s.hover(Some(0));
        let early = t + ACCEPT_DELAY - Duration::from_millis(1);
        assert_eq!(s.press(&g, on_row, early), None);
        assert_eq!(
            s.key(&Key::Named(NamedKey::Enter), none, early),
            SuggestInput::TooEarly { pass: false }
        );
        assert_eq!(
            s.key(&Key::Named(NamedKey::Tab), none, early),
            SuggestInput::TooEarly { pass: true }
        );
        // New rows for the shown list do not start the delay again.
        s.update(&q, rows);
        let later = t + ACCEPT_DELAY;
        assert_eq!(s.press(&g, on_row, later), Some(0));
        assert_eq!(
            s.key(&Key::Named(NamedKey::Enter), none, later),
            SuggestInput::Accept {
                row: 0,
                pass: false
            }
        );
    }

    #[test]
    fn keys_move_wrap_accept_and_delete() {
        let q = query("b", "");
        let rows = vec![
            Row {
                value: "a".into(),
                label: String::new(),
                kind: RowKind::Entry,
            },
            Row {
                value: "b".into(),
                label: String::new(),
                kind: RowKind::Datalist,
            },
        ];
        let now = Instant::now();
        let mut s = Suggestions::new(TabId(1), &q, rows, now);
        let now = now + ACCEPT_DELAY;
        let none = Modifiers::default();
        let shift = Modifiers {
            shift: true,
            ..none
        };
        assert_eq!(
            s.key(&Key::Named(NamedKey::Enter), none, now),
            SuggestInput::Hide { pass: true }
        );
        assert_eq!(
            s.key(&Key::Named(NamedKey::ArrowDown), none, now),
            SuggestInput::Changed
        );
        assert_eq!(s.highlighted(), Some(0));
        assert_eq!(
            s.key(&Key::Named(NamedKey::Delete), shift, now),
            SuggestInput::Delete(0)
        );
        s.key(&Key::Named(NamedKey::ArrowDown), none, now);
        assert_eq!(
            s.key(&Key::Named(NamedKey::Delete), shift, now),
            SuggestInput::Pass,
            "datalist rows stay"
        );
        s.key(&Key::Named(NamedKey::ArrowDown), none, now);
        assert_eq!(s.highlighted(), Some(0), "wraps");
        s.key(&Key::Named(NamedKey::ArrowUp), none, now);
        assert_eq!(
            s.key(&Key::Named(NamedKey::Enter), none, now),
            SuggestInput::Accept {
                row: 1,
                pass: false
            }
        );
        assert_eq!(
            s.key(&Key::Named(NamedKey::Tab), none, now),
            SuggestInput::Accept { row: 1, pass: true }
        );
        assert_eq!(s.key(&Key::Character('x'), none, now), SuggestInput::Pass);
        assert_eq!(
            s.key(&Key::Named(NamedKey::Escape), none, now),
            SuggestInput::Hide { pass: false }
        );
        assert!(s.remove_row(1));
        assert_eq!(s.highlighted(), Some(0));
    }

    #[test]
    fn suggested_passwords_are_strong_and_differ() {
        let (a, b) = (suggest_password(), suggest_password());
        assert_ne!(a, b);
        for p in [a, b] {
            assert_eq!(p.len(), 15);
            assert!(
                p.bytes().any(|c| c.is_ascii_digit()) && p.bytes().any(|c| b"-_.:!".contains(&c))
            );
        }
    }

    #[test]
    fn list_opens_below_or_above_and_scrolls() {
        let q = query("b", "");
        let rows: Vec<Row> = (0..30)
            .map(|i| Row {
                value: format!("v{i}"),
                label: String::new(),
                kind: RowKind::Datalist,
            })
            .collect();
        let now = Instant::now();
        let mut s = Suggestions::new(TabId(1), &q, rows, now);
        let window = Rect::new(0.0, 0.0, 800.0, 600.0);
        let g = s.place(Rect::new(10.0, 100.0, 200.0, 24.0), window, 50.0);
        assert_eq!(g.rect.y, 124.0, "below the field");
        assert!(g.rect.height <= 320.0 && g.scrollbar);
        assert_eq!(g.rect.width, 200.0, "field width");
        let g = s.place(Rect::new(10.0, 560.0, 200.0, 24.0), window, 50.0);
        assert!(g.rect.max_y() <= 560.0 + 0.01, "above when no room below");
        for _ in 0..12 {
            s.key(&Key::Named(NamedKey::ArrowDown), Modifiers::default(), now);
        }
        let g = s.place(Rect::new(10.0, 100.0, 200.0, 24.0), window, 50.0);
        assert!(
            g.rows.iter().any(|&(i, _)| i == 11),
            "highlight kept visible"
        );
        let p = g.rows[0].1.origin();
        assert_eq!(
            Suggestions::row_at(&g, Point::new(p.x + 5.0, p.y + 5.0)),
            Some(g.rows[0].0)
        );
    }
}
