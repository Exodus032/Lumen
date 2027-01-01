//! The blocker at the door: every request of a page is asked about here, hop
//! by hop, before its cache entry is looked up or anything leaves. This is
//! the browser's process; a page's own has no say.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_blocker::rule::kind;
use lumen_blocker::stand_in::StandIn;
use lumen_blocker::{Blocker, Verdict};
use lumen_common::blocking::REFUSAL;
use lumen_common::net::{Client, Destination, Initiator, Request, Response};
use lumen_common::permissions::{PermissionName, PermissionStore};
use lumen_common::prefs::EnginePrefs;
use lumen_common::{Error, Result, Url};
use url::Position;

/// Pages whose blocked requests are counted.
const PAGES: usize = 64;

pub(crate) struct Shield {
    blocker: Arc<Blocker>,
    /// Where the user switched it off or on.
    sites: Arc<PermissionStore>,
    prefs: Arc<EnginePrefs>,
    /// Blocked requests by page, the latest page last.
    counts: Mutex<VecDeque<(String, u32)>>,
}

impl Shield {
    pub fn new(
        blocker: Arc<Blocker>,
        sites: Arc<PermissionStore>,
        prefs: Arc<EnginePrefs>,
    ) -> Shield {
        Shield {
            blocker,
            sites,
            prefs,
            counts: Mutex::default(),
        }
    }

    pub fn blocker(&self) -> &Arc<Blocker> {
        &self.blocker
    }

    /// Whether the user wants it on the site of `top`.
    fn is_on(&self, top: &Url) -> bool {
        let usual = self.prefs.get().block_ads;
        matches!(top.scheme(), "http" | "https")
            && self.sites.switched(top, PermissionName::Ads, usual)
    }

    fn counts(&self) -> MutexGuard<'_, VecDeque<(String, u32)>> {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self, top: &Url) {
        let page = &top[..Position::AfterQuery];
        let mut counts = self.counts();
        if let Some((_, n)) = counts.iter_mut().rfind(|(p, _)| p == page) {
            *n += 1;
            return;
        }
        if counts.len() == PAGES {
            counts.pop_front();
        }
        counts.push_back((page.to_owned(), 1));
    }

    /// How many requests the page at `top` has lost since it loaded.
    pub fn blocked_on(&self, top: &Url) -> u32 {
        let page = &top[..Position::AfterQuery];
        let counts = self.counts();
        counts.iter().rfind(|(p, _)| p == page).map_or(0, |c| c.1)
    }

    /// A tab goes to `url`: it counts from nothing.
    fn begin(&self, url: &Url) {
        let page = &url[..Position::AfterQuery];
        self.counts().retain(|(p, _)| p != page);
    }

    /// What becomes of a request of `kinds` by `page` to `url`.
    fn ask(
        &self,
        url: &Url,
        kinds: u32,
        page: &Url,
        top: &Url,
    ) -> Result<Option<&'static StandIn>> {
        if !self.is_on(top) {
            return Ok(None);
        }
        let verdict = match self.blocker.list() {
            Some(list) => list.check(url, kinds, page, top),
            None => Verdict::Goes,
        };
        if verdict != Verdict::Goes {
            if *crate::LOG_REQUESTS {
                eprintln!("net blocked {url} by {page}");
            }
            self.count(top);
        }
        match verdict {
            Verdict::Goes => Ok(None),
            Verdict::Replaced(with) => Ok(Some(with)),
            Verdict::Blocked => Err(Error::Blocked(REFUSAL.to_owned())),
        }
    }

    /// Whether `request` may go to `url` (its own, or where it was sent on
    /// to); a file to answer it with instead.
    pub fn check(&self, request: &Request, url: &Url) -> Result<Option<&'static StandIn>> {
        // (What the user opens, and what the browser wants for itself.)
        if request.destination == Destination::Document {
            if url == &request.url {
                self.begin(url);
            }
            return Ok(None);
        }
        let (Initiator::Origin(source), Some(top)) = (&request.initiator, &request.top_level)
        else {
            return Ok(None);
        };
        let page = page_of(&source.origin, request.referrer.as_ref(), top);
        self.ask(url, kinds(request), page.as_ref().unwrap_or(top), top)
    }

    /// The same for a WebSocket.
    pub fn check_socket(&self, client: &Client, url: &Url) -> Result<()> {
        let Initiator::Origin(source) = &client.initiator else {
            return Ok(());
        };
        let page = page_of(&source.origin, Some(&client.url), &client.top_level);
        let page = page.as_ref().unwrap_or(&client.top_level);
        self.ask(url, kind::SOCKET, page, &client.top_level)
            .map(drop)
    }

    /// The policies the document `response` gets.
    pub fn add_policies(&self, request: &Request, response: &mut Response) {
        if !request.destination.is_navigation() {
            return;
        }
        if request.destination == Destination::Document && response.url != request.url {
            self.begin(&response.url);
        }
        let top = request.top_level.as_ref().unwrap_or(&response.url);
        if self.is_on(top)
            && let Some(list) = self.blocker.list()
        {
            let policies = list.policies(&response.url).into_iter();
            response
                .headers
                .extend(policies.map(|p| ("content-security-policy".to_owned(), p)));
        }
    }

    /// Whether the page at `opener` may not open a window with `url`.
    pub fn blocks_popup(&self, url: &Url, opener: &Url) -> bool {
        let list = self.blocker.list().filter(|_| self.is_on(opener));
        let blocked = list.is_some_and(|list| list.blocks_popup(url, opener));
        if blocked {
            self.count(opener);
        }
        blocked
    }

    pub fn hidden(&self, page: &Url, top: &Url) -> Option<lumen_common::blocking::Hidden> {
        let list = self.blocker.list().filter(|_| self.is_on(top))?;
        Some(list.hidden(page, top))
    }

    pub fn hidden_by_name(&self, page: &Url, top: &Url, names: &[u32]) -> String {
        match self.blocker.list().filter(|_| self.is_on(top)) {
            Some(list) => list.hidden_by_name(page, names),
            None => String::new(),
        }
    }
}

/// The document that asks, as lists know it: one without an address of its
/// own (`about:blank`, a sandbox) is its creator's.
fn page_of(origin: &url::Origin, referrer: Option<&Url>, top: &Url) -> Option<Url> {
    let web = |u: &&Url| matches!(u.scheme(), "http" | "https");
    if let Some(referrer) = referrer.filter(web)
        && (referrer.origin() == *origin || !origin.is_tuple())
    {
        return (referrer != top).then(|| referrer.clone());
    }
    if !origin.is_tuple() {
        return None;
    }
    Url::parse(&origin.ascii_serialization())
        .ok()
        .filter(|u| web(&u))
}

/// What a request is for, in the words of the lists; more than one where that
/// is not known.
fn kinds(request: &Request) -> u32 {
    match request.destination {
        Destination::Document => kind::DOCUMENT,
        Destination::Frame => kind::FRAME | kind::OBJECT,
        Destination::Style => kind::STYLE,
        Destination::Image => kind::IMAGE,
        Destination::Script => kind::SCRIPT,
        Destination::Font => kind::FONT,
        Destination::Track => kind::OTHER,
        Destination::Other if request.unbounded => kind::MEDIA,
        Destination::Other if request.keepalive => kind::PING | kind::XHR,
        Destination::Other if request.unsafe_request => kind::XHR,
        Destination::Other => kind::OTHER | kind::PING,
    }
}
