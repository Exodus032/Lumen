//! Navigation: fetch → document → stylesheets → style → scripts → frame →
//! images → `load` → `LoadFinished`; error pages and `javascript:` URLs.
//! Same-document navigations are in `session`.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use encoding_rs::{Encoding, UTF_8};
use lumen_common::csp::{Csp, Directive, FetchCheck};
use lumen_common::dom::xml::is_xml_type;
use lumen_common::dom::{Document, ElementState, NodeId, xml_parse};
use lumen_common::fetch::check_local;
use lumen_common::geom::{Point, Size};
use lumen_common::layout::ImageMap;
use lumen_common::msg::{
    ConsoleLevel, ConsoleMessage, DownloadRequest, EngineCommand, EngineEvent, LoadKind, PostData,
    SessionEntry,
};
use lumen_common::net::{
    CacheMode, Client, Destination, FetchTiming, Initiator, Method, ReferrerPolicy, Request,
    Response, Source, Tainting, is_internal_page,
};
use lumen_common::net_error::NetCode;
use lumen_common::script::{DomEvent, EventTarget, NavigationTiming};
use lumen_common::security::{DocSecurity, PermissionsPolicy, Sandbox};
use lumen_common::site;
use lumen_common::style::{MediaContext, StyleInput, Stylesheet};
use lumen_common::text::FontScope;
use lumen_common::{Error, Origin, Url, external};

use crate::css::{self, SheetDecl};
use crate::docs;
use crate::downloads::Diverted;
use crate::engine::{Content, Engine};
use crate::forms;
use crate::frames::FrameMessage;
use crate::framing;
use crate::group::OpenerPolicy;
use crate::host::Reservation;
use crate::load::{Jobs, Load};
use crate::loader::{Asker, FetchCx};
use crate::scripts::{self, FragmentMarks, ParserRun};
use crate::session::{fragment_element, without_fragment};
use crate::state::{DocParts, DocState, SheetSource, Task};
use crate::viewer::Viewer;
use crate::windows::Seat;

/// How often a page is tried again while there is no internet.
const OFFLINE_RETRY: Duration = Duration::from_secs(5);

/// A navigation whose response is awaited.
pub(crate) struct Navigation {
    url: Url,
    initiator: Initiator,
    entry: SessionEntry,
    /// The entry comes back as the user left it.
    restored: bool,
    /// For the subresources.
    cache: CacheMode,
    /// `view-source:`: the URL whose source is shown.
    view_source: Option<Url>,
    /// The page started this while it was loading itself (a redirect by
    /// script): nobody will use what it still does.
    pub(crate) redirect: bool,
    kind: LoadKind,
    /// Where it came from, and how much of that its document learns.
    referrer: Option<(Url, ReferrerPolicy)>,
    /// The response became a file.
    diverted: Arc<Mutex<Option<Diverted>>>,
}

/// A document request of a frame that was answered, on its way to the engine
/// that shows the document.
pub(crate) struct Arrival {
    nav: Navigation,
    fetched: Fetched,
    /// [`Engine::navigation_start`] and [`Engine::asked_at`].
    start: Instant,
    asked_at: Instant,
    /// [`Engine::push_from`].
    push_from: Option<lumen_common::msg::FramePoint>,
    /// A frame's, for its parent: its browsing context, and where the engine
    /// goes (`None`: the parent runs it).
    pub(crate) place: crate::group::Place,
    pub(crate) there: Option<Reservation>,
    /// … or which document of another process it shows.
    pub(crate) abroad: Option<u64>,
}

impl Arrival {
    /// For the process it goes to.
    pub(crate) fn journey(&mut self) -> crate::abroad::Journey {
        crate::abroad::Journey {
            initiator: self.nav.initiator.clone(),
            fragment: self.nav.url.fragment().map(str::to_owned),
            from: self.push_from.take().map(Box::new),
        }
    }
}

/// The answer to a document request, when it was here, and how it came.
pub(crate) type Fetched = (lumen_common::Result<Response>, Instant, Option<FetchTiming>);

/// One style sheet fetch of a load, with its import tree.
pub(crate) enum SheetJob {
    Tree(Asker, Url, Vec<String>),
    Imports(Arc<dyn Stylesheet>, Vec<String>),
}

/// A parsed document whose style sheets are being fetched.
pub(crate) struct Unstyled {
    /// The empty document its frame begins with.
    empty: bool,
    doc: Document,
    images: ImageMap,
    title: Option<String>,
    /// Its scripts, on their way.
    scripts: Box<ParserRun>,
    pdf: Option<Box<crate::pdf::PdfView>>,
    viewer: Option<Box<Viewer>>,
    scripting: bool,
    encoding: &'static Encoding,
    cx: FetchCx,
    pattern_misses: Vec<forms::PatternMiss>,
    /// The sheets in document order, as far as they are here.
    sources: Vec<SheetSource>,
    /// Sheets not here yet.
    missing: usize,
    refresh_header: Option<String>,
    restored: bool,
    entry: SessionEntry,
    timing: NavigationTiming,
}

impl Unstyled {
    pub(crate) fn waiting(&self) -> bool {
        self.missing > 0
    }

    /// The fetch for `sources[index]` ended: a link's sheets, or what a
    /// `<style>` sheet imports (which comes before it).
    pub(crate) fn sheet_arrived(&mut self, index: usize, sheets: Vec<Arc<dyn Stylesheet>>) {
        self.missing -= 1;
        let source = &mut self.sources[index];
        let own = std::mem::replace(&mut source.sheets, sheets);
        source.sheets.extend(own);
        source.failed = source.sheets.is_empty();
    }
}

/// A freshly built document before styling.
struct Built {
    doc: Document,
    /// Images already decoded while building (image documents).
    images: ImageMap,
    /// Title to report instead of `Document::title`.
    title: Option<String>,
    /// Parsed from HTML or XML (scripts may run).
    html: bool,
    /// File line of each inline `<script>` (JavaScript enabled only).
    script_lines: HashMap<NodeId, u32>,
    /// The PDF viewer's state (PDF responses).
    pdf: Option<Box<crate::pdf::PdfView>>,
    viewer: Option<Box<Viewer>>,
}

impl Engine {
    pub(crate) fn navigate(
        &mut self,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
    ) {
        // (What a frame is to show may be told with it.)
        self.receive_inbox();
        let entry = self.next_entry.take().unwrap_or_default();
        let replaces = std::mem::take(&mut self.replaces);
        let from = (!replaces && kind == LoadKind::Normal && self.frame_parent.is_some())
            .then(|| self.entry_left_by(&url))
            .flatten();
        // The parent does not know who made a frame's document, whose
        // policies one without an address has.
        let initiator = match &self.document_initiator {
            Some(own)
                if kind == LoadKind::ScriptReload
                    && self.frame_parent.is_some()
                    && matches!(url.scheme(), "about" | "blob" | "data") =>
            {
                own.clone()
            }
            _ => initiator,
        };
        if url.scheme() == "javascript" {
            if self.empty.is_some() {
                // (`open('javascript:…')` runs in the empty document.)
                self.opening = None;
                self.show_empty();
            }
            match initiator {
                // Typed by the user: for the page they are looking at.
                Initiator::Browser if self.frame_parent.is_none() => self.run_javascript_url(&url),
                _ => self.script_url_from(&url, &initiator),
            }
            return;
        }
        // Refused before it starts: the current document stays.
        if let Err(error) = check_local(&initiator, &url, self.destination()) {
            self.opening = None;
            self.console_error(error.to_string());
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
            return;
        }
        if external::is_external(&url) {
            self.open_elsewhere(url, kind, initiator);
            return;
        }
        if (post.is_some() || !self.stays_within(&url, kind, &entry)) && !self.may_go_to(&url, kind)
        {
            return;
        }
        // The shell counts on the latest navigation only: one that has not
        // committed yet is over, also when this one stays in the document.
        if matches!(self.load, Some(Load::Document(..))) {
            self.abort_load();
        }
        // A POST is never a same-document navigation.
        let same_document = post.is_none()
            && match kind {
                LoadKind::Normal => self.navigate_fragment(&url, &entry),
                LoadKind::Traverse => self.traverse(&url, &entry),
                LoadKind::Reload | LoadKind::HardReload | LoadKind::ScriptReload => false,
            };
        if same_document {
            if let Some(state) = self.state() {
                state.borrow_mut().note_entry(from.is_some());
            }
            return;
        }
        self.push_from = from.or_else(|| self.from_elsewhere.take());
        let redirect = self.loading.is_some() && initiator != Initiator::Browser && !self.touched();
        self.abort_load();
        self.emit(EngineEvent::LoadStarted { url: url.clone() });
        self.loading = Some(url.clone());
        self.navigation_start = Instant::now();
        self.asked_at = self.opening.take().unwrap_or(self.navigation_start);
        self.start_load(url, kind, post, initiator, entry, redirect);
        self.advance_load();
    }

    /// Where going back from `url`, which this frame navigates to, leads: the
    /// document it shows, unless that is the empty one it began with, still
    /// loads (and the user has not just acted), or is the one at `url`.
    fn entry_left_by(&self, url: &Url) -> Option<lumen_common::msg::FramePoint> {
        let state = self.state()?;
        let st = state.borrow();
        let leaves = !st.empty && *url != st.doc.url && (st.completely_loaded || st.activation());
        leaves.then(|| st.point.clone()).flatten()
    }

    /// End the load in flight as cancelled (Stop, superseding Navigate):
    /// pending background fetches are dropped, the shell keeps its frame.
    pub(crate) fn abort_load(&mut self) {
        self.parser_stops();
        self.load = None;
        let Some(url) = self.loading.take() else {
            return;
        };
        self.awaiting_images = false;
        self.frames_deadline = None;
        if let Some(state) = self.state() {
            state.borrow_mut().loader.cancel();
        }
        if !self.shutting_down() {
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
        }
    }

    /// Evaluate a `javascript:` URL in the current document (no-op without
    /// a scriptable document).
    pub(crate) fn run_javascript_url(&mut self, url: &Url) {
        if !self.state().is_some_and(|s| s.borrow().scripting) {
            return;
        }
        self.with_activation(|engine| engine.with_script(|ctx| ctx.run_javascript_url(url)));
    }

    /// The page navigates itself to a `javascript:` URL, if its policies let
    /// it.
    pub(crate) fn run_own_script_url(&mut self, url: &Url) {
        let allowed = self.state().is_some_and(|s| {
            let state = s.borrow();
            let doc = &state.doc;
            state.scripting
                && doc
                    .csp
                    .as_ref()
                    .is_none_or(|csp| csp.allows_script_url(url, doc.url.as_str()))
        });
        if allowed {
            self.with_script(|ctx| ctx.run_javascript_url(url));
        }
    }

    /// Another window (`initiator`) navigates this one to a `javascript:`
    /// URL. It runs only if the document showing now has the initiator's
    /// origin; nothing else of the navigation remains.
    pub(crate) fn script_url_from(&mut self, url: &Url, initiator: &Initiator) {
        let same_origin = matches!(initiator, Initiator::Origin(origin) if self
            .state()
            .is_some_and(|s| *origin == s.borrow().doc.origin()));
        if url.scheme() == "javascript" && same_origin {
            self.run_own_script_url(url);
        }
    }

    /// The restrictions of the documents loaded here.
    pub(crate) fn document_sandbox(&self) -> Sandbox {
        self.frame_parent
            .as_ref()
            .map_or(self.sandbox, |p| p.container.sandbox)
    }

    /// What the policies of the document this frame is in, and those of the
    /// form being submitted, ask of the navigation to `url` (upgraded here
    /// if they say so).
    pub(crate) fn navigation_checks(
        &self,
        url: &mut Url,
        kind: LoadKind,
        initiator: &Initiator,
    ) -> Vec<FetchCheck> {
        let mut checks = Vec::new();
        if let Some(parent) = &self.frame_parent
            && let Some(csp) = &parent.container.csp
            && url.scheme() != "about"
        {
            if let Some(secure) = csp.upgraded(url) {
                *url = secure;
            }
            let mut check = FetchCheck::new(csp.clone(), parent.container.directive);
            check.source.0 = self
                .frame_referrer
                .as_ref()
                .map_or_else(String::new, |r| r.to_string());
            checks.push(check);
        }
        if let Initiator::Origin(source) = initiator
            && let Some(document) = &source.form
            && kind == LoadKind::Normal
            && let Some(csp) = &source.csp
        {
            let mut check = FetchCheck::new(csp.clone(), Directive::FormAction);
            check.source.0 = document.to_string();
            checks.push(check);
        }
        checks
    }

    /// The content security policies of the document `response` becomes: its
    /// own, or its creator's when it has no address of its own.
    pub(crate) fn document_csp(&self, response: &Response, initiator: &Initiator) -> Option<Csp> {
        let url = &response.url;
        let container = self
            .frame_parent
            .as_ref()
            .and_then(|p| p.container.csp.as_ref());
        let creator = match (url.scheme(), initiator) {
            ("about", _) if url.path() == "srcdoc" => container,
            // (A local file's frames are not told by their initiator.)
            ("about" | "blob" | "data", Initiator::LocalFile) => container,
            ("about" | "blob" | "data", _) => initiator.csp(),
            _ => return Csp::of_response(&response.headers, url, response.status),
        };
        creator.map(|csp| csp.inherited())
    }

    /// Who the document loaded from `url` is; `policy`: its
    /// `Permissions-Policy` header, `restrictions`: of its `sandbox`
    /// directive.
    pub(crate) fn document_security(
        &self,
        url: &Url,
        initiator: &Initiator,
        policy: Option<&str>,
        restrictions: Sandbox,
    ) -> DocSecurity {
        let container = self.frame_parent.as_ref().map(|p| &p.container);
        let sandbox = self.document_sandbox() | restrictions;
        let origin = if sandbox.contains(Sandbox::ORIGIN) {
            Origin::new_opaque()
        } else if url.scheme() == "about" && !is_internal_page(url) {
            // `about:blank` belongs to whoever navigated here, `srcdoc` to
            // the document the frame is in.
            match (initiator, container) {
                (_, Some(c)) if url.path() == "srcdoc" => c.parent.origin.clone(),
                (Initiator::Origin(source), _) => source.origin.clone(),
                // A blank frame of a local file.
                (Initiator::LocalFile, Some(c)) if !c.parent.origin.is_tuple() => {
                    c.parent.origin.clone()
                }
                _ => Origin::new_opaque(),
            }
        } else {
            url.origin()
        };
        let policy = match container {
            Some(c) => c.policy(&origin, url, policy),
            None => PermissionsPolicy::top_level(&origin, policy),
        };
        DocSecurity {
            origin,
            sandbox,
            policy,
            isolated: false,
            secure: url.scheme() == "https" || self.inherits_secure(url, initiator),
            ancestors: container.map_or_else(Vec::new, |c| {
                let above = c.parent.ancestors.iter().cloned();
                std::iter::once(c.parent.origin.clone())
                    .chain(above)
                    .collect()
            }),
        }
    }

    /// Whether the document at `url`, which no server sent, comes from one
    /// over `https`: that of the frame it is in, or its `initiator`.
    fn inherits_secure(&self, url: &Url, initiator: &Initiator) -> bool {
        match (url.scheme(), &self.frame_parent) {
            ("about", Some(p)) if url.path() == "srcdoc" => p.container.parent.secure,
            ("about" | "blob" | "data", _) => initiator.is_secure(),
            _ => false,
        }
    }

    /// Whether the document of `response` is `crossOriginIsolated`.
    fn isolates(&self, response: &Response, own: &DocSecurity) -> bool {
        let Some(frame) = &self.frame_parent else {
            return OpenerPolicy::of_response(response) == OpenerPolicy::SameOriginIsolated;
        };
        // (Frames of other origins would need `allow`, and to agree.)
        let parent = &frame.container.parent;
        parent.isolated
            && parent.origin == own.origin
            && (response.url.scheme() == "about" || crate::group::embeds_carefully(response))
    }

    /// Request the document of a navigation; [`Self::advance_load`] takes it
    /// from there: document → style sheets → parser scripts → first frame.
    /// The loop finishes the load when the images are done.
    fn start_load(
        &mut self,
        url: Url,
        kind: LoadKind,
        post: Option<Arc<PostData>>,
        initiator: Initiator,
        mut entry: SessionEntry,
        redirect: bool,
    ) {
        if kind == LoadKind::Normal {
            // A new entry's.
            entry.state = None;
            entry.manual_scroll = false;
        }
        // Existing entries come back where the user left them (or where
        // the page puts them, `scrollRestoration = "manual"`), not at the
        // URL's fragment.
        let restored = match kind {
            LoadKind::Normal => false,
            LoadKind::Reload | LoadKind::HardReload | LoadKind::ScriptReload => {
                !entry.manual_scroll
            }
            LoadKind::Traverse => true,
        };
        // `cache` is for the subresources.
        let (document_cache, cache) = match kind {
            LoadKind::Normal => (CacheMode::Default, CacheMode::Default),
            LoadKind::Traverse => (CacheMode::Stored, CacheMode::Stored),
            LoadKind::Reload | LoadKind::ScriptReload => (CacheMode::Validate, CacheMode::Default),
            LoadKind::HardReload => (CacheMode::Reload, CacheMode::Reload),
        };
        // `view-source:<url>` fetches `<url>` and shows its source.
        let view_source = (url.scheme() == "view-source")
            .then(|| Url::parse(&url.as_str()["view-source:".len()..]).ok())
            .flatten()
            .filter(|inner| matches!(inner.scheme(), "http" | "https" | "file" | "data"));
        if url.scheme() == "view-source" && view_source.is_none() {
            self.fail(
                url,
                Error::Network("Invalid view-source URL".to_owned()),
                initiator,
            );
            return;
        }
        let mut fetch_url = view_source.clone().unwrap_or_else(|| url.clone());
        let checks = self.navigation_checks(&mut fetch_url, kind, &initiator);
        let mut request = Request::get(without_fragment(&fetch_url), self.destination());
        request.initiator = initiator.clone();
        request.checks = checks;
        request.cache = document_cache;
        // A top-level navigation is first-party to the site it loads (no
        // `top_level`); a frame document request keeps the top-level URL
        // and the parent as its referrer.
        request.top_level = self.frame_top.clone();
        request.cross_site_ancestor = self.cross_site_ancestor();
        let container = self.frame_parent.as_ref().map(|p| &p.container);
        request.sandboxed = container
            .map_or(self.sandbox, |c| c.sandbox)
            .contains(Sandbox::ORIGIN);
        // (The browser going back to a frame's document has no better one
        // than its parent.)
        if let Some((referrer, policy)) = initiator.referrer() {
            request.referrer = Some(referrer.clone());
            request.referrer_policy = *policy;
        } else if initiator == Initiator::Browser {
            request.referrer.clone_from(&self.frame_referrer);
        }
        if let Some(post) = &post {
            // Form submission (PLAN.md §9.2): never cached, Content-Type
            // and Referer of the submitting document.
            request.method = Method::Post;
            request.body = Some(post.body.clone());
            request.cache = CacheMode::NoStore;
            request
                .headers
                .push(("Content-Type".to_owned(), post.content_type.clone()));
        }
        let nav = Navigation {
            url,
            initiator,
            entry,
            restored,
            cache,
            view_source,
            redirect,
            kind,
            referrer: (request.referrer.clone()).map(|url| (url, request.referrer_policy)),
            diverted: Arc::default(),
        };
        if nav.url.scheme() == "about"
            && matches!(nav.url.path(), "srcdoc" | "blank")
            && self.frame_srcdoc.is_some()
        {
            // (`about:blank` starts with what the page wrote into it.)
            let body = match nav.url.path() {
                "blank" => self.frame_srcdoc.take(),
                _ => self.frame_srcdoc.clone(),
            }
            .unwrap_or_default();
            let response = Response {
                url: nav.url.clone(),
                status: 200,
                headers: vec![(
                    "Content-Type".to_owned(),
                    "text/html; charset=utf-8".to_owned(),
                )],
                body: body.as_bytes().to_vec(),
                tainting: Tainting::Basic,
            };
            self.document_arrived(nav, (Ok(response), Instant::now(), None));
            return;
        }
        if nav.view_source.is_none() {
            request.divert = Some(crate::downloads::divert(
                nav.diverted.clone(),
                !self.services.prefs.get().download_pdfs,
                post.is_none(),
            ));
        }
        let fetcher = self.services.fetcher.clone();
        let diverted = nav.diverted.clone();
        let jobs = Jobs::new(self.wake.clone(), move |()| {
            let mut response = fetcher.fetch(&request);
            if response == Err(Error::Diverted) {
                let mut slot = diverted.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(Diverted::Media(head)) =
                    slot.take_if(|d| matches!(d, Diverted::Media(_)))
                {
                    response = Ok(Response {
                        url: head.url,
                        status: head.status,
                        headers: head.headers,
                        body: Vec::new(),
                        tainting: head.tainting,
                    });
                }
            }
            (response, Instant::now(), fetcher.timing(&request))
        });
        jobs.push(0, ());
        self.load = Some(Load::Document(jobs, Box::new(nav)));
    }

    /// The empty document a same-origin frame begins with, for script that
    /// asks for its window before there is another one. Whether the frame has
    /// a realm now. (A load in flight goes on.)
    pub(crate) fn initial_document(&mut self) -> bool {
        let creator = match (&self.frame_parent, &self.empty) {
            (Some(parent), _) => Some(parent.creator.clone()),
            (None, creator) => creator.as_ref().map(|c| c.initiator.clone()),
        };
        if let Some(creator) = creator
            && matches!(self.content, Content::Blank)
        {
            let load = (self.load.take(), self.loading.take(), self.navigation_start);
            let (entry, opening) = (self.next_entry.take(), self.opening.take());
            let srcdoc = self.frame_srcdoc.replace(Arc::from(""));
            let timings = std::mem::take(&mut self.resource_timings);
            let notes = std::mem::take(&mut self.resource_notes);
            self.initial = true;
            let url = Url::parse("about:blank").expect("valid URL");
            self.navigate(url, LoadKind::Normal, None, creator);
            // (Nothing is fetched. A stage at a time while commands wait.)
            while self.load.is_some() {
                self.advance_load();
            }
            self.initial = false;
            self.awaiting_images = false;
            (self.load, self.loading, self.navigation_start) = load;
            (self.next_entry, self.opening) = (entry, opening);
            self.frame_srcdoc = srcdoc;
            self.resource_timings = timings;
            self.resource_notes = notes;
        }
        self.ensure_context()
    }

    /// Go on with a document another engine of this frame asked for.
    pub(crate) fn continue_load(&mut self, arrival: Arrival) {
        // (Meanwhile the frame was sent somewhere else, or written to: what was
        // asked for before that does not come.)
        let went_on = self.state().is_some_and(|s| !s.borrow().empty);
        if self.loading.is_some() || went_on {
            return;
        }
        self.loading = Some(arrival.nav.url.clone());
        self.navigation_start = arrival.start;
        self.asked_at = arrival.asked_at;
        self.push_from = arrival.push_from;
        // (Its place was found: this engine is there.)
        self.commit_response(arrival.nav, arrival.fetched);
        self.advance_load();
    }

    /// The document's response is here: another engine goes on if it belongs
    /// on another thread.
    pub(crate) fn document_arrived(&mut self, nav: Navigation, fetched: Fetched) {
        // Script wrote a document of its own since.
        let written = self.state().and_then(|s| s.borrow().written_at);
        if written.is_some_and(|at| at > self.asked_at) && !self.initial {
            self.loading = Some(nav.url);
            self.abort_load();
            return;
        }
        let diverted = (nav.diverted.lock())
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(Diverted::File(file)) = diverted {
            self.save_instead(nav.url, &nav.initiator, *file);
            return;
        }
        let mut abroad = None;
        let (there, origin) = match self.seat(&fetched.0, &nav.initiator) {
            Seat::Here => return self.commit_response(nav, fetched),
            Seat::Nested => (None, None),
            Seat::There(there, origin) => (Some(there), Some(origin)),
            Seat::Abroad(document) => {
                abroad = Some(document);
                (None, None)
            }
        };
        let mut arrival = Arrival {
            nav,
            fetched,
            start: self.navigation_start,
            asked_at: self.asked_at,
            push_from: self.push_from.take(),
            place: self.place.clone(),
            there,
            abroad,
        };
        if let Some(parent) = self.frame_parent.as_ref().filter(|_| !self.from_abroad) {
            self.handed_on = Some(Vec::new());
            parent.send(FrameMessage::Arrived(Box::new(arrival)));
        } else if let (Some(there), Some(origin)) = (arrival.there.take(), origin) {
            self.move_tab(there, &origin, arrival);
        }
    }

    /// Commit, parse, ask for the style sheets.
    fn commit_response(&mut self, nav: Navigation, fetched: Fetched) {
        let (response, end, timing) = fetched;
        let Navigation {
            url,
            initiator,
            mut entry,
            restored,
            cache,
            view_source,
            redirect: _,
            kind,
            referrer,
            diverted: _,
        } = nav;
        let timing = NavigationTiming {
            kind,
            start: self.navigation_start,
            end,
            fetch: timing.filter(|t| t.response >= self.navigation_start),
            status: response.as_ref().map_or(0, |r| r.status),
            body_size: response.as_ref().map_or(0, |r| r.body.len() as u64),
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.fail(url, error, initiator);
                return;
            }
        };
        // Clickjacking protection, before anything of the response is used.
        if let Err(why) = framing::check(&response.headers, &response.url, &self.frame_ancestors) {
            self.console_error(why.clone());
            self.fail(url, Error::Blocked(why), initiator);
            return;
        }
        // No document: the current one stays (the load ends as if stopped).
        if no_document(&response) {
            self.loading = None;
            self.awaiting_images = false;
            self.frames_deadline = None;
            self.emit(EngineEvent::LoadFailed {
                url,
                error: Error::Cancelled,
            });
            return;
        }
        // A window with restrictions its opener passed on cannot also keep to
        // itself.
        if self.frame_parent.is_none()
            && self.sandbox != Sandbox::NONE
            && OpenerPolicy::of_response(&response) != OpenerPolicy::UnsafeNone
        {
            let why = "Cross-Origin-Opener-Policy in a sandboxed window".to_owned();
            self.fail(url, Error::Blocked(why), initiator);
            return;
        }
        // Nothing to show but the status.
        if response.status >= 400 && response.body.is_empty() {
            self.fail(url, Error::Status(response.status), initiator);
            return;
        }
        let response = match &view_source {
            // The source as a generated document (no scripts, colored HTML).
            Some(_) => {
                let html = matches!(
                    response.mime_type().as_deref(),
                    None | Some(
                        "text/html"
                            | "application/xhtml+xml"
                            | "text/xml"
                            | "application/xml"
                            | "image/svg+xml"
                    )
                );
                let text = decode_text(response.charset(), &response.body);
                Response {
                    url: url.clone(),
                    status: 200,
                    headers: vec![(
                        "Content-Type".to_owned(),
                        "text/html; charset=utf-8".to_owned(),
                    )],
                    body: crate::view_source::render(url.as_str(), &text, html).into_bytes(),
                    tainting: Tainting::Basic,
                }
            }
            None => response,
        };
        // A PDF the built-in viewer shows (not an attachment, and a PDF
        // renderer exists; otherwise it downloads).
        let mut response = response;
        let pdf = match self.open_pdf(&mut response) {
            Some(Ok(opened)) => Some(opened),
            Some(Err(error)) => {
                self.fail(url, error, initiator);
                return;
            }
            None => None,
        };
        // An attachment or a type no document shows: save it, keep the
        // current document (the load ends as if stopped).
        if let Some(filename) = pdf
            .is_none()
            .then(|| {
                let disposition = response.header("content-disposition");
                let mime = response.mime_type();
                crate::downloads::download_name(disposition, mime.as_deref(), &response.url)
            })
            .flatten()
        {
            let file = DownloadRequest {
                url: response.url.clone(),
                filename,
                mime: response.mime_type(),
                body: Some(Arc::new(response.body)),
                stream: None,
                client: None,
                gesture: false,
            };
            self.save_instead(url, &initiator, file);
            return;
        }

        // Fragments survive redirects.
        let mut final_url = response.url.clone();
        if final_url.fragment().is_none() {
            final_url.set_fragment(url.fragment());
        }
        let policy = response.header("permissions-policy").map(str::to_owned);
        let referrer_policy = response
            .header("referrer-policy")
            .and_then(ReferrerPolicy::of_header)
            .unwrap_or_default();
        // (Pages the browser makes itself have none.)
        let csp = match (&view_source, &pdf) {
            (None, None) => self.document_csp(&response, &initiator),
            _ => None,
        };
        let restrictions = csp.as_ref().map_or(Sandbox::NONE, Csp::sandbox);
        let mut security =
            self.document_security(&final_url, &initiator, policy.as_deref(), restrictions);
        security.isolated = self.isolates(&response, &security);
        if let Initiator::Origin(source) = &initiator
            && source.origin != security.origin
            && kind == LoadKind::Normal
            && let Some(now) = entry.nav.current_mut()
        {
            // (What `navigation.navigate()` passes on stays in the origin.)
            now.state = None;
        }
        // The empty document a frame begins with is no entry of its own.
        let empty = self.frame_parent.is_some()
            && self.document_initiator.is_none()
            && self.push_from.is_none()
            && final_url.as_str() == "about:blank";
        // Whoever may not move the reader to a text learns nothing of it.
        let named = crate::text_fragment::take(&mut final_url);
        let may = self.frame_parent.is_none()
            && match &initiator {
                Initiator::Origin(source) => source.gesture || source.origin == security.origin,
                _ => true,
            };
        self.text_directives = if may { named } else { Vec::new() };
        self.document_initiator = Some(initiator.clone());
        if !self.place.is_frame() && !self.initial {
            self.place.set_history_length(entry.length);
        }
        self.commit(&final_url, &security.origin, kind, &entry);

        // JavaScript is decided once per navigation; the document keeps it
        // (the PDF viewer never runs script).
        let scripting = self.scripting_for(&final_url)
            && pdf.is_none()
            && !security.sandbox.contains(Sandbox::SCRIPTS);

        // Step 1. The response body is consumed (and freed) here.
        let charset = response.charset().map(str::to_owned);
        let refresh_header = response.header("refresh").map(str::to_owned);
        let status = response.status;
        let built = match self.build_document(response, &final_url, scripting, pdf) {
            Ok(built) => built,
            Err(error) => {
                self.fail(final_url, error, initiator);
                return;
            }
        };
        let Built {
            mut doc,
            images,
            title,
            html,
            script_lines,
            pdf,
            viewer,
        } = built;
        doc.security = Some(Box::new(security));
        doc.referrer = referrer
            .and_then(|(mut from, policy)| {
                // (A blank document's is its creator's address.)
                if final_url.scheme() != "about" || policy == ReferrerPolicy::NoReferrer {
                    return policy.referrer(&from, &final_url);
                }
                from.set_fragment(None);
                Some(String::from(from))
            })
            .map(String::into_boxed_str);
        // Images, media and text are shown in documents of the browser's own.
        if html {
            doc.status = status;
            doc.csp = csp.map(Arc::new);
            doc.referrer_policy = match &self.empty {
                Some(creator) if self.initial => creator.referrer_policy,
                _ => referrer_policy,
            };
            doc.declare_meta_policies();
            doc.vet_parsed(&[NodeId::ROOT], None);
            doc.vet_base();
        }
        let title = title.or_else(|| doc.title());
        if let Some(title) = &title {
            self.emit(EngineEvent::TitleChanged(title.clone()));
        }

        // Step 2: element state the first style can already see, sheets, style.
        let encoding = if html {
            document_encoding(charset.as_deref(), &doc)
        } else {
            UTF_8
        };
        let mut cx = self.fetch_cx(&doc, cache);
        cx.quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
        self.mark_visited(&mut doc);
        // Form flags (`:checked`, `:disabled`, `:invalid`, …) before the first style.
        close_details_groups(&mut doc);
        let pattern_misses = forms::sync(&mut doc, &forms::Patterns::default());
        let target = fragment_element(&doc);
        doc.set_target(target);
        let (sources, wanted) = stylesheets(&doc, &cx);
        let fetch = cx.clone();
        let jobs = Jobs::new(self.wake.clone(), move |job| match job {
            SheetJob::Tree(asker, url, media) => {
                css::fetch_link(&fetch, &asker, &url, &media, encoding)
            }
            SheetJob::Imports(sheet, media) => {
                css::imports_of(&fetch, &sheet, &media, encoding, &mut Vec::new(), 0)
            }
        });
        let missing = wanted.len();
        for (index, job) in wanted {
            jobs.push(index, job);
        }
        let runs = html && scripting;
        let scripts = self.collect_scripts(&doc, cx.clone(), encoding, &script_lines, runs);
        let page = Unstyled {
            empty,
            doc,
            images,
            title,
            scripts: Box::new(scripts),
            pdf,
            viewer,
            scripting,
            encoding,
            cx,
            pattern_misses,
            sources,
            missing,
            refresh_header,
            restored,
            entry,
            timing,
        };
        self.load = Some(Load::Styles(jobs, Box::new(page)));
    }

    /// The style sheets are here: style and install the document, then
    /// collect its scripts.
    pub(crate) fn styles_arrived(&mut self, page: Unstyled) {
        let Unstyled {
            empty,
            mut doc,
            images,
            title,
            scripts,
            pdf,
            viewer,
            scripting,
            encoding,
            cx,
            pattern_misses,
            sources,
            missing: _,
            refresh_header,
            restored,
            mut entry,
            timing,
        } = page;
        let media = MediaContext {
            scripting,
            color_scheme: self.scheme(&doc.url),
            ..self.media()
        };
        // Declarative shadow roots' sheets apply to their trees only.
        let (mut sheets, scoped) =
            crate::state::cascade_sheets(&doc, &sources, &Default::default(), |_| Vec::new());
        let hiding = crate::hide::Hiding::new(
            &*self.services.fetcher,
            &*self.services.style,
            &cx.client,
            &mut doc,
        );
        sheets.extend_from_slice(hiding.sheets());
        // Web fonts (`@font-face`) of this document register under its
        // own scope (dropped with the `DocState`).
        doc.font_scope = FontScope::new_unique();
        // No layout yet: `@container` conditions are false on the first pass.
        let no_sizes = HashMap::new();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &scoped,
            container_sizes: &no_sizes,
            media: &media,
            text: self.services.text.as_ref(),
        });
        drop((sheets, scoped));
        let marks = Arc::new(Mutex::new(FragmentMarks::default()));
        let mut parts = self.doc_parts(cx, marks.clone(), encoding, false, scripting, title);
        parts.hiding = hiding;
        self.install(
            DocState::new(doc, sources, styles, media, images, parts),
            marks,
        );
        if let Some(state) = self.state() {
            let mut st = state.borrow_mut();
            st.watch_policies();
            st.forms.pattern_misses = pattern_misses;
            st.text_directives = std::mem::take(&mut self.text_directives);
            st.scan_refresh(refresh_header.as_deref());
            st.pdf = pdf;
            st.viewer = viewer;
            st.scroll_restored = restored && !entry.manual_scroll;
            st.navigation_timing = Some(timing);
            let (url, origin) = (st.doc.url.clone(), st.doc.origin());
            entry.nav.show(url, entry.document, origin);
            st.entry = entry;
            if st.place.is_frame() {
                if st.entry.document == 0 {
                    st.entry.document = crate::session::frame_document();
                }
                // (The first document of a frame is not where one goes back to.)
                if st.doc.url.as_str() == "about:srcdoc" {
                    st.srcdoc.clone_from(&self.frame_srcdoc);
                }
                st.point = self.push_from.take();
                let pushed = st.point.is_some();
                st.note_entry(pushed);
                st.empty = empty;
            }
        }
        // Script of its origin here may have its window already.
        if self.context_factory.is_none()
            && let Some(state) = self.state()
        {
            let origin = state.borrow().doc.origin();
            if self.host.realm(&origin).is_some() {
                self.ensure_context();
            }
        }

        self.load_fragment = !restored;
        let state = self.state();
        self.loaded_fragment = state.and_then(|s| s.borrow().doc.url.fragment().map(str::to_owned));
        // Steps 3–6, first frame, step 7.
        let run = self.parser_scripts(*scripts);
        self.load = Some(Load::Scripts(Box::new(run)));
    }

    /// The parser scripts ran (`DOMContentLoaded`): focus, the first frame
    /// if there was none yet, and the URL's fragment.
    pub(crate) fn document_ready(&mut self) {
        self.autofocus();
        self.autofill_login_check();
        self.frame_dirty |= !self.painted;
        self.render(true);
        if self.load_fragment {
            self.focus_fragment();
        }
        self.load_scrolled = self.scroll_to_fragment(None);
        self.pdf_installed();
    }

    /// Every parser script ran: the load only waits for images and frames.
    pub(crate) fn scripts_done(&mut self) {
        if let Some(state) = self.state() {
            state.borrow_mut().queue_parser_link_events();
        }

        // Step 8: images were queued by the first rendering update; frames
        // start now so the window `load` can wait for theirs.
        self.wake_lazy_images();
        self.awaiting_images = true;
        self.sync_frames();
        self.maybe_finish_load();
    }

    /// Once the load's images are in: final frame, `load` events,
    /// `LoadFinished`.
    pub(crate) fn maybe_finish_load(&mut self) {
        if !self.awaiting_images || self.loading.is_none() {
            return;
        }
        let Some(state) = self.state() else { return };
        {
            // A script that arrived may ask for more when it runs. (What it
            // inserted may not have been looked at: a rendering update that
            // is not due yet leaves the changes.)
            let mut st = state.borrow_mut();
            if st.doc.has_changes() {
                st.collect_changes();
            }
            if st.loader.delays_load()
                || !st.waiting_modules.is_empty()
                || st.tasks.iter().any(|t| matches!(t, Task::Script(_)))
            {
                return;
            }
        }
        if self.frames_loading() {
            let deadline = *self
                .frames_deadline
                .get_or_insert_with(|| Instant::now() + crate::engine::FRAME_LOAD_WAIT);
            if Instant::now() < deadline {
                return;
            }
        }
        self.frames_deadline = None;
        self.awaiting_images = false;
        // `load`/`error` on each <img> first.
        self.run_tasks();
        self.render(true);
        let scrolled = self.load_scrolled.take();
        self.scroll_to_fragment(scrolled);
        self.dispatch(
            EventTarget::Node(NodeId::ROOT),
            DomEvent::simple("readystatechange", false, false),
        );
        self.report_violations();
        self.dispatch(EventTarget::Window, DomEvent::simple("load", false, false));
        self.dispatch(
            EventTarget::Window,
            DomEvent::simple("pageshow", true, true),
        );
        self.autofill_login_check();
        if let Some(state) = self.state() {
            state.borrow_mut().completely_loaded(Instant::now());
        }
        // Parsing and running the load's scripts left garbage behind; collect
        // it before the page's post-load work grows the heap further.
        if let crate::engine::Content::Page(page) = &mut self.content
            && let Some(script) = page.script.as_ref()
        {
            script.borrow_mut().collect_load_garbage();
        }
        if !self.initial {
            let settled = Instant::now() + crate::engine::AFTER_ARRIVAL;
            self.arrives_by = self.arrives_by.min(settled);
        }
        if self.loading.take().is_some() && !self.initial {
            self.emit(EngineEvent::LoadFinished);
            self.gc_at = Some(Instant::now() + crate::engine::POST_LOAD_GC_DELAY);
        }
        if let Some(state) = self.state() {
            state.borrow_mut().check_icons();
        }
        self.print_deferred();
    }

    /// Tell the parent document who the frame's document is.
    fn report_origin(&self, url: &Url, origin: &Origin) {
        self.place.set_document(url, origin);
        if let Some(parent) = &self.frame_parent {
            parent.send(FrameMessage::Committed {
                url: url.clone(),
                origin: origin.clone(),
            });
        }
    }

    /// The response arrived: report the final URL and drop the old page
    /// (with its script context and JS heap).
    fn commit(&mut self, url: &Url, origin: &Origin, kind: LoadKind, entry: &SessionEntry) {
        self.handover = self.swap(origin, kind, url, entry);
        if !self.initial {
            self.empty = None;
        }
        self.leave();
        self.autofill_navigated(url);
        self.report_origin(url, origin);
        self.emit(EngineEvent::NavigationCommitted { url: url.clone() });
        let own = url.origin();
        if self.frame_parent.is_none() && (own.is_tuple() || origin.is_tuple()) && *origin != own {
            self.emit(EngineEvent::DocumentOrigin(origin.clone()));
        }
        self.loading = Some(url.clone());
        // Messages from before this document are not for it.
        self.held
            .retain(|cmd| !matches!(cmd, EngineCommand::ContextMessage { .. }));
        self.drop_frames();
        // The document goes away with its open select popup.
        let popup_open = self
            .state()
            .is_some_and(|s| s.borrow().forms.popup.is_some());
        if popup_open {
            self.emit(EngineEvent::SelectPopup(None));
        }
        // (Without one, the engine that had the last document has seen to
        // that.)
        let last = self.state().map(|state| {
            let st = state.borrow();
            let last = st.doc.origin();
            self.activated_before =
                (st.user_activated || st.activated_before) && site::same_site(&last, origin);
            last
        });
        self.content = crate::engine::Content::Blank;
        if let Some(last) = last
            && last != *origin
        {
            self.host.left(&last, self.place.id());
        }
        self.text_suppressed = false;
        self.frame_dirty = false;
        self.awaiting_images = false;
        self.frames_deadline = None;
        self.load_scrolled = None;
        self.scroll = Point::ZERO;
        self.scroll_pending = false;
        self.last_raf = None;
        self.time_origin = self.navigation_start;
        self.painted = false;
        self.revealed = false;
        self.painted_contentful = false;
        // (A new list: requests of the old document may still end.)
        self.resource_timings = Arc::default();
        self.resource_notes = Arc::default();
        self.troubles_told = 0;
        self.reset_pointer();
    }

    /// The navigation to `url` brought `file`, which is saved; the document
    /// stays (the load ends as if stopped).
    fn save_instead(&mut self, url: Url, initiator: &Initiator, file: DownloadRequest) {
        self.loading = None;
        self.awaiting_images = false;
        self.frames_deadline = None;
        let asked = match initiator {
            Initiator::Origin(source) => source.sandbox,
            _ => Sandbox::NONE,
        };
        if self.download_allowed(self.document_sandbox() | asked) {
            self.emit(EngineEvent::Download(file));
        }
        self.emit(EngineEvent::LoadFailed {
            url,
            error: Error::Cancelled,
        });
    }

    /// `LoadFailed`, then an error page (and its title) in place of the
    /// document. Its "Reload" link repeats the request of `initiator`.
    fn fail(&mut self, url: Url, error: Error, initiator: Initiator) {
        if let Error::External(to) = &error
            && let Ok(to) = Url::parse(to)
        {
            // (The document stays, as if stopped.)
            self.loading = Some(url);
            self.abort_load();
            self.hand_over(to, initiator);
            return;
        }
        self.leave();
        self.load = None;
        self.loading = None;
        self.awaiting_images = false;
        self.frames_deadline = None;
        // Nobody's: the page that asked for `url` learns nothing from it.
        let origin = Origin::new_opaque();
        self.report_origin(&url, &origin);
        self.emit(EngineEvent::LoadFailed {
            url: url.clone(),
            error: error.clone(),
        });
        self.reset_pointer();
        let (mut doc, viewer) = crate::error_page::document(&url, &error);
        doc.security = Some(Box::new(DocSecurity {
            policy: PermissionsPolicy::top_level(&origin, None),
            sandbox: Sandbox::NONE,
            origin,
            isolated: false,
            ancestors: Vec::new(),
            secure: false,
        }));
        let title = doc.title();
        if let Some(title) = &title {
            self.emit(EngineEvent::TitleChanged(title.clone()));
        }
        self.empty = None;
        if let Some(last) = self.state().map(|s| s.borrow().doc.origin()) {
            self.drop_frames();
            self.content = Content::Blank;
            self.host.left(&last, self.place.id());
        }
        let media = self.media();
        let no_sizes = HashMap::new();
        let mut cx = self.fetch_cx(&doc, CacheMode::Default);
        cx.client.initiator = initiator;
        let (sources, _) = stylesheets(&doc, &cx);
        let sheets: Vec<_> = sources.iter().flat_map(|s| s.sheets.clone()).collect();
        let styles = self.services.style.compute_styles(&StyleInput {
            document: &doc,
            author_sheets: &sheets,
            scoped_sheets: &[],
            container_sizes: &no_sizes,
            media: &media,
            text: self.services.text.as_ref(),
        });
        let marks = Arc::new(Mutex::new(FragmentMarks::default()));
        let parts = self.doc_parts(cx, marks.clone(), UTF_8, true, false, title);
        self.install(
            DocState::new(doc, sources, styles, media, ImageMap::new(), parts),
            marks,
        );
        if let (Some(viewer), Some(st)) = (viewer, self.state()) {
            st.borrow_mut().viewer = Some(Box::new(viewer));
        }
        // Without internet: try again until there is some, as Chrome does.
        // (That it is missing is known without sending anything.)
        if matches!(error, Error::Connection(NetCode::InternetDisconnected))
            && let Some(st) = self.state()
        {
            st.borrow_mut().refresh = Some(crate::refresh::Refresh {
                url,
                delay: OFFLINE_RETRY,
                at: Some(Instant::now() + OFFLINE_RETRY),
            });
        }
        self.frame_dirty = true;
        self.render(true);
    }

    /// Whether a document loaded from `url` runs script: a script engine
    /// exists (`--disable-javascript` is authoritative), the user's
    /// `javascript` preference is on now, and the URL is not one of the
    /// privileged internal pages (PLAN.md §10.5), which never get a context.
    pub(crate) fn scripting_for(&self, url: &Url) -> bool {
        if self.is_tools {
            return self.services.script.is_some() && crate::tools::is_tools_page(url);
        }
        if let Some(forced) = self.frame_scripting {
            return forced && self.services.script.is_some();
        }
        self.services.script.is_some()
            && self.services.prefs.get().javascript
            && !is_internal_page(url)
            && url.scheme() != "view-source"
            && !self.sandbox.contains(Sandbox::SCRIPTS)
    }

    fn destination(&self) -> Destination {
        if self.frame_top.is_some() {
            Destination::Frame
        } else {
            Destination::Document
        }
    }

    pub(crate) fn console_error(&self, text: String) {
        self.emit(EngineEvent::Console(ConsoleMessage {
            level: ConsoleLevel::Error,
            text,
            source: None,
        }));
    }

    /// Some document this frame is in is cross-site to the top-level one.
    fn cross_site_ancestor(&self) -> bool {
        let Some((top, inner)) = self.frame_ancestors.split_last() else {
            return false;
        };
        inner.iter().any(|origin| !site::same_site(top, origin))
    }

    /// The address of the document that navigated the tab here.
    fn creator_url(&self) -> Option<Url> {
        if let Some(creator) = self.empty.as_ref().filter(|_| self.initial) {
            return Some(creator.url.clone());
        }
        let initiator = self.document_initiator.as_ref()?;
        initiator.referrer().map(|(url, _)| url.clone())
    }

    /// What the document makes its requests as. An `about:` document with
    /// its creator's origin acts at the creator's URL.
    fn client(&self, doc: &Document) -> Client {
        let security = crate::frames::doc_security(doc);
        let origin = security.origin;
        let mut url = without_fragment(&doc.url);
        if url.scheme() == "about" && !is_internal_page(&url) {
            let of_parent = self
                .frame_parent
                .as_ref()
                .is_some_and(|p| p.container.parent.origin == origin);
            let creator = self.creator_url().filter(|u| u.origin() == origin);
            if let Some(parent) = self.frame_referrer.as_ref().filter(|_| of_parent) {
                url = without_fragment(parent);
            } else if let Some(creator) = creator {
                url = without_fragment(&creator);
            } else if let Ok(creator) = Url::parse(&origin.ascii_serialization()) {
                url = creator;
            }
        }
        let initiator = if is_internal_page(&url) {
            Initiator::Browser
        } else if url.scheme() == "file" && !security.sandbox.contains(Sandbox::ORIGIN) {
            Initiator::LocalFile
        } else {
            Initiator::Origin(Source {
                csp: doc.csp.clone(),
                sandbox: security.sandbox,
                secure: security.secure,
                ..origin.into()
            })
        };
        let mut client = Client {
            initiator,
            top_level: self.frame_top.clone().unwrap_or_else(|| url.clone()),
            cross_site_ancestor: self.cross_site_ancestor(),
            url: url.clone(),
            csp: doc.csp.clone(),
            parser: None,
            referrer_policy: doc.referrer_policy,
        };
        client.set_referrer(url, referrer_policy(doc, self.frame_parent.is_some()));
        client
    }

    fn fetch_cx(&self, doc: &Document, cache: CacheMode) -> FetchCx {
        FetchCx {
            fetcher: self.services.fetcher.clone(),
            decoder: self.services.images.clone(),
            style: self.services.style.clone(),
            client: self.client(doc),
            cache,
            quirks: false,
            timings: self.resource_timings.clone(),
            notes: self.resource_notes.clone(),
            script: self.services.script.clone(),
            media: self.services.media.clone(),
            pictures: Arc::default(),
            blocked: Arc::default(),
        }
    }

    fn doc_parts(
        &self,
        fetch: FetchCx,
        marks: Arc<Mutex<FragmentMarks>>,
        encoding: &'static Encoding,
        error_page: bool,
        scripting: bool,
        reported_title: Option<String>,
    ) -> DocParts {
        DocParts {
            services: self.services.clone(),
            out: self.out.clone(),
            cmds: self.cmds.clone(),
            within: self.within.clone(),
            dialogs: (self.dialogs.clone())
                .unwrap_or_else(|| (self.out.clone(), Rc::clone(&self.cmds))),
            fetch,
            marks,
            encoding,
            hiding: Default::default(),
            error_page,
            scripting: scripting && !error_page,
            viewport: self.viewport_info(),
            reported_title,
            frame_bridge: Rc::new(crate::frames::FrameBridge::new(self.frame_parent.clone())),
            wake: self.wake.clone(),
            place: self.place.clone(),
            engines: Rc::clone(&self.host),
        }
    }

    /// `:visited` for links, before the first style (tracking is off, so
    /// nothing is recorded).
    fn mark_visited(&self, doc: &mut Document) {
        let links: Vec<NodeId> = doc
            .shadow_including_descendants(NodeId::ROOT)
            .filter(|&id| doc.element(id).is_some_and(|e| e.link_href().is_some()))
            .collect();
        for link in links {
            let visited = doc
                .element(link)
                .and_then(|e| e.link_href())
                .and_then(|href| doc.resolve_url(href))
                .is_some_and(|url| self.services.visited.is_visited(&url));
            if visited {
                doc.set_element_state(link, ElementState::VISITED, true);
            }
        }
    }

    /// A PDF response the viewer can show, opened (its body moves into the
    /// result); `None`: not a PDF for the viewer (an attachment, or no PDF
    /// renderer: the body stays); `Some(Err)`: a PDF that failed to load.
    fn open_pdf(&self, response: &mut Response) -> Option<Result<crate::pdf::Opened, Error>> {
        let mime = response.mime_type()?;
        if !matches!(mime.as_str(), "application/pdf" | "application/x-pdf")
            || self.services.prefs.get().download_pdfs
        {
            return None;
        }
        let disposition = response.header("content-disposition").map(str::to_owned);
        let attachment = disposition.as_deref().is_some_and(|d| {
            d.split(';')
                .next()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"))
        });
        if attachment {
            return None;
        }
        let bytes = Arc::new(std::mem::take(&mut response.body));
        let doc = match crate::pdf::open(&*self.services.media, &bytes) {
            Some(Ok(doc)) => doc,
            Some(Err(error)) => return Some(Err(error)),
            None => {
                response.body = Arc::try_unwrap(bytes).unwrap_or_else(|b| (*b).clone());
                return None;
            }
        };
        let name = disposition
            .as_deref()
            .and_then(crate::downloads::disposition_filename)
            .unwrap_or_else(|| crate::downloads::url_filename(&response.url));
        Some(Ok(crate::pdf::Opened {
            doc,
            bytes,
            filename: crate::pdf::pdf_filename(&crate::downloads::sanitize(&name)),
        }))
    }

    /// Wakes this engine (a PDF page render finished).
    fn pdf_waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let wake = self.wake.clone();
        Arc::new(move || wake.wake())
    }

    /// Turn a response into a document according to its MIME type (the
    /// PDF viewer for an opened PDF).
    fn build_document(
        &self,
        response: Response,
        url: &Url,
        scripting: bool,
        pdf: Option<crate::pdf::Opened>,
    ) -> Result<Built, Error> {
        if let Some(opened) = pdf {
            let framed = self.frame_parent.is_some();
            let (doc, images, view) = crate::pdf::viewer(
                url,
                opened,
                self.viewport,
                framed,
                self.services.media.clone(),
                self.pdf_waker(),
            );
            return Ok(Built {
                doc,
                images,
                title: Some(view.title().to_owned()),
                html: false,
                script_lines: HashMap::new(),
                viewer: None,
                pdf: Some(view),
            });
        }
        let mime = response.mime_type();
        let mut images = ImageMap::new();
        let mut title = None;
        let mut html = false;
        let mut viewer = None;
        let mut script_lines = HashMap::new();
        let doc = match mime.as_deref() {
            None | Some("text/html") => {
                html = true;
                let doc =
                    self.services
                        .html
                        .parse(&response.body, response.charset(), url, scripting);
                if scripting {
                    let encoding = document_encoding(response.charset(), &doc);
                    let (text, _, _) = encoding.decode(&response.body);
                    script_lines = scripts::inline_script_lines(&doc, &text);
                }
                doc
            }
            Some(m) if is_xml_type(m) => {
                html = true;
                let text = decode_xml(response.charset(), &response.body);
                let mut doc = Document::new(url.clone());
                doc.content_type = Some(m.into());
                let parser = &*self.services.html;
                let parsed = xml_parse::parse_document(&mut doc, NodeId::ROOT, &text, &|name| {
                    xml_parse::named_entity(parser, name)
                });
                if let Some(declaration) = parsed.declaration {
                    doc.set_xml_declaration(declaration);
                }
                if !parsed.errors.is_empty() {
                    xml_parse::show_errors(&mut doc, NodeId::ROOT, &parsed.errors);
                } else if self.frame_parent.is_none() && crate::viewer::show_tree(&mut doc) {
                    html = false;
                    viewer = Some(Viewer::Tree);
                }
                if scripting && html {
                    script_lines = scripts::inline_script_lines(&doc, &text);
                }
                doc
            }
            Some(m) if is_textual(m) => {
                let text = decode_text(response.charset(), &response.body);
                let (mut doc, pre) = docs::plain_text_document(url, &text);
                if is_json(m)
                    && let Some(pre) = pre
                {
                    viewer = crate::viewer::add_json_switch(&mut doc, pre);
                }
                doc
            }
            // Direct links to media play in a media document, as in Chrome.
            Some(m) if m.starts_with("video/") || m.starts_with("audio/") => {
                let (doc, _) = docs::media_document(url, m.starts_with("video/"));
                doc
            }
            Some(m) if m.starts_with("image/") => {
                let image = self
                    .services
                    .images
                    .decode(&response.body, response.content_type())?;
                let name = docs::image_title(url, image.width, image.height);
                let natural = Size::new(image.width as f32, image.height as f32);
                let large = crate::viewer::exceeds(natural, self.viewport);
                let (doc, img) = docs::image_document(url, &name, large);
                viewer = Some(Viewer::Image { img, full: false });
                images.insert(img, Arc::new(image));
                title = Some(name);
                doc
            }
            // `downloads::displayable` sent every other type to a download.
            Some(m) => unreachable!("{m} responses are downloaded"),
        };
        let mut doc = doc;
        if doc.content_type.is_none() {
            doc.content_type = mime
                .filter(|m| m != "text/html")
                .map(|m| shown_type(m).into());
        }
        if url.scheme() == "about" {
            let creator = self.empty.as_ref().filter(|_| self.initial);
            doc.fallback_base = self
                .frame_referrer
                .clone()
                .or_else(|| creator.map(|c| c.base.clone()))
                .or_else(|| self.creator_url());
        }
        Ok(Built {
            doc,
            images,
            title,
            html,
            script_lines,
            pdf: None,
            viewer: viewer.map(Box::new),
        })
    }

    /// After a load: scroll to the committed URL's fragment target, unless
    /// it is where we already scrolled (`previous`), the load restores a
    /// session-history entry or script went on to another address.
    fn scroll_to_fragment(&mut self, previous: Option<Point>) -> Option<Point> {
        if !self.load_fragment {
            return None;
        }
        let state = self.state()?;
        let target = {
            let mut st = state.borrow_mut();
            if st.doc.url.fragment() != self.loaded_fragment.as_deref() {
                return None;
            }
            if st.text_directives.is_empty() {
                fragment_element(&st.doc)?;
            }
            st.url_fragment_point()
        };
        if let Some(point) = target
            && target != previous
        {
            self.emit(EngineEvent::ScrollTo(point));
        }
        target
    }
}

/// Of the `<details>` with one `name` only the first stays open.
fn close_details_groups(doc: &mut Document) {
    let mut names = HashSet::new();
    let extra: Vec<NodeId> = doc
        .elements_by_tag("details")
        .filter(|&n| {
            let e = doc.element(n).filter(|e| e.has_attr("open"));
            e.and_then(|e| e.attr("name"))
                .is_some_and(|name| !name.is_empty() && !names.insert(name))
        })
        .collect();
    for n in extra {
        doc.remove_attribute(n, "open");
    }
}

/// The author style sheets of `doc` in document order and the fetches they
/// need, each with its index: links, and what `<style>` sheets import.
fn stylesheets(doc: &Document, cx: &FetchCx) -> (Vec<SheetSource>, Vec<(usize, SheetJob)>) {
    let base = doc.base_url();
    let mut sources = Vec::new();
    let mut jobs = Vec::new();
    for decl in css::sheet_decls(doc, &HashMap::new(), true) {
        let (element, key, scope) = (decl.element(), decl.key(), decl.scope());
        let link = decl_link(&decl);
        let sheets = match decl {
            SheetDecl::Inline { css, media, .. } => {
                let sheet = cx.style.parse_stylesheet_quirks(
                    &css,
                    &base,
                    &css::media_refs(&media),
                    cx.quirks,
                );
                if !sheet.imports().is_empty() {
                    jobs.push((sources.len(), SheetJob::Imports(sheet.clone(), media)));
                }
                vec![sheet]
            }
            SheetDecl::Link {
                url, media, asker, ..
            } => {
                jobs.push((sources.len(), SheetJob::Tree(asker, url, media)));
                Vec::new()
            }
        };
        sources.push(SheetSource {
            element,
            scope,
            key,
            link,
            sheets,
            failed: false,
        });
    }
    (sources, jobs)
}

/// The document's encoding (fallback for its scripts and stylesheets):
/// `Content-Type` charset, then `<meta charset>`/`http-equiv`, then UTF-8.
fn document_encoding(charset: Option<&str>, doc: &Document) -> &'static Encoding {
    let label = |l: &str| Encoding::for_label(l.trim().trim_matches(['"', '\'']).as_bytes());
    charset
        .and_then(label)
        .or_else(|| {
            doc.elements_by_tag("meta").find_map(|id| {
                let el = doc.element(id)?;
                if let Some(c) = el.attr("charset") {
                    return label(c);
                }
                if !el
                    .attr("http-equiv")?
                    .trim()
                    .eq_ignore_ascii_case("content-type")
                {
                    return None;
                }
                let content = el.attr("content")?.to_ascii_lowercase();
                let rest = &content[content.find("charset=")? + "charset=".len()..];
                label(rest.split(';').next().unwrap_or(rest))
            })
        })
        .map(Encoding::output_encoding)
        .unwrap_or(UTF_8)
}

/// Text body → `String`: its BOM, else the response's charset, else UTF-8 or
/// (when it is not) windows-1252 tell the encoding.
fn decode_text(charset: Option<&str>, body: &[u8]) -> String {
    let named = charset.and_then(|label| Encoding::for_label(label.trim().as_bytes()));
    if named.is_none()
        && let Ok(text) = std::str::from_utf8(body)
    {
        return text.strip_prefix('\u{feff}').unwrap_or(text).to_owned();
    }
    let (text, _, _) = named.unwrap_or(encoding_rs::WINDOWS_1252).decode(body);
    text.into_owned()
}

/// XML → `String`: the encoding of its BOM, the response, or its
/// declaration; else UTF-8.
fn decode_xml(charset: Option<&str>, body: &[u8]) -> String {
    let declared = || {
        let head = &body[..body.len().min(256)];
        let head = String::from_utf8_lossy(head.strip_prefix(b"<?xml")?).into_owned();
        let declaration = head.split("?>").next()?;
        let (_, rest) = declaration.split_once("encoding")?;
        let label = rest.split(['"', '\'']).nth(1)?;
        Encoding::for_label(label.as_bytes())
    };
    let encoding = charset
        .and_then(|label| Encoding::for_label(label.trim().as_bytes()))
        .or_else(declared)
        .unwrap_or(UTF_8);
    encoding.decode(body).0.into_owned()
}

fn is_json(mime: &str) -> bool {
    mime == "application/json" || mime.ends_with("+json")
}

/// Feeds are shown as text, and are `text/plain` for scripts.
fn is_feed(mime: &str) -> bool {
    matches!(mime, "application/rss+xml" | "application/atom+xml")
}

fn shown_type(mime: String) -> String {
    if is_feed(&mime) {
        return "text/plain".to_owned();
    }
    mime
}

/// MIME types shown as plain text.
pub(crate) fn is_textual(mime: &str) -> bool {
    mime.starts_with("text/")
        || is_json(mime)
        || is_feed(mime)
        || matches!(mime, "application/javascript" | "application/x-javascript")
}

/// A `<link>` declaration's URL identity without its media
/// ([`SheetSource::link`]).
pub(crate) fn decl_link(decl: &SheetDecl) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    match decl {
        SheetDecl::Link { url, .. } => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            url.as_str().hash(&mut h);
            Some(h.finish())
        }
        SheetDecl::Inline { .. } => None,
    }
}

/// "No Content" and "Reset Content" answer a navigation without a document.
/// What the requests of `doc` tell about it: one in a tab at an `about:`
/// address has none to tell.
pub(crate) fn referrer_policy(doc: &Document, in_frame: bool) -> ReferrerPolicy {
    match doc.url.scheme() {
        "about" if !in_frame => ReferrerPolicy::NoReferrer,
        _ => doc.referrer_policy,
    }
}

pub(crate) fn no_document(response: &Response) -> bool {
    matches!(response.status, 204 | 205)
}

#[cfg(test)]
mod tests {
    use lumen_common::fakes::DocBuilder;

    use super::*;

    #[test]
    fn textual_types() {
        assert!(is_textual("text/plain"));
        assert!(is_textual("application/json"));
        assert!(is_textual("application/atom+xml"));
        assert!(!is_textual("application/rdf+xml"));
        assert!(!is_textual("application/octet-stream"));
        assert_eq!(decode_text(None, b"\xEF\xBB\xBFhi"), "hi");
        assert_eq!(decode_text(None, b"caf\xe9"), "caf\u{e9}");
        assert_eq!(decode_text(Some("utf-8"), b"caf\xe9"), "caf\u{fffd}");
        assert_eq!(
            decode_xml(
                None,
                b"<?xml version='1.0' encoding='iso-8859-1'?><a>\xe9</a>"
            ),
            "<?xml version='1.0' encoding='iso-8859-1'?><a>\u{e9}</a>"
        );
    }

    #[test]
    fn document_encoding_sources() {
        let plain = DocBuilder::new("https://a.test/").finish();
        assert_eq!(
            document_encoding(Some("Windows-1252"), &plain).name(),
            "windows-1252"
        );
        assert_eq!(document_encoding(None, &plain), UTF_8);
        assert_eq!(
            document_encoding(Some("utf-16le"), &plain),
            UTF_8,
            "UTF-16 → UTF-8"
        );
        let meta = DocBuilder::new("https://a.test/")
            .open(
                "meta",
                &[
                    ("http-equiv", "Content-Type"),
                    ("content", "text/html; charset=Shift_JIS"),
                ],
            )
            .finish();
        assert_eq!(document_encoding(None, &meta).name(), "Shift_JIS");
        let charset = DocBuilder::new("https://a.test/")
            .open("meta", &[("charset", "koi8-r")])
            .finish();
        assert_eq!(document_encoding(None, &charset).name(), "KOI8-R");
    }
}
