//! `lumen` — the browser binary: builds the shared services and starts the shell.
//!
//! Usage: `lumen [--size=WxH] [--disable-javascript] [url…]` (all switches:
//! `lumen_shell::start`).

// Release builds are a GUI app (no console window on double-click); debug
// builds keep the console for stderr logging.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lumen_common::EngineServices;
use lumen_common::prefs::EnginePrefs;
use lumen_shell::history::GlobalHistory;
use lumen_shell::settings::Settings;

#[cfg(all(windows, target_env = "gnu", target_arch = "x86_64"))]
mod late;

/// The part of the program file that tells Windows' loader how to load it.
/// (The linker takes whatever has this name.) Only one field is used: the
/// libraries Lumen is linked with come from System32, so that a file of the
/// same name next to `lumen.exe`, say in the downloads folder, is not run.
/// Nothing in `main` would be early enough for that.
#[cfg(all(windows, target_env = "gnu"))]
#[unsafe(no_mangle)]
#[used]
#[allow(non_upper_case_globals)]
static _load_config_used: LoadConfig = {
    use windows_sys::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64;
    use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;
    // SAFETY: numbers only; zero means "not stated" in every field.
    let mut config: IMAGE_LOAD_CONFIG_DIRECTORY64 = unsafe { std::mem::zeroed() };
    config.Size = size_of::<IMAGE_LOAD_CONFIG_DIRECTORY64>() as u32;
    config.DependentLoadFlags = LOAD_LIBRARY_SEARCH_SYSTEM32 as u16;
    LoadConfig(config)
};

#[cfg(all(windows, target_env = "gnu"))]
#[repr(C, align(8))]
struct LoadConfig(windows_sys::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64);

/// Waits for memory instead of ending the browser.
#[global_allocator]
static ALLOCATOR: lumen_memory::Allocator = lumen_memory::Allocator;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    if lumen_shell::isolate::run_helper(&args) {
        return;
    }
    let options = lumen_shell::start::options(args);
    #[cfg(windows)]
    for (what, error) in lumen_sandbox::harden::protect_process() {
        eprintln!("lumen: no protection of {what}: {error}");
    }
    let settings = Settings::load(Settings::default_path().as_deref());
    lumen_shell::proxy::apply(&settings);
    lumen_shell::secure_dns::apply(&settings);
    let mut prefs = settings.engine_prefs();
    // `--disable-javascript` is authoritative: no script engine at all, so
    // the setting cannot turn JavaScript on. Otherwise lumen-page reads
    // `prefs.javascript` per navigation (the setting applies live).
    let script_available = !options.no_javascript;
    prefs.javascript &= script_available;
    let prefs = Arc::new(EnginePrefs::new(prefs));
    // Site permission decisions (`permissions.tsv`, next to the cookies);
    // `about:settings` lists and resets them.
    let permissions = lumen_common::permissions::PermissionStore::default_path().map_or_else(
        lumen_common::permissions::PermissionStore::in_memory,
        lumen_common::permissions::PermissionStore::load,
    );
    let blocker = lumen_blocker::Blocker::open(
        lumen_blocker::Blocker::default_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("lumen-filter-lists")),
    );
    let painter = Arc::new(lumen_paint::Painter::new());
    // The concrete fetcher is kept so cookie imports can be persisted.
    let fetcher = Arc::new(
        lumen_net::NetFetcher::with_cookie_file(
            lumen_net::NetFetcher::default_cookie_file()
                .unwrap_or_else(|| std::env::temp_dir().join("lumen-cookies.tsv")),
        )
        .with_prefs(prefs.clone())
        .with_blocker(blocker, permissions.clone())
        .with_cache_dir(
            std::env::var_os("LOCALAPPDATA")
                .map_or_else(std::env::temp_dir, PathBuf::from)
                .join("Lumen")
                .join("Cache"),
        ),
    );
    let fetcher_dyn: Arc<dyn lumen_common::net::Fetcher> = fetcher.clone();
    let bookmarks =
        lumen_shell::internal::Bookmarks::load(lumen_shell::internal::Bookmarks::default_path());
    let pages = Arc::new(
        lumen_shell::internal::Pages::new(fetcher_dyn, bookmarks)
            .with_icons(lumen_shell::icons::Icons::default_path()),
    );
    if !script_available {
        pages.set_script_unavailable();
    }
    let history =
        GlobalHistory::default_path().map_or_else(GlobalHistory::in_memory, GlobalHistory::open);
    // Service worker registrations persist per profile (scope and script URL;
    // their caches live for the process). The wrapped fetcher lets an active
    // worker handle navigations and subresources of the scopes it controls.
    let sw_file = std::env::var_os("APPDATA")
        .map(|d| Path::new(&d).join("Lumen").join("service-workers.tsv"));
    // Compiled bytecode of large scripts (a cache: the local profile).
    let code_cache =
        std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Lumen").join("CodeCache"));
    // Site storage (localStorage, IndexedDB, CacheStorage) lives with the
    // local profile data, like Chrome's `User Data` directory.
    let site_storage =
        std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("Lumen").join("Storage"));
    pages.set_permissions(permissions.clone());
    if let Some(blocker) = fetcher.blocker() {
        pages.set_blocker(blocker.clone());
    }
    let script_engine: Option<Arc<lumen_script::ScriptEngine>> = script_available.then(|| {
        Arc::new(
            lumen_script::ScriptEngine::new()
                .with_service_worker_file(sw_file)
                .with_code_cache_dir(code_cache)
                .with_storage_dir(site_storage)
                .with_permissions(permissions)
                .with_devices(Arc::new(lumen_shell::permissions::SystemDevices)),
        )
    });
    let script: Option<Arc<dyn lumen_common::script::ScriptService>> =
        script_engine.clone().map(|e| e as _);
    let engine_fetcher: Arc<dyn lumen_common::net::Fetcher> = match &script_engine {
        Some(engine) => Arc::new(lumen_script::ServiceWorkerFetcher::new(
            pages.clone(),
            engine.service_workers(),
        )),
        None => pages.clone(),
    };
    let media = Arc::new(lumen_media::MediaEngine::new());
    let services = EngineServices {
        fetcher: engine_fetcher,
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: painter.clone(),
        images: match std::env::current_exe() {
            Ok(program) => lumen_shell::isolate::images(program),
            Err(_) => Arc::new(lumen_paint::ImageCodec::new()),
        },
        script,
        media: media.clone(),
        canvas: Arc::new(lumen_paint::PaintCanvas::new()),
        visited: history.visited(),
        prefs,
    };
    let spawner = lumen_shell::site_processes::spawner(
        services.clone(),
        pages.clone(),
        false,
        script_engine.as_deref(),
    );
    let engines = std::sync::Arc::clone(&spawner);
    let deps = lumen_shell::ShellDeps {
        settings,
        history,
        fetcher,
        pages,
        services,
        media,
        spawner,
        script: script_engine.clone(),
        rasterizer: painter,
    };
    let result = lumen_shell::run(deps, options);
    // Clean shutdown (quit, last window closed): write pending site storage.
    engines.finish();
    if let Some(engine) = &script_engine {
        engine.flush_storage();
    }
    if let Err(e) = result {
        eprintln!("lumen: {e}");
        std::process::exit(1);
    }
}
