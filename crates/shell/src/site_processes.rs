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
    script: Option<&lumen_script::ScriptEngine>,
) -> Arc<dyn TabSpawner> {
    #[cfg(windows)]
    if wanted()
        && let Ok(program) = std::env::current_exe()
    {
        return sites(services, network, incognito, program, script);
    }
    let _ = (network, incognito, script);
    Arc::new(lumen_page::PageSpawner::new(services))
}

/// [`spawner`] for tests, whose site processes are `program`.
pub fn engines(services: EngineServices, program: &str) -> Arc<dyn TabSpawner> {
    #[cfg(windows)]
    if wanted() {
        let network = Arc::clone(&services.fetcher);
        return sites(services, network, false, program.into(), None);
    }
    let _ = program;
    Arc::new(lumen_page::PageSpawner::new(services))
}

/// [`spawner`] with site processes, which are `program`. What their service
/// workers want goes to the host of those of `script`.
#[cfg(windows)]
pub fn sites(
    services: EngineServices,
    network: Arc<dyn Fetcher>,
    incognito: bool,
    program: std::path::PathBuf,
    script: Option<&lumen_script::ScriptEngine>,
) -> Arc<lumen_site::sites::Sites> {
    use lumen_site::sites::{Parked, Parts, Sites};
    use lumen_site::workers::Wish;
    let workers = script.map(|script| script.service_workers());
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
        audible: lumen_media::is_audible,
        helpers: |role| {
            let helpers = crate::isolate::running()?;
            match role {
                lumen_sandbox::Role::Video => Some(Arc::clone(&helpers.video)),
                lumen_sandbox::Role::Webgl => Some(Arc::clone(&helpers.webgl)),
                _ => None,
            }
        },
        on_wish: Box::new(move |wish| {
            let Some(host) = workers.as_ref().and_then(|workers| workers.host()) else {
                return;
            };
            match wish {
                Wish::Notification(action) => host.notification(action),
                Wish::Open(request, url) => host.open_window(request, url),
                Wish::Focus(tab) => host.focus(lumen_common::msg::TabId(tab)),
            }
        }),
    })
}

/// The whole life of a site's process.
#[cfg(windows)]
pub fn serve(to: lumen_sandbox::channel::Answerer) {
    use lumen_common::prefs::{EnginePrefs, Prefs};
    use lumen_sandbox::Role;
    use lumen_sandbox::broker::Broker;
    use lumen_site::engine::{Crew, run};
    use lumen_site::workers::{Served, Wish};

    struct Unknown;

    struct Wishes(lumen_site::engine::OnWish);

    impl lumen_script::ServiceWorkerHost for Wishes {
        fn notification(&self, action: lumen_common::permissions::NotificationAction) {
            (self.0)(Wish::Notification(action));
        }
        fn open_window(&self, request: u32, url: lumen_common::Url) {
            (self.0)(Wish::Open(request, url));
        }
        fn focus(&self, tab: lumen_common::msg::TabId) {
            (self.0)(Wish::Focus(tab.0));
        }
    }

    // (Which links were visited no page may find out, and no process.)
    impl lumen_common::dom::VisitedLinks for Unknown {
        fn is_visited(&self, _: &lumen_common::Url) -> bool {
            false
        }
    }

    // (Its engines are asked to give back; discarding is up to the browser.)
    lumen_memory::start(|| ());
    let Ok((outbox, inbox)) = lumen_sandbox::partner::connect(to) else {
        return;
    };
    crate::tune_process();
    let local = Arc::new(lumen_net::NetFetcher::new());
    run(
        outbox,
        inbox,
        local,
        |settings, fetcher, stores, wish, lender| {
            if settings.audible {
                lumen_media::enable_sound();
            }
            // (The card needs a driver, and that more rights than there are here.)
            let helper = |role| Broker::lent(role, Arc::clone(&lender));
            lumen_media::remote::isolate_card(helper(Role::Video));
            lumen_gpu::isolate(helper(Role::Webgl));
            fetcher.set_rtc(|net| Box::new(lumen_rtc::Rtc::over(net)));
            let fetcher: Arc<dyn Fetcher> = fetcher;
            let painter = Arc::new(lumen_paint::Painter::new());
            let text = Arc::new(lumen_text::LumenTextSystem::new());
            let media = Arc::new(lumen_media::MediaEngine::new());
            let prefs = Arc::new(EnginePrefs::default());
            let set_prefs = {
                let prefs = Arc::clone(&prefs);
                move |new: Prefs| {
                    prefs.set(new);
                    lumen_media::accel::enable(new.hardware_video);
                }
            };
            set_prefs(settings.prefs);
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
                Some(engine) => {
                    let workers = engine.service_workers();
                    workers.set_host(Arc::new(Wishes(wish)));
                    // (The browser asks the workers about documents.)
                    Arc::new(lumen_script::ServiceWorkerFetcher::for_parts(
                        fetcher, workers,
                    ))
                }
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
            let (clearing, finishing) = (script.clone(), script.clone());
            let workers = script.map(|script| script.service_workers());
            let (serving, waiting, with) = (workers.clone(), workers, services.clone());
            Crew {
                ports: clearing.as_ref().map(|script| script.port_links()),
                clean: {
                    let text = Arc::clone(&text);
                    Arc::new(move |nobody| {
                        if nobody {
                            text.trim_caches();
                        }
                        lumen_memory::compact_heaps();
                    })
                },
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
                        let file =
                            crate::pdf_out::write(&job, Vec::new(), &*painter, &*text, |_| {});
                        file.unwrap_or_default()
                    })
                },
                finish: Box::new(move || {
                    if let Some(script) = &finishing {
                        script.flush_storage();
                    }
                }),
                serve: Arc::new(move |request| {
                    let Some(workers) = &serving else {
                        return Served::Passes;
                    };
                    match workers.document(request, &with) {
                        Ok(None) => Served::Passes,
                        Err(error) => Served::Fails(error),
                        Ok(Some(answer)) => {
                            let head = lumen_common::net::ResponseHead {
                                url: answer.url,
                                status: answer.status,
                                headers: answer.headers,
                                tainting: answer.tainting,
                            };
                            Served::Answer(head, lumen_site::fetch::Bytes(answer.body))
                        }
                    }
                }),
                window_opened: Box::new(move |request, tab, url| {
                    if let Some(workers) = &waiting {
                        workers.window_opened(request, tab, url);
                    }
                }),
                spawner: Arc::new(lumen_page::PageSpawner::new(services.clone())),
                services,
                rasterizer: painter,
                text,
                set_prefs: Box::new(set_prefs),
                on_video: Box::new(move |waker| media.set_frame_waker(waker)),
            }
        },
    );
}
