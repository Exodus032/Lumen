//! The life of a site's process: engines for its tabs, a painter, and the
//! browser for everything else.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use lumen_common::disk::{self, Stores};
use lumen_common::display::{GapSheet, Hole, Rasterizer};
use lumen_common::msg::*;
use lumen_common::net::{Destination, Fetcher, Request};
use lumen_common::prefs::Prefs;
use lumen_common::script::PortLinks;
use lumen_common::text::TextSystem;
use lumen_common::web_storage::SessionStorage;
use lumen_common::{EngineServices, Url};
use lumen_page::abroad::{self, Abroad, Word};
use lumen_sandbox::broker::Lender;
use lumen_sandbox::partner::{Inbox, Outbox};

use crate::fetch::{Bytes, RemoteFetcher, Send};
use crate::film::Reels;
use crate::frames::NUMBERS;
use crate::keep::{self, Remote};
use crate::live::{Hold, Taps};
use crate::message::{FromSite, Opened, Printed, Settings, ToSite, crosses};
use crate::paint::Painter;
use crate::tidy::{self, Clean, Tidy};
use crate::wire::{Origins, decode, encode};
use crate::workers::{Served, Wish};

/// Called when something has happened.
pub type Waker = Arc<dyn Fn() + std::marker::Send + Sync>;

/// Takes the number of a wish, the engine of the tab and its address.
pub type WindowOpened = Box<dyn Fn(u32, Option<TabId>, &Url)>;

/// Asks the service workers.
pub type Serve = Arc<dyn Fn(&Request) -> Served + std::marker::Send + Sync>;

/// What the engines of this process are made of.
pub struct Crew {
    pub spawner: Arc<dyn TabSpawner>,
    pub rasterizer: Arc<dyn Rasterizer>,
    pub text: Arc<dyn TextSystem>,
    /// The user has changed his settings.
    pub set_prefs: Box<dyn Fn(Prefs)>,
    /// Has the painter told when a video has a new picture.
    pub on_video: Box<dyn FnOnce(Waker)>,
    /// For the engines of frames of pages elsewhere.
    pub services: EngineServices,
    /// Forget what these origins stored (`None`: all).
    pub clear: Box<dyn Fn(Option<HashSet<String>>)>,
    /// Write what is still to be stored.
    pub finish: Box<dyn Fn()>,
    /// Ask the service workers about a document. Takes as long as they do.
    pub serve: Serve,
    /// The window a worker wished for ([`Wish::Open`]).
    pub window_opened: WindowOpened,
    /// The message ports of its scripts.
    pub ports: Option<Arc<dyn PortLinks>>,
    /// Gives memory back to Windows ([`crate::tidy`]).
    pub clean: Clean,
    /// Write a job as a PDF file, with its notes in the margins.
    pub pdf: Box<dyn Fn(PrintJob) -> (Vec<u8>, Vec<Hole>)>,
}

/// Takes what service workers want from the browser.
pub type OnWish = Arc<dyn Fn(Wish) + std::marker::Send + Sync>;

/// The way to the windows and frames of other processes.
struct Way {
    send: Send<FromSite>,
    sheet: Arc<GapSheet>,
    ports: Arc<OnceLock<Arc<dyn PortLinks>>>,
}

impl Abroad for Way {
    fn say(&self, word: Word) {
        let send = |word| {
            (self.send)(FromSite::Word(word));
        };
        match (word, self.ports.get()) {
            (
                Word::Command {
                    to,
                    command:
                        EngineCommand::ContextMessage {
                            message,
                            origin,
                            from,
                            target,
                        },
                },
                Some(ports),
            ) => ports.ship(message, &mut |message| {
                let command = EngineCommand::ContextMessage {
                    message,
                    origin: origin.clone(),
                    from,
                    target: target.clone(),
                };
                send(Word::Command { to, command });
            }),
            (word, _) => send(word),
        }
    }

    fn sheet(&self) -> Arc<GapSheet> {
        Arc::clone(&self.sheet)
    }
}

type Engines = Arc<Mutex<HashMap<u64, std::sync::mpsc::Sender<EngineCommand>>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the engines' events go.
struct Sink {
    send: Send<FromSite>,
    painter: Painter,
    engines: Engines,
    tidy: Tidy,
    own: Arc<Own>,
}

/// The numbers of printed documents begin here.
pub const PRINTED: u64 = 1 << 62;

/// What all sinks of a process share.
struct Own {
    taps: Arc<Taps>,
    reels: Arc<Reels>,
    /// The session storage of the window that opens next.
    copied: Mutex<Option<SessionStorage>>,
    /// Documents on their way to paper, by the numbers of their pages.
    printed: Mutex<HashMap<u64, PrintJob>>,
    /// Discarded windows that others know, by their numbers.
    asleep: Mutex<HashMap<u64, SleepingWindow>>,
}

impl Sink {
    /// The browser hears what pages store for the session of `tab`.
    fn follow(&self, tab: u64, storage: &SessionStorage) {
        let send = Arc::clone(&self.send);
        storage.watch(Box::new(move |key, steps| {
            let key = key.to_owned();
            send(FromSite::Session { tab, key, steps });
        }));
    }
}

impl EventSink for Sink {
    fn send(&self, tab: TabId, event: EngineEvent) {
        let send = |message| {
            (self.send)(message);
        };
        match event {
            EngineEvent::FrameReady(frame) => self.painter.show(tab, frame),
            EngineEvent::OpenPopup {
                window,
                shape,
                url,
                post,
                initiator,
                sandbox,
            } => {
                let opened = window.tab;
                if let Some(storage) = lock(&self.own.copied).take() {
                    self.follow(opened.0, &storage);
                }
                send(FromSite::Opened(Box::new(Opened {
                    by: tab.0,
                    tab: opened.0,
                    shape,
                    url,
                    post,
                    initiator,
                    sandbox,
                })));
                // (Its events come from here on, those that waited first.)
                let sink = Arc::new(Sink {
                    send: Arc::clone(&self.send),
                    painter: self.painter.clone(),
                    engines: Arc::clone(&self.engines),
                    tidy: self.tidy.clone(),
                    own: Arc::clone(&self.own),
                });
                let commands = window.attach(sink);
                lock(&self.engines).insert(opened.0, commands);
            }
            EngineEvent::PictureInPicture(Some(video)) => {
                let (tab, size) = (tab.0, video.size);
                send(FromSite::Pictured { tab, size });
                self.own.reels.show(tab, video.surface);
            }
            EngineEvent::CopiedSession(storage) => {
                *lock(&self.own.copied) = Some(storage);
            }
            EngineEvent::Asleep(window) => {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let token = NEXT.fetch_add(1, Ordering::Relaxed);
                lock(&self.own.asleep).insert(token, window);
                send(FromSite::Asleep { tab: tab.0, token });
            }
            event if crosses(&event) => {
                match event {
                    EngineEvent::LoadFinished => self.tidy.after(tidy::LOADED),
                    EngineEvent::Exited => {
                        lock(&self.engines).remove(&tab.0);
                        self.tidy.gone(tab.0);
                    }
                    _ => {}
                }
                if matches!(
                    event,
                    EngineEvent::Exited | EngineEvent::PictureInPicture(None)
                ) {
                    self.own.reels.end(tab.0);
                }
                send(FromSite::Event { tab: tab.0, event });
            }
            EngineEvent::PrintJob(job) => {
                static NEXT: AtomicU64 = AtomicU64::new(PRINTED);
                let page = NEXT.fetch_add(1, Ordering::Relaxed);
                self.painter.show(
                    TabId(page),
                    Frame {
                        display_list: Arc::clone(&job.list),
                        document_size: job.list.size,
                        generation: 0,
                    },
                );
                let printed = Box::new(Printed::of(&job));
                lock(&self.own.printed).insert(page, *job);
                let (tab, job) = (tab.0, printed);
                send(FromSite::Print { tab, page, job });
            }
            EngineEvent::DisplayCapture(request) => {
                (self.own.taps).share(tab.0, request.origin, request.options, request.answer);
            }
            event => {
                let name = format!("{event:?}");
                let name = name.split(['(', ' ']).next().unwrap_or_default();
                eprintln!("lumen: {name} does not leave its process");
            }
        }
    }
}

/// Serve the browser until it is gone. `local` fetches what needs no rights;
/// `make` builds the engines.
pub fn run(
    outbox: Outbox,
    inbox: Inbox,
    local: Arc<dyn Fetcher>,
    make: impl FnOnce(&Settings, Arc<RemoteFetcher>, Stores, OnWish, Arc<dyn Lender>) -> Crew,
) {
    let origins = Arc::new(Origins::new(false));
    let mut next = {
        let (origins, mut inbox) = (Arc::clone(&origins), inbox);
        move || -> Option<ToSite> { decode(&inbox.receive().ok()?, &origins).ok() }
    };
    let Some(ToSite::Start(settings)) = next() else {
        return;
    };
    let send: Send<FromSite> = {
        let origins = Arc::clone(&origins);
        Arc::new(move |message| outbox.send(encode(&message, &origins)))
    };
    let fetcher = {
        let send = Arc::clone(&send);
        RemoteFetcher::new(
            settings.site.clone(),
            local,
            Arc::new(move |ask| send(FromSite::Net(ask))),
        )
    };
    let sheet = Arc::<GapSheet>::default();
    let ports = Arc::<OnceLock<Arc<dyn PortLinks>>>::default();
    let way = Way {
        send: Arc::clone(&send),
        sheet: Arc::clone(&sheet),
        ports: Arc::clone(&ports),
    };
    abroad::install(Arc::new(way), settings.first);
    let taps = {
        let send = Arc::clone(&send);
        Taps::new(Arc::new(move |hold| send(FromSite::Hold(hold))))
    };
    {
        let send = Arc::clone(&send);
        lumen_common::capture_use::listen(move |tab, uses| {
            send(FromSite::Hold(Hold::Uses {
                tab: tab.0,
                camera: uses.camera,
                microphone: uses.microphone,
            }));
        });
    }
    {
        let send = Arc::clone(&send);
        lumen_common::rtc::listen(move |tab, on| {
            let tab = tab.0;
            send(FromSite::Hold(Hold::Connected { tab, on }));
        });
    }
    // Answers are read here, whatever the engines and the thread that serves
    // them wait for.
    let (to, messages) = channel();
    {
        let (fetcher, live_in) = (Arc::clone(&fetcher), Arc::clone(&taps));
        let reading = std::thread::Builder::new()
            .name("lumen-site-in".to_owned())
            .stack_size(512 << 10)
            .spawn(move || {
                while let Some(message) = next() {
                    match message {
                        ToSite::Net(tell) => fetcher.told(tell),
                        ToSite::Live(live) => live_in.told(live),
                        message => {
                            if to.send(message).is_err() {
                                break;
                            }
                        }
                    }
                }
                fetcher.over();
            });
        if reading.is_err() {
            return;
        }
    }
    let remote = Arc::new(Remote(Arc::clone(&fetcher), Arc::clone(&taps)));
    disk::install(Arc::clone(&remote) as _);
    lumen_common::spelling::install(Some(Arc::clone(&remote) as _));
    {
        let fetcher = Arc::clone(&fetcher);
        lumen_common::forms::set_lender(Box::new(move |name| {
            let url = Url::parse(name).map_err(std::io::Error::other)?;
            let request = Request::get(url, Destination::Other);
            let file = fetcher.fetch(&request).map_err(std::io::Error::other)?;
            Ok(file.body)
        }));
    }
    lumen_common::permissions::number_from(u64::from(settings.first >> NUMBERS) << 32);
    let lender: Arc<dyn Lender> = Arc::clone(&remote) as _;
    let stores = keep::stores(remote, settings.incognito, settings.kept);
    let permissions = Arc::clone(&stores.permissions);
    let wish = {
        let send = Arc::clone(&send);
        Arc::new(move |wish| {
            send(FromSite::Wish(wish));
        })
    };
    let crew = make(&settings, Arc::clone(&fetcher), stores, wish, lender);
    if let Some(links) = crew.ports {
        let send = Arc::clone(&send);
        links.connect(Arc::new(move |link, news| {
            let link = link.to_owned();
            send(FromSite::Word(Word::Port { link, news }));
        }));
        let _ = ports.set(links);
    }
    let land = |command: &mut EngineCommand| {
        if let EngineCommand::ContextMessage { message, .. } = command
            && let Some(ports) = ports.get()
        {
            *message = ports.land(std::mem::take(message));
        }
    };
    let painter = {
        let send = Arc::clone(&send);
        let news = Arc::new(move |news| send(FromSite::Paint(news)));
        match Painter::start(crew.rasterizer, crew.text, news, Arc::clone(&sheet)) {
            Ok(painter) => painter,
            Err(_) => return,
        }
    };
    let reels = {
        let send = Arc::clone(&send);
        Reels::new(Arc::new(move |shot| send(FromSite::Shot(shot))))
    };
    let (moved, shown) = (painter.clone(), Arc::clone(&reels));
    (crew.on_video)(Arc::new(move || {
        moved.moved();
        shown.moved();
    }));
    let engines = Engines::default();
    let tidy = Tidy::new(crew.clean);
    let sink = Arc::new(Sink {
        send,
        painter: painter.clone(),
        engines: Arc::clone(&engines),
        tidy: tidy.clone(),
        own: Arc::new(Own {
            taps,
            reels: Arc::clone(&reels),
            copied: Mutex::default(),
            printed: Mutex::default(),
            asleep: Mutex::default(),
        }),
    });
    for message in messages {
        match message {
            // (Read above.)
            ToSite::Start(_) | ToSite::Net(_) | ToSite::Live(_) => return,
            ToSite::Prefs(prefs) => (crew.set_prefs)(prefs),
            ToSite::Open { tab } => {
                let commands = crew.spawner.spawn(TabId(tab), Arc::clone(&sink) as _);
                lock(&engines).insert(tab, commands);
            }
            ToSite::Command { tab, mut command } => {
                land(&mut command);
                // (The painter hears of it here, however busy the engine is.)
                match &command {
                    EngineCommand::Resize { viewport, .. } => {
                        painter.resized(TabId(tab), *viewport);
                    }
                    EngineCommand::ScrollPosition(to) => painter.scrolled(TabId(tab), *to),
                    EngineCommand::SetVisible(visible) => {
                        painter.set_visible(TabId(tab), *visible);
                        tidy.visible(tab, *visible);
                    }
                    EngineCommand::SetSessionStorage(storage) => sink.follow(tab, storage),
                    _ => {}
                }
                let engine = lock(&engines).get(&tab).cloned();
                if let Some(engine) = engine {
                    let _ = engine.send(command);
                }
            }
            ToSite::Forget { tab } => {
                lock(&sink.own.printed).remove(&tab);
                painter.gone(TabId(tab));
            }
            ToSite::Pdf { order, page, job } => {
                let whole = lock(&sink.own.printed).get(&page).cloned();
                let file = whole.map(|whole| {
                    let mut job = job.job(whole.list);
                    job.links = whole.links;
                    (crew.pdf)(job)
                });
                let (file, holes) = file.unwrap_or_default();
                let file = Bytes(file);
                (sink.send)(FromSite::Pdf { order, file, holes });
            }
            ToSite::Paint(paint) => painter.paint(paint),
            ToSite::Frame { tab, start } => {
                let services = crew.services.clone();
                let commands = abroad::open(services, *start, TabId(tab), Arc::clone(&sink) as _);
                lock(&engines).insert(tab, commands);
            }
            ToSite::Window {
                tab,
                id,
                windows,
                initial,
            } => {
                let services = crew.services.clone();
                let window = (id, windows, initial);
                let commands =
                    abroad::open_window(services, window, TabId(tab), Arc::clone(&sink) as _);
                lock(&engines).insert(tab, commands);
            }
            ToSite::Wake { tab, token } => {
                let window = lock(&sink.own.asleep).remove(&token);
                let sink = Arc::clone(&sink) as _;
                let commands = match window {
                    Some(window) => crew.spawner.wake(&window, TabId(tab), sink),
                    None => crew.spawner.spawn(TabId(tab), sink),
                };
                lock(&engines).insert(tab, commands);
            }
            ToSite::Forsake(token) => drop(lock(&sink.own.asleep).remove(&token)),
            ToSite::Reel { tab, reel } => reels.told(tab, reel),
            ToSite::Word(Word::Port { link, news }) => {
                if let Some(ports) = ports.get() {
                    ports.told(&link, news);
                }
            }
            ToSite::Word(mut word) => {
                if let Word::Command { command, .. } = &mut word {
                    land(command);
                }
                abroad::hear(word);
            }
            ToSite::Site(event) => permissions.tell(&event),
            ToSite::Clear(origins) => (crew.clear)(origins.map(|o| o.into_iter().collect())),
            ToSite::Serve { id, request } => {
                let (serve, send) = (Arc::clone(&crew.serve), Arc::clone(&sink.send));
                let started = std::thread::Builder::new()
                    .name("lumen-sw-document".to_owned())
                    .stack_size(256 << 10)
                    .spawn(move || {
                        let served = serve(&request);
                        send(FromSite::Served { id, served });
                    });
                if started.is_err() {
                    let served = Served::Passes;
                    (sink.send)(FromSite::Served { id, served });
                }
            }
            ToSite::WindowOpened { request, tab, url } => {
                (crew.window_opened)(request, tab.map(TabId), &url);
            }
            ToSite::Finish => {
                (crew.finish)();
                (sink.send)(FromSite::Finished);
            }
        }
    }
}
