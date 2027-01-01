//! What the blocker tells a page about the elements to hide
//! ([`crate::net::Fetcher::hidden`]). Requests it stops where they leave;
//! the page has no say in that.

use std::sync::Arc;

/// Message of a request the blocker stopped (Chrome's name for it).
pub const REFUSAL: &str = "net::ERR_BLOCKED_BY_CLIENT";

/// What is hidden in one document.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hidden {
    /// Style rules for its site.
    pub css: String,
    /// Selectors CSS cannot express (`lumen_blocker::procedural`).
    pub steps: Vec<String>,
    /// Runs before any script of the document.
    pub script: String,
    /// Inline scripts with one of these texts (or `/expressions/`) do not run.
    pub dropped: Vec<String>,
    /// The rules for every site, if they are for this one, too…
    pub everywhere: Option<Arc<Everywhere>>,
    /// …but for these selectors of theirs.
    pub lifted: Vec<String>,
}

/// What is the same for the documents of every site.
#[derive(Debug, PartialEq, Eq)]
pub struct Everywhere {
    /// Another one after an update.
    pub number: u64,
    /// Style rules, a line each.
    pub css: Arc<str>,
    /// Which names have rules of their own (`lumen_blocker::names::Names`),
    /// found by [`crate::net::Fetcher::hidden_by_name`].
    pub names: Arc<[u8]>,
}
