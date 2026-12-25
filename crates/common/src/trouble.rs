//! What does not work in this Lumen for a reason outside of any page: said
//! once by the shell and once in the console of every document.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

type Listener = Box<dyn Fn(&str) + Send>;

struct Told {
    messages: Vec<String>,
    listener: Option<Listener>,
}

static TOLD: Mutex<Told> = Mutex::new(Told {
    messages: Vec::new(),
    listener: None,
});

/// `Told::messages.len()`, to look without the lock.
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Say `message`, if nobody said it before.
pub fn report(message: String) {
    let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    if told.messages.contains(&message) {
        return;
    }
    if let Some(listener) = &told.listener {
        listener(&message);
    }
    told.messages.push(message);
    COUNT.store(told.messages.len(), Ordering::Release);
}

/// What was reported after the first `seen` messages, which grows by that.
pub fn news(seen: &mut usize) -> Vec<String> {
    if COUNT.load(Ordering::Acquire) <= *seen {
        return Vec::new();
    }
    let told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    let news = told.messages[*seen..].to_vec();
    *seen = told.messages.len();
    news
}

/// Tell `listener` (one per process) everything from now on, from any thread.
pub fn listen(listener: impl Fn(&str) + Send + 'static) {
    let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
    told.listener = Some(Box::new(listener));
}
