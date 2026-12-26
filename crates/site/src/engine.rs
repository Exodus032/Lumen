//! The life of a site's process: engines for its tabs, a painter, and the
//! browser for everything else.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_common::EngineServices;
use lumen_common::display::{GapSheet, Rasterizer};
use lumen_common::msg::*;
use lumen_common::net::Fetcher;
use lumen_common::prefs::EnginePrefs;
use lumen_common::text::TextSystem;
use lumen_page::abroad::{self, Abroad, Word};
use lumen_sandbox::partner::{Inbox, Outbox};

use crate::fetch::{RemoteFetcher, Send};
use crate::message::{FromSite, Opened, Settings, ToSite, crosses};
use crate::paint::Painter;
use crate::wire::{Origins, decode, encode};

/// What the engines of this process are made of.
pub struct Crew {
    pub spawner: Arc<dyn TabSpawner>,
    pub rasterizer: Arc<dyn Rasterizer>,
    pub text: Arc<dyn TextSystem>,
    pub prefs: Arc<EnginePrefs>,
    /// Has the painter told when a video has a new picture.
    pub on_video: Box<dyn FnOnce(Arc<dyn Fn() + std::marker::Send + Sync>)>,
    /// For the engines of frames of pages elsewhere.
    pub services: EngineServices,
}

/// The way to the windows and frames of other processes.
struct Way {
    send: Send<FromSite>,
    sheet: Arc<GapSheet>,
}

impl Abroad for Way {
    fn say(&self, word: Word) {
        (self.send)(FromSite::Word(word));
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
                });
                let commands = window.attach(sink);
                lock(&self.engines).insert(opened.0, commands);
            }
            event if crosses(&event) => {
                if matches!(event, EngineEvent::Exited) {
                    lock(&self.engines).remove(&tab.0);
                }
                send(FromSite::Event { tab: tab.0, event });
            }
            EngineEvent::DisplayCapture(request) => {
                request
                    .answer
                    .give(Err(lumen_common::display_capture::Refusal::Denied));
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
    mut inbox: Inbox,
    local: Arc<dyn Fetcher>,
    make: impl FnOnce(&Settings, Arc<dyn Fetcher>) -> Crew,
) {
    let origins = Arc::new(Origins::new(false));
    let mut next = || -> Option<ToSite> { decode(&inbox.next().ok()?, &origins).ok() };
    let Some(ToSite::Start(settings)) = next() else {
        return;
    };
    let send: Send<FromSite> = {
        let origins = Arc::clone(&origins);
        Arc::new(move |message| outbox.send(encode(&message, &origins)))
    };
    let fetcher = {
        let send = Arc::clone(&send);
        RemoteFetcher::new(local, Arc::new(move |ask| send(FromSite::Net(ask))))
    };
    let sheet = Arc::<GapSheet>::default();
    let way = Way {
        send: Arc::clone(&send),
        sheet: Arc::clone(&sheet),
    };
    abroad::install(Arc::new(way), settings.first);
    let crew = make(&settings, Arc::clone(&fetcher) as _);
    let painter = {
        let send = Arc::clone(&send);
        let news = Arc::new(move |news| send(FromSite::Paint(news)));
        match Painter::start(crew.rasterizer, crew.text, news, Arc::clone(&sheet)) {
            Ok(painter) => painter,
            Err(_) => return,
        }
    };
    let moved = painter.clone();
    (crew.on_video)(Arc::new(move || moved.moved()));
    let engines = Engines::default();
    let sink = Arc::new(Sink {
        send,
        painter: painter.clone(),
        engines: Arc::clone(&engines),
    });
    while let Some(message) = next() {
        match message {
            ToSite::Start(_) => return,
            ToSite::Prefs(prefs) => crew.prefs.set(prefs),
            ToSite::Open { tab } => {
                let commands = crew.spawner.spawn(TabId(tab), Arc::clone(&sink) as _);
                lock(&engines).insert(tab, commands);
            }
            ToSite::Command { tab, command } => {
                // (The painter hears of it here, however busy the engine is.)
                match &command {
                    EngineCommand::Resize { viewport, .. } => {
                        painter.resized(TabId(tab), *viewport);
                    }
                    EngineCommand::ScrollPosition(to) => painter.scrolled(TabId(tab), *to),
                    EngineCommand::SetVisible(visible) => {
                        painter.set_visible(TabId(tab), *visible);
                    }
                    _ => {}
                }
                let engine = lock(&engines).get(&tab).cloned();
                if let Some(engine) = engine {
                    let _ = engine.send(command);
                }
            }
            ToSite::Forget { tab } => painter.gone(TabId(tab)),
            ToSite::Net(tell) => fetcher.told(tell),
            ToSite::Paint(paint) => painter.paint(paint),
            ToSite::Frame { tab, start } => {
                let services = crew.services.clone();
                let commands = abroad::open(services, *start, TabId(tab), Arc::clone(&sink) as _);
                lock(&engines).insert(tab, commands);
            }
            ToSite::Word(word) => abroad::hear(word),
        }
    }
}
