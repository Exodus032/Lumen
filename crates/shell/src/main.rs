//! `lumen` — the browser binary: builds the shared services and starts the shell.
//!
//! Usage: `lumen [--size=WxH] [url…]`.

use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_shell::history::GlobalHistory;

fn main() {
    let painter = Arc::new(lumen_paint::Painter::new());
    // The concrete fetcher is kept so cookie imports can be persisted.
    let fetcher = Arc::new(lumen_net::NetFetcher::with_cookie_file(
        lumen_net::NetFetcher::default_cookie_file().unwrap_or_else(|| {
            std::env::temp_dir().join("lumen-cookies.tsv")
        }),
    ));
    let fetcher_dyn: Arc<dyn lumen_common::net::Fetcher> = fetcher.clone();
    let pages = Arc::new(lumen_shell::internal::Pages::new(
        fetcher_dyn,
        lumen_shell::internal::Bookmarks::load(
            lumen_shell::internal::Bookmarks::default_path(),
        ),
    ));
    let history = Arc::new(std::sync::Mutex::new(
        GlobalHistory::default_path().map_or_else(GlobalHistory::in_memory, GlobalHistory::open),
    ));
    let visited = Arc::new(lumen_shell::history::Visited(history.clone()));
    let services = EngineServices {
        fetcher: pages.clone(),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::CosmicTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: painter.clone(),
        images: Arc::new(lumen_paint::ImageCodec::new()),
        script: None,
        visited: Arc::clone(&visited) as Arc<dyn lumen_common::dom::VisitedLinks>,
    };
    let spawner = Arc::new(lumen_page::PageSpawner::new(services.clone()));
    let deps = lumen_shell::ShellDeps {
        visited: history,
        fetcher,
        pages,
        services,
        spawner,
        rasterizer: painter,
        chrome_rasterizer: Arc::new(lumen_paint::Painter::new()),
    };
    let start_urls = std::env::args().skip(1).collect();
    if let Err(e) = lumen_shell::run(deps, start_urls) {
        eprintln!("lumen: {e}");
        std::process::exit(1);
    }
}
