//! What to do about a script that runs and runs. Whoever runs an engine for
//! the user puts somebody in charge for its thread ([`set`]): the script may
//! go on for as long as the user wants to wait, and ends at once when the
//! page is to go. With nobody in charge there is a time limit.

use std::cell::RefCell;
use std::rc::Rc;

pub trait Patience {
    /// The page is about to go: what it still does is for nobody.
    fn leaving(&self) -> bool;
    /// The script has run for as long as a script should (again): whether it
    /// may go on.
    fn go_on(&self) -> bool;
    /// It is through.
    fn done(&self);
}

thread_local! {
    static IN_CHARGE: RefCell<Option<Rc<dyn Patience>>> = const { RefCell::new(None) };
}

/// Who decides on this thread from now on; whoever did before.
pub fn set(who: Option<Rc<dyn Patience>>) -> Option<Rc<dyn Patience>> {
    IN_CHARGE.with(|c| c.replace(who))
}

fn ask<R>(f: impl FnOnce(&dyn Patience) -> R) -> Option<R> {
    let who = IN_CHARGE.with(|c| c.borrow().clone())?;
    Some(f(&*who))
}

pub fn leaving() -> bool {
    ask(|p| p.leaving()).unwrap_or(false)
}

pub fn go_on() -> bool {
    ask(|p| p.go_on()).unwrap_or(false)
}

pub fn done() {
    ask(|p| p.done());
}
