//! A site's process, as the browser sees it.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::msg::{EngineCommand, EngineEvent};
use lumen_common::net::{Destination, Fetcher, Request, Response, Tainting};
use lumen_page::abroad::{ELSEWHERE, FrameStart};
use lumen_sandbox::partner::{Inbox, Outbox, Partner};

use crate::fetch::{Ask, Network};
use crate::frames::{self, Nest};
use crate::guard::{self, Site};
use crate::message::{FromSite, Opened, Settings, ToSite};
use crate::paint::{Easel, Memory, News, Pixels, Studio};
use crate::sites::{Document, Route, Sites};
use crate::wire::{Origins, decode, encode};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Who gets what comes from the engine of a tab.
pub trait Tenant: Send + Sync {
    /// Never waits: other tabs of the process are behind this one.
    fn event(&self, from: &Arc<Process>, engine: u64, event: EngineEvent);
    fn look(&self, from: &Arc<Process>, engine: u64, look: crate::paint::Look);
    /// The engine wants the document at `url`: the answer goes to the request
    /// `id` of the process.
    fn wants(&self, from: &Arc<Process>, engine: u64, url: &Url, id: u64) -> bool;
    /// It opened a window with the engine [`Opened::tab`].
    fn opened(&self, from: &Arc<Process>, opened: Opened);
    /// The process is no more.
    fn lost(&self, from: &Arc<Process>, engine: u64);
    /// The address of the page the engine shows.
    fn address(&self) -> Option<Url>;
    /// The tab it is.
    fn route(&self) -> Option<Arc<Route>> {
        None
    }
    /// The frame that has sent itself to `url`, if it is one that runs apart
    /// from the page around it.
    fn frame(&self, _: &Arc<Process>, _: &Url) -> Option<Arc<Nest>> {
        None
    }
}

pub struct Process {
    pub site: Site,
    /// Its windows and frames have numbers that begin with this one.
    pub number: u32,
    sites: Weak<Sites>,
    partner: Partner,
    outbox: Outbox,
    origins: Arc<Origins>,
    pub easel: Arc<Easel>,
    network: OnceLock<Network>,
    tenants: Mutex<Tenants>,
}

struct Tenants {
    of: HashMap<u64, Arc<dyn Tenant>>,
    /// Since when there is none.
    empty: Option<Instant>,
    next: u64,
    over: bool,
}

/// The numbers a process gives to the engines of windows its pages open begin
/// at 1, the browser's here.
const OURS: u64 = 1 << 32;

struct Bench(Weak<Process>);

impl Studio for Bench {
    fn memory(&self, len: usize) -> Option<(Box<dyn Pixels>, Memory)> {
        let (shared, there) = self.0.upgrade()?.partner.memory(len).ok()?;
        Some((Box::new(shared), Memory { there, len }))
    }

    fn order(&self, paint: crate::paint::Paint) -> bool {
        self.0
            .upgrade()
            .is_some_and(|p| p.tell(&ToSite::Paint(paint)))
    }
}

impl Process {
    /// Start one for `site`.
    pub fn start(
        program: &Path,
        site: Site,
        settings: Settings,
        fetcher: Arc<dyn Fetcher>,
        sites: Weak<Sites>,
    ) -> std::io::Result<Arc<Process>> {
        let (partner, outbox, inbox) = Partner::start(program)?;
        let process = Arc::new_cyclic(|own: &Weak<Process>| Process {
            site: site.clone(),
            number: settings.first >> frames::NUMBERS,
            sites,
            partner,
            outbox,
            origins: Arc::new(Origins::new(true)),
            easel: Easel::new(Box::new(Bench(own.clone()))),
            network: OnceLock::new(),
            tenants: Mutex::new(Tenants {
                of: HashMap::new(),
                empty: Some(Instant::now()),
                next: OURS,
                over: false,
            }),
        });
        let own = Arc::downgrade(&process);
        let tops = Arc::new(move |url: &Url| {
            own.upgrade().is_some_and(|p| {
                let tenants: Vec<_> = lock(&p.tenants).of.values().cloned().collect();
                tenants.iter().any(|t| t.address().as_ref() == Some(url)) || p.site.has(url)
            })
        });
        let own = Arc::downgrade(&process);
        let send = Arc::new(move |tell| own.upgrade().is_some_and(|p| p.tell(&ToSite::Net(tell))));
        let _ = (process.network).set(Network::new(site, tops, fetcher, send));
        process.tell(&ToSite::Start(settings));
        let own = Arc::downgrade(&process);
        std::thread::Builder::new()
            .name("lumen-site-in".to_owned())
            .stack_size(512 << 10)
            .spawn(move || listen(&own, inbox))?;
        Ok(process)
    }

    pub fn tell(&self, message: &ToSite) -> bool {
        self.outbox.send(encode(message, &self.origins))
    }

    pub fn id(&self) -> u32 {
        self.partner.id()
    }

    pub fn is_over(&self) -> bool {
        self.outbox.is_closed() || lock(&self.tenants).over || self.partner.ended()
    }

    /// End it now: it hangs, or broke the rules.
    pub fn end(&self) {
        self.partner.end();
    }

    /// A new engine there, for `tenant`; `None`: the process is over.
    pub fn open(&self, tenant: Arc<dyn Tenant>) -> Option<u64> {
        let engine = self.enter(tenant)?;
        self.tell(&ToSite::Open { tab: engine }).then_some(engine)
    }

    /// … for a frame of a page elsewhere.
    pub fn open_frame(&self, tenant: Arc<dyn Tenant>, start: FrameStart) -> Option<u64> {
        let tab = self.enter(tenant)?;
        let start = Box::new(start);
        self.tell(&ToSite::Frame { tab, start }).then_some(tab)
    }

    fn enter(&self, tenant: Arc<dyn Tenant>) -> Option<u64> {
        let mut tenants = lock(&self.tenants);
        if tenants.over {
            return None;
        }
        let engine = tenants.next;
        tenants.next += 1;
        tenants.of.insert(engine, tenant);
        tenants.empty = None;
        Some(engine)
    }

    /// `tenant` has the engine that a page opened there.
    pub fn adopt(&self, engine: u64, tenant: Arc<dyn Tenant>) {
        lock(&self.tenants).of.insert(engine, tenant);
    }

    pub fn command(&self, engine: u64, command: EngineCommand) -> bool {
        let tab = engine;
        self.tell(&ToSite::Command { tab, command })
    }

    /// The engine's tab goes on elsewhere, or not at all.
    pub fn leave(&self, engine: u64) {
        let mut tenants = lock(&self.tenants);
        tenants.of.remove(&engine);
        if tenants.of.is_empty() {
            tenants.empty = Some(Instant::now());
        }
    }

    /// How long it has had no engine.
    pub fn idle(&self) -> Option<Duration> {
        lock(&self.tenants).empty.map(|since| since.elapsed())
    }

    pub fn network(&self) -> Option<&Network> {
        self.network.get()
    }

    pub fn tenant(&self, engine: u64) -> Option<Arc<dyn Tenant>> {
        lock(&self.tenants).of.get(&engine).cloned()
    }

    /// `false`: it said something that nobody in its place says.
    fn heard(self: &Arc<Process>, message: FromSite) -> bool {
        match message {
            FromSite::Event { tab, event } => {
                if !guard::may_say(&self.site, &event) {
                    return false;
                }
                if let Some(tenant) = self.tenant(tab) {
                    tenant.event(self, tab, event);
                }
            }
            FromSite::Paint(News::Look { tab, look }) => {
                if let Some(tenant) = self.tenant(tab) {
                    tenant.look(self, tab, look);
                }
            }
            FromSite::Paint(News::Painted { order, gaps }) => {
                // (0 is the browser's own word for "gone".)
                if order != 0 {
                    self.easel.painted(order, gaps);
                }
            }
            FromSite::Net(ask) => self.asked(ask),
            FromSite::Word(word) => {
                let Some(sites) = self.sites.upgrade() else {
                    return false;
                };
                return frames::said(&sites, self, word);
            }
            FromSite::Opened(opened) => {
                let known = opened.tab < OURS && self.tenant(opened.tab).is_none();
                if !known {
                    return false;
                }
                if let Some(tenant) = self.tenant(opened.by) {
                    tenant.opened(self, *opened);
                }
            }
        }
        true
    }

    fn asked(self: &Arc<Process>, ask: Ask) {
        let Some(network) = self.network.get() else {
            return;
        };
        if let Ask::Fetch { id, request } = &ask
            && request.destination == Destination::Document
        {
            // One of the tabs here is on its way to it: the window said so.
            if !self.wanted(&request.url, *id) {
                let refused = lumen_common::Error::Blocked(guard::REFUSED.to_owned());
                network.answer(*id, Err(refused), None);
            }
            return;
        }
        if let Ask::Fetch { request, .. } = &ask
            && request.destination == Destination::Frame
            && let Ask::Fetch { id, request } = ask
        {
            return self.frame(network, id, *request);
        }
        network.asked(ask);
    }

    fn all(&self) -> Vec<(u64, Arc<dyn Tenant>)> {
        let tenants = lock(&self.tenants);
        let all = tenants.of.iter();
        all.map(|(e, t)| (*e, Arc::clone(t))).collect()
    }

    /// Whether the document at `url` is here, or somebody fetches it, for the
    /// request `id`.
    fn wanted(self: &Arc<Process>, url: &Url, id: u64) -> bool {
        self.all()
            .iter()
            .any(|(engine, tenant)| tenant.wants(self, *engine, url, id))
    }

    /// The document of a frame. The process learns of one of another site
    /// only that it is not here.
    fn frame(self: &Arc<Process>, network: &Network, id: u64, mut request: Request) {
        let sites = self.sites.upgrade();
        let home = sites.and_then(|sites| frames::brought_home(&sites, self, &request.url));
        if let Some(document) = home {
            return network.answer(id, document.response, document.timing);
        }
        if self.wanted(&request.url, id) {
            return;
        }
        if !network.admits_frame(&mut request) {
            let refused = lumen_common::Error::Blocked(guard::REFUSED.to_owned());
            return network.answer(id, Err(refused), None);
        }
        let (own, fetcher) = (Arc::downgrade(self), network.fetcher());
        let _ = std::thread::Builder::new()
            .name("lumen-document".to_owned())
            .stack_size(1 << 20)
            .spawn(move || {
                let response = fetcher.fetch(&request);
                let timing = fetcher.timing(&request);
                let Some(process) = own.upgrade() else { return };
                let Some(network) = process.network() else {
                    return;
                };
                let last = response.as_ref().ok().map(|r| r.url.clone());
                match last.filter(|url| !guard::keeps_frame(&process.site, url)) {
                    None => network.answer(id, response, timing),
                    Some(last) => {
                        let document = Document { response, timing };
                        network.answer(id, process.send_away(&request.url, last, document), None);
                    }
                }
            });
    }

    /// The document of a frame is of another site: what its process gets
    /// instead.
    fn send_away(
        self: &Arc<Process>,
        asked: &Url,
        last: Url,
        document: Document,
    ) -> lumen_common::Result<Response> {
        let moving = self.all().iter().find_map(|(_, t)| t.frame(self, asked));
        if let Some(nest) = moving {
            nest.goes_on(last, document);
            return Err(lumen_common::Error::Cancelled);
        }
        let number = (self.sites.upgrade())
            .and_then(|sites| frames::keep(&sites, self, last, document))
            .and_then(|n| Url::parse(&format!("{ELSEWHERE}:{n}")).ok());
        let refused = || lumen_common::Error::Blocked(guard::REFUSED.to_owned());
        Ok(Response {
            url: number.ok_or_else(refused)?,
            status: 200,
            headers: Vec::new(),
            body: Vec::new(),
            tainting: Tainting::Basic,
        })
    }

    fn lost(self: &Arc<Process>) {
        self.partner.end();
        // (Whoever waits for its pixels waits no longer.)
        self.easel.painted(0, Vec::new());
        let tenants: Vec<_> = {
            let mut tenants = lock(&self.tenants);
            tenants.over = true;
            tenants.of.drain().collect()
        };
        for (engine, tenant) in tenants {
            tenant.lost(self, engine);
        }
        if let Some(sites) = self.sites.upgrade() {
            frames::lost(&sites, self);
        }
    }
}

fn listen(process: &Weak<Process>, mut inbox: Inbox) {
    loop {
        let message = inbox.next();
        let Some(process) = process.upgrade() else {
            return;
        };
        if let Ok(message) = message {
            let heard = decode(&message, &process.origins);
            if heard.is_ok_and(|message| process.heard(message)) {
                continue;
            }
            // (Nobody in its place says that: something else runs there now,
            // or a message is not written as it is read.)
            let kind = message.get(..2).unwrap_or_default();
            eprintln!(
                "lumen: the process of {:?} is ended for what it said {kind:?}",
                process.site
            );
        }
        process.lost();
        return;
    }
}
