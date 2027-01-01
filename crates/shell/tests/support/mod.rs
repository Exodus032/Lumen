//! One page in the real pipeline (every service, no window).
#![allow(dead_code)] // Each test crate uses its part.

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::media::MediaService;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, LoadKind, Modifiers, NamedKey, TabId,
};
use lumen_common::net::Fetcher;
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

pub struct Page {
    engines: std::sync::Weak<dyn lumen_common::msg::TabSpawner>,
    tx: std::sync::mpsc::Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
    pub prefs: Arc<lumen_common::prefs::EnginePrefs>,
}

impl Page {
    pub fn open(html: &str) -> Page {
        let page = Page::start(
            Arc::new(lumen_net::NetFetcher::new()),
            Arc::new(lumen_common::fakes::NoMedia),
            false,
        );
        let encoded: String = html
            .chars()
            .map(|c| match c {
                '#' => "%23".to_owned(),
                '%' => "%25".to_owned(),
                '\n' => "%0A".to_owned(),
                ' ' => "%20".to_owned(),
                c => c.to_string(),
            })
            .collect();
        page.load(&format!("data:text/html,{encoded}"));
        page
    }

    /// The document at `url` of an in-process web.
    pub fn visit(web: Arc<dyn Fetcher>, url: &str) -> Page {
        let page = Page::start(web, Arc::new(lumen_common::fakes::NoMedia), false);
        page.load(url);
        page
    }

    /// [`Self::visit`] with codecs.
    pub fn watch(web: Arc<dyn Fetcher>, media: Arc<dyn MediaService>, url: &str) -> Page {
        let page = Page::start(web, media, false);
        page.load(url);
        page
    }

    /// [`Self::visit`] with a process per site, whatever the switch says.
    #[cfg(windows)]
    pub fn visit_apart(web: Arc<dyn Fetcher>, url: &str) -> Page {
        let page = Page::start(web, Arc::new(lumen_common::fakes::NoMedia), true);
        page.load(url);
        page
    }

    fn start(fetcher: Arc<dyn Fetcher>, media: Arc<dyn MediaService>, apart: bool) -> Page {
        let script = lumen_script::ScriptEngine::new();
        Page::start_with(fetcher, media, apart, script, Arc::default())
    }

    /// A page that has loaded, with the user's `prefs` and decisions.
    pub fn visit_as(
        web: Arc<dyn Fetcher>,
        url: &str,
        apart: bool,
        prefs: lumen_common::prefs::Prefs,
        permissions: Arc<lumen_common::permissions::PermissionStore>,
    ) -> Page {
        let script = lumen_script::ScriptEngine::new().with_permissions(permissions);
        let prefs = Arc::new(lumen_common::prefs::EnginePrefs::new(prefs));
        let media = Arc::new(lumen_common::fakes::NoMedia);
        let page = Page::start_with(web, media, apart, script, prefs);
        page.send(EngineCommand::SetVisible(true));
        page.load(url);
        page
    }

    fn start_with(
        fetcher: Arc<dyn Fetcher>,
        media: Arc<dyn MediaService>,
        apart: bool,
        script: lumen_script::ScriptEngine,
        prefs: Arc<lumen_common::prefs::EnginePrefs>,
    ) -> Page {
        let script = Arc::new(script);
        let fetcher = Arc::new(lumen_script::ServiceWorkerFetcher::new(
            fetcher,
            script.service_workers(),
        ));
        let prefs: Arc<lumen_common::prefs::EnginePrefs> = Arc::default();
        let services = EngineServices {
            fetcher,
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(lumen_paint::Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(script),
            media,
            canvas: Arc::new(lumen_paint::PaintCanvas::new()),
            visited: Arc::new(Never),
            prefs: Arc::clone(&prefs),
        };
        let (tx_sink, rx) = std::sync::mpsc::channel();
        let program = env!("CARGO_BIN_EXE_lumen");
        let engines: Arc<dyn lumen_common::msg::TabSpawner> = match apart {
            #[cfg(windows)]
            true => {
                let network = Arc::clone(&services.fetcher);
                lumen_shell::site_processes::sites(services, network, false, program.into(), None)
            }
            _ => lumen_shell::site_processes::engines(services, program),
        };
        let tx = engines.spawn(
            TabId(1),
            Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
        );
        let engines = Arc::downgrade(&engines);
        let page = Page {
            engines,
            tx,
            rx,
            prefs,
        };
        page.send(EngineCommand::Resize {
            viewport: Size::new(1280.0, 724.0),
            scale: 1.0,
        });
        page
    }

    pub fn load(&self, url: &str) {
        self.send(EngineCommand::Navigate {
            url: Url::parse(url).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
        self.until(|e| matches!(e, EngineEvent::LoadFinished));
    }

    pub fn send(&self, command: EngineCommand) {
        self.tx.send(command).unwrap();
    }

    /// The processes of sites hear of new preferences as well.
    pub fn prefs_changed(&self) {
        if let Some(engines) = self.engines.upgrade() {
            engines.prefs_changed();
        }
    }

    /// The processes of sites, and what each of them shows.
    pub fn residents(&self) -> Vec<(u32, String)> {
        (self.engines.upgrade()).map_or_else(Vec::new, |engines| engines.residents())
    }

    pub fn close(self) {
        self.send(EngineCommand::Shutdown);
    }

    /// Runs `body` (it may `await`) and gives what it returns.
    pub fn run(&self, body: &str) -> String {
        self.eval(&format!(
            "window.ran = undefined; (async () => {{ {body} }})()\
             .then(r => ran = String(r), e => ran = 'threw ' + e); 0"
        ));
        for _ in 0..4000 {
            let ran = self.eval("ran");
            if ran != "undefined" {
                return ran;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{body} did not finish");
    }

    /// The first event `done` accepts; document scrolls on the way are
    /// answered as the shell does.
    pub fn until(&self, done: impl Fn(&EngineEvent) -> bool) -> EngineEvent {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (_, event) = self.rx.recv_timeout(left).expect("event in time");
            if let EngineEvent::ScrollTo(p) = event {
                self.send(EngineCommand::ScrollPosition(p));
            }
            if done(&event) {
                return event;
            }
        }
    }

    /// Whether an event `wanted` came within `time`.
    pub fn within(&self, time: Duration, wanted: impl Fn(&EngineEvent) -> bool) -> bool {
        let deadline = Instant::now() + time;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok((_, event)) if wanted(&event) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }

    pub fn eval(&self, source: &str) -> String {
        self.send(EngineCommand::Eval {
            source: source.to_owned(),
        });
        match self.until(|e| matches!(e, EngineEvent::EvalResult(_))) {
            EngineEvent::EvalResult(Ok(value)) => value.trim_matches('"').to_owned(),
            e => panic!("{source}: {e:?}"),
        }
    }

    pub fn tab(&self, shift: bool) -> String {
        self.send(EngineCommand::Input(InputEvent::KeyDown(KeyEvent {
            key: Key::Named(NamedKey::Tab),
            modifiers: Modifiers {
                shift,
                ..Modifiers::default()
            },
            repeat: false,
        })));
        // The scroll it asks for arrives before the next command's answer.
        self.eval("0");
        self.eval("Math.round(scrollY) + ' ' + document.activeElement.id")
    }
}
