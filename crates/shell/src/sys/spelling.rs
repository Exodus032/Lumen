//! The spell checker of Windows (`ISpellChecker`) in the languages the user
//! has set up. It lives on a thread of its own; who asks waits shortly.
//! Learned words are kept in the profile, not in the user's dictionary of
//! Windows.

use std::collections::HashSet;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use lumen_common::spelling::Spelling;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetUserDefaultLocaleName, GetUserPreferredUILanguages, IEnumSpellingError,
    ISpellChecker, ISpellCheckerFactory, LOCALE_SENGLISHDISPLAYNAME, MUI_LANGUAGE_NAME,
    SpellCheckerFactory,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IEnumString,
};
use windows::core::{HSTRING, PWSTR};

/// An answer that takes longer does not come.
const PATIENCE: Duration = Duration::from_millis(400);

/// Suggestions shown at most.
const MAX_SUGGESTIONS: usize = 5;

enum Ask {
    Check(String, Sender<Vec<Range<usize>>>),
    Suggest(String, Sender<Vec<String>>),
}

pub struct Speller {
    /// To its thread, once there was something to ask.
    asks: Mutex<Option<Sender<Ask>>>,
    /// Empty: those the user has set up in Windows.
    languages: Vec<String>,
    learned: Mutex<Learned>,
}

struct Learned {
    words: HashSet<String>,
    /// `None`: they are forgotten on exit.
    file: Option<PathBuf>,
}

/// The strings of `all`, at most `max`.
fn strings(all: &IEnumString, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < max {
        let mut one = [PWSTR::null()];
        // SAFETY: `one` is a live array of one element; the call gives a string
        // that is ours to free, or none.
        let got = unsafe { all.Next(&mut one, None) };
        if got.is_err() || one[0].is_null() {
            break;
        }
        // SAFETY: a null-terminated string from the call above, freed once.
        unsafe {
            out.extend(one[0].to_string());
            CoTaskMemFree(Some(one[0].as_ptr().cast()));
        }
    }
    out
}

/// The languages the user has set up, the one of the region first.
fn languages() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |units: &[u16]| {
        let name = String::from_utf16_lossy(units);
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
    };
    let mut locale = [0u16; 85];
    // SAFETY: the buffer has the length passed (LOCALE_NAME_MAX_LENGTH).
    let len = unsafe { GetUserDefaultLocaleName(&mut locale) };
    if let Some(units) = usize::try_from(len).ok().and_then(|n| locale.get(..n)) {
        add(units.strip_suffix(&[0]).unwrap_or(units));
    }
    let (mut count, mut len) = (0u32, 1024u32);
    let mut names = [0u16; 1024];
    // SAFETY: the buffer has the length passed; the names come one after the
    // other, each with a zero behind it.
    let known = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            Some(PWSTR(names.as_mut_ptr())),
            &mut len,
        )
    };
    if known.is_ok() {
        names.split(|&u| u == 0).for_each(&mut add);
    }
    out
}

fn factory() -> windows::core::Result<ISpellCheckerFactory> {
    // SAFETY: a documented in-process COM class; COM is initialized on this
    // thread.
    unsafe { CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER) }
}

/// `work` on a thread of its own with COM.
fn with_com<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let thread = std::thread::Builder::new()
        .name("lumen-spelling".to_owned())
        .stack_size(1 << 20)
        .spawn(move || {
            // SAFETY: paired with the call below, on this thread, after
            // everything COM on it is dropped.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = work();
            if com.is_ok() {
                // SAFETY: see above.
                unsafe { CoUninitialize() };
            }
            result
        });
    thread.ok()?.join().ok()
}

/// The languages Windows has a checker for: their tag and their name, by name.
pub fn available() -> &'static [(String, String)] {
    static ALL: OnceLock<Vec<(String, String)>> = OnceLock::new();
    ALL.get_or_init(|| {
        let tags = with_com(|| {
            let factory = factory().ok()?;
            // SAFETY: a call on a live object.
            let all = unsafe { factory.SupportedLanguages() }.ok()?;
            Some(strings(&all, 500))
        });
        let named = tags.flatten().unwrap_or_default().into_iter();
        let mut out: Vec<(String, String)> = named.map(|t| (t.clone(), name_of(&t))).collect();
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    })
}

/// What `tag` is called in the language of Windows' surface.
fn name_of(tag: &str) -> String {
    let mut name = [0u16; 128];
    // SAFETY: the string is live and null-terminated, the buffer has the length
    // passed.
    let len = unsafe {
        GetLocaleInfoEx(
            &HSTRING::from(tag),
            LOCALE_SENGLISHDISPLAYNAME,
            Some(&mut name),
        )
    };
    match usize::try_from(len) {
        Ok(len) if len > 1 => String::from_utf16_lossy(&name[..len - 1]),
        _ => tag.to_owned(),
    }
}

fn checkers(chosen: Vec<String>) -> windows::core::Result<Vec<ISpellChecker>> {
    let factory = factory()?;
    let mut out = Vec::new();
    let languages = if chosen.is_empty() {
        languages()
    } else {
        chosen
    };
    for language in languages {
        let tag = HSTRING::from(&language);
        // SAFETY: calls on a live object with a live string.
        unsafe {
            if factory.IsSupported(&tag)?.as_bool() {
                out.extend(factory.CreateSpellChecker(&tag));
            }
        }
    }
    Ok(out)
}

/// The UTF-16 ranges `checker` complains about.
fn errors(checker: &ISpellChecker, text: &HSTRING) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    // SAFETY: calls on live objects with a live string; each error is owned by
    // the variable it is written to.
    unsafe {
        let Ok(all): Result<IEnumSpellingError, _> = checker.Check(text) else {
            return out;
        };
        loop {
            let mut one = None;
            if all.Next(&mut one).is_err() {
                break;
            }
            let Some(error) = one else { break };
            if let (Ok(start), Ok(len)) = (error.StartIndex(), error.Length()) {
                out.push((start, start + len));
            }
        }
    }
    out
}

/// What no checker knows, as bytes of `text`.
fn check(checkers: &[ISpellChecker], text: &str) -> Vec<Range<usize>> {
    let wide = HSTRING::from(text);
    let mut wrong: Option<Vec<(u32, u32)>> = None;
    for checker in checkers {
        let here = errors(checker, &wide);
        wrong = Some(match wrong {
            None => here,
            Some(before) => before.into_iter().filter(|w| here.contains(w)).collect(),
        });
        if wrong.as_ref().is_some_and(Vec::is_empty) {
            break;
        }
    }
    let wrong = wrong.unwrap_or_default();
    let mut out = Vec::with_capacity(wrong.len());
    let mut units = 0u32;
    let mut chars = text.char_indices().peekable();
    // (In order: one walk through the text finds all their bytes.)
    let mut byte_at = |unit: u32| {
        while units < unit
            && let Some((_, c)) = chars.next()
        {
            units += c.len_utf16() as u32;
        }
        chars.peek().map_or(text.len(), |c| c.0)
    };
    for (start, end) in wrong {
        let start = byte_at(start);
        out.push(start..byte_at(end));
    }
    out
}

fn serve(asks: &Receiver<Ask>, mut languages: Vec<String>) {
    let mut known: Option<Vec<ISpellChecker>> = None;
    for ask in asks {
        // (The dictionaries are loaded for the first word.)
        let checkers = known.get_or_insert_with(|| {
            checkers(std::mem::take(&mut languages)).unwrap_or_else(|e| {
                eprintln!("lumen: spelling: {e}");
                Vec::new()
            })
        });
        match ask {
            Ask::Check(text, reply) => {
                let _ = reply.send(check(checkers, &text));
            }
            Ask::Suggest(word, reply) => {
                let wide = HSTRING::from(&word);
                let mut out: Vec<String> = Vec::new();
                for checker in checkers.iter() {
                    // SAFETY: a call on a live object with a live string.
                    if let Ok(all) = unsafe { checker.Suggest(&wide) } {
                        for s in strings(&all, MAX_SUGGESTIONS) {
                            if s != word && !out.contains(&s) {
                                out.push(s);
                            }
                        }
                    }
                }
                out.truncate(MAX_SUGGESTIONS);
                let _ = reply.send(out);
            }
        }
    }
}

fn start(languages: Vec<String>) -> Option<Sender<Ask>> {
    let (asks, asked) = channel();
    let spawned = std::thread::Builder::new()
        .name("lumen-spelling".to_owned())
        .stack_size(1 << 20)
        .spawn(move || {
            // SAFETY: paired with the call below, on this thread, after
            // everything COM on it is dropped.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            serve(&asked, languages);
            if com.is_ok() {
                // SAFETY: see above.
                unsafe { CoUninitialize() };
            }
        });
    spawned.is_ok().then_some(asks)
}

impl Speller {
    /// `file`: where learned words are written down, one per line.
    /// `languages`: those to check in; none: what is set up in Windows.
    pub fn new(file: Option<PathBuf>, languages: Vec<String>) -> Speller {
        let text = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok());
        let words = text.unwrap_or_default();
        Speller {
            asks: Mutex::default(),
            languages,
            learned: Mutex::new(Learned {
                words: words.lines().map(str::to_owned).collect(),
                file,
            }),
        }
    }

    fn ask<T>(&self, ask: impl FnOnce(Sender<T>) -> Ask) -> Option<T> {
        let (reply, answer) = channel();
        let mut asks = self.asks.lock().unwrap_or_else(PoisonError::into_inner);
        if asks.is_none() {
            *asks = start(self.languages.clone());
        }
        asks.as_ref()?.send(ask(reply)).ok()?;
        drop(asks);
        answer.recv_timeout(PATIENCE).ok()
    }
}

impl Spelling for Speller {
    fn check(&self, text: &str) -> Vec<Range<usize>> {
        let mut wrong = self
            .ask(|reply| Ask::Check(text.to_owned(), reply))
            .unwrap_or_default();
        let learned = self.learned.lock().unwrap_or_else(PoisonError::into_inner);
        wrong.retain(|r| {
            text.get(r.clone())
                .is_some_and(|w| !learned.words.contains(w))
        });
        wrong
    }

    fn suggestions(&self, word: &str) -> Vec<String> {
        self.ask(|reply| Ask::Suggest(word.to_owned(), reply))
            .unwrap_or_default()
    }

    fn learn(&self, word: &str) {
        let mut learned = self.learned.lock().unwrap_or_else(PoisonError::into_inner);
        if word.contains(['\r', '\n']) || !learned.words.insert(word.to_owned()) {
            return;
        }
        let Some(file) = &learned.file else { return };
        let mut words: Vec<&str> = learned.words.iter().map(String::as_str).collect();
        words.sort_unstable();
        let text = words.join("\n") + "\n";
        if let Err(e) = crate::settings::write_atomic(file, text) {
            eprintln!("lumen: dictionary: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_have_names() {
        for (tag, name) in available() {
            assert!(!tag.is_empty() && !name.is_empty());
        }
    }

    #[test]
    fn unknown_words_are_found_until_learned() {
        let dir = std::env::temp_dir().join(format!("lumen-spelling-{}", std::process::id()));
        let file = dir.join("dictionary.txt");
        let speller = Speller::new(Some(file.clone()), Vec::new());
        // (The first question loads the dictionaries; a computer may have
        // none.)
        let text = "\u{1f600} xqzvbnkw";
        let mut wrong = Vec::new();
        for _ in 0..50 {
            wrong = speller.check(text);
            if !wrong.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if wrong.is_empty() {
            return;
        }
        assert_eq!(&text[wrong[0].clone()], "xqzvbnkw");
        speller.learn("xqzvbnkw");
        assert!(speller.check(text).is_empty());
        assert!(Speller::new(Some(file), Vec::new()).check(text).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
