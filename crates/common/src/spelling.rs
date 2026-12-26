//! Who knows how words are spelled: the shell puts somebody in charge
//! ([`install`]), the engines ask about what the user writes.

use std::ops::Range;
use std::sync::{Arc, PoisonError, RwLock};

pub trait Spelling: Send + Sync {
    /// The byte ranges of the words of `text` that no language in use knows,
    /// in order. Waits only shortly: nobody types meanwhile.
    fn check(&self, text: &str) -> Vec<Range<usize>>;
    /// What `word` could have been meant to be, the likeliest first.
    fn suggestions(&self, word: &str) -> Vec<String>;
    /// `word` is right from now on.
    fn learn(&self, word: &str);
}

static IN_CHARGE: RwLock<Option<Arc<dyn Spelling>>> = RwLock::new(None);

/// `None`: nothing is checked.
pub fn install(who: Option<Arc<dyn Spelling>>) {
    *IN_CHARGE.write().unwrap_or_else(PoisonError::into_inner) = who;
}

pub fn get() -> Option<Arc<dyn Spelling>> {
    IN_CHARGE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}
