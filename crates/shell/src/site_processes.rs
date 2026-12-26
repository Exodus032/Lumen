//! Page engines in processes of their own, one per site (lumen-site): what
//! they are made of, and when they are used.

use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_common::msg::TabSpawner;
use lumen_common::net::Fetcher;

/// `1` puts every site into a process of its own.
pub const SWITCH: &str = "LUMEN_SITE_PROCESSES";

pub fn wanted() -> bool {
    cfg!(windows) && std::env::var_os(SWITCH).is_some_and(|v| v == "1")
}

/// Where the engines of a profile's tabs come from. `network`: the profile's
/// fetcher without the service workers of this process.
pub fn spawner(
    services: EngineServices,
    network: Arc<dyn Fetcher>,
    incognito: bool,
) -> Arc<dyn TabSpawner> {
    #[cfg(windows)]
    if wanted()
        && let Ok(program) = std::env::current_exe()
    {
        return sites(services, network, incognito, program);
    }
    let _ = (network, incognito);
    Arc::new(lumen_page::PageSpawner::new(services))
}

/// [`spawner`] for tests, whose site processes are `program`.
pub fn engines(services: EngineServices, program: &str) -> Arc<dyn TabSpawner> {
    #[cfg(windows)]
    if wanted() {
        let network = Arc::clone(&services.fetcher);
        return sites(services, network, false, program.into());
    }
    let _ = program;
    Arc::new(lumen_page::PageSpawner::new(services))
}

/// [`spawner`] with site processes, which are `program`.
#[cfg(windows)]
pub fn sites(
    services: EngineServices,
    network: Arc<dyn Fetcher>,
    incognito: bool,
    program: std::path::PathBuf,
) -> Arc<lumen_site::sites::Sites> {
    use lumen_site::sites::{Parked, Parts, Sites};
    let parked = Parked::new(Arc::clone(&services.fetcher));
    let (prefs, scripts) = (Arc::clone(&services.prefs), services.script.is_some());
    let stores = services.script.as_ref().and_then(|s| s.hand_over());
    let local = EngineServices {
        fetcher: Arc::clone(&parked) as _,
        ..services
    };
    Sites::new(Parts {
        program,
        fetcher: network,
        local: Arc::new(lumen_page::PageSpawner::new(local)),
        parked,
        prefs,
        scripts,
        incognito,
        stores,
    })
}

/// The whole life of a site's process.
#[cfg(windows)]
pub fn serve(to: lumen_sandbox::channel::Answerer) {
    use lumen_common::prefs::EnginePrefs;
    use lumen_site::engine::{Crew, run};

    struct Unknown;

    // (Which links were visited no page may find out, and no process.)
    impl lumen_common::dom::VisitedLinks for Unknown {
        fn is_visited(&self, _: &lumen_common::Url) -> bool {
            false
        }
    }

    let Ok((outbox, inbox)) = lumen_sandbox::partner::connect(to) else {
        return;
    };
    let local = Arc::new(lumen_net::NetFetcher::new());
    run(outbox, inbox, local, |settings, fetcher, stores| {
        let painter = Arc::new(lumen_paint::Painter::new());
        let text = Arc::new(lumen_text::LumenTextSystem::new());
        let media = Arc::new(lumen_media::MediaEngine::new());
        let prefs = Arc::new(EnginePrefs::new(settings.prefs));
        let script = settings.scripts.then(|| {
            let engine = lumen_script::ScriptEngine::new()
                .with_build(stores.build)
                .with_service_worker_file(stores.workers)
                .with_code_cache_dir(stores.code)
                .with_storage_dir(stores.storage)
                .with_permissions(stores.permissions)
                .with_devices(stores.devices);
            Arc::new(engine)
        });
        let fetcher = match &script {
            Some(engine) => Arc::new(lumen_script::ServiceWorkerFetcher::new(
                fetcher,
                engine.service_workers(),
            )),
            None => fetcher,
        };
        let services = EngineServices {
            fetcher,
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: text.clone(),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: painter.clone(),
            // (This process has as few rights as the decoders' own.)
            images: Arc::new(lumen_paint::ImageCodec::new()),
            script: script.clone().map(|e| e as _),
            media: media.clone(),
            canvas: Arc::new(lumen_paint::PaintCanvas::new()),
            visited: Arc::new(Unknown),
            prefs: Arc::clone(&prefs),
        };
        let (clearing, finishing) = (script.clone(), script);
        Crew {
            clear: Box::new(move |origins| match (&clearing, origins) {
                (Some(script), Some(origins)) => script.clear_site_data_of(&origins),
                (Some(script), None) => script.clear_site_data(),
                (None, _) => {}
            }),
            pdf: {
                let (painter, text) = (Arc::clone(&painter), Arc::clone(&text));
                Box::new(move |mut job| {
                    let font = crate::chrome::Fonts::default().small;
                    job.marks = crate::preview::marks(&job, &*text, &font);
                    let file = crate::pdf_out::write(&job, Vec::new(), &*painter, &*text, |_| {});
                    file.unwrap_or_default()
                })
            },
            finish: Box::new(move || {
                if let Some(script) = &finishing {
                    script.flush_storage();
                }
            }),
            spawner: Arc::new(lumen_page::PageSpawner::new(services.clone())),
            services,
            rasterizer: painter,
            text,
            prefs,
            on_video: Box::new(move |waker| media.set_frame_waker(waker)),
        }
    });
}
