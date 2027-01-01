//! The shell's only `unsafe` code (PLAN.md §10.2): Win32 calls winit and
//! softbuffer do not offer. Every function here is a small, documented
//! wrapper with a safe signature; nothing else in the shell may use
//! `unsafe` (`lib.rs` is `deny(unsafe_code)`, this module alone is allowed).
//!
//! Owner: P4-Frame (window subclass for `WM_NCHITTEST`, DWM attributes).
//! `process_private_bytes` is shared with P4-Settings.

#[cfg(not(windows))]
use crate::frame::{FrameEvent, HitRegions};
#[cfg(not(windows))]
use winit::window::Window;

#[cfg(windows)]
pub mod spelling;

#[cfg(windows)]
pub mod uia;

/// Assistive technology is served on Windows only.
#[cfg(not(windows))]
pub mod uia {
    use std::sync::Arc;

    use crate::a11y::Shown;

    pub type Asked = Option<(u64, lumen_common::a11y::Action)>;

    pub fn install(_: isize, _: Box<dyn Fn(Asked) + Send + Sync>) {}

    pub fn show(_: isize, _: Shown) {}

    pub fn shown(_: isize) -> Arc<Shown> {
        Arc::default()
    }
}

/// What Lumen takes, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUse {
    pub browser: u64,
    /// The private memory of the helper processes.
    pub helpers: u64,
    /// Blocks that belong to several processes, counted once.
    pub shared: u64,
}

impl MemoryUse {
    pub fn sum(&self) -> u64 {
        self.browser + self.helpers + self.shared
    }
}

/// Private bytes of `process`.
#[cfg(windows)]
fn private_bytes(process: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: `counters` is a plain-data struct, zero is a valid value for
    // every field; the call writes at most `cb` bytes into it. `process` is
    // the caller's live handle.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        counters.cb = size;
        let ok = K32GetProcessMemoryInfo(
            process,
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        );
        (ok != 0).then_some(counters.PrivateUsage as u64)
    }
}

/// The processes this one has started and that still run.
#[cfg(windows)]
fn children() -> Vec<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut found = Vec::new();
    // SAFETY: the entry is a plain-data struct that says its size; the
    // snapshot is closed after its last use.
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return found;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(all, &raw mut entry);
        while more != 0 {
            if entry.th32ParentProcessID == std::process::id() {
                found.push(entry.th32ProcessID);
            }
            more = Process32NextW(all, &raw mut entry);
        }
        CloseHandle(all);
    }
    found
}

/// Bytes of the memory blocks (not files) mapped into this process.
#[cfg(windows)]
fn shared_bytes() -> u64 {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let (mut at, mut sum) = (0usize, 0);
    loop {
        let mut region = MEMORY_BASIC_INFORMATION::default();
        let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
        // SAFETY: a question about an address, whatever is there; the answer
        // goes into the live local of the size given.
        if unsafe { VirtualQuery(at as *const _, &raw mut region, size) } == 0 {
            return sum;
        }
        if region.State == MEM_COMMIT && region.Type == MEM_MAPPED {
            let mut name = [0u16; 64];
            // SAFETY: as above; the name is cut to the buffer.
            let file = unsafe {
                let process = GetCurrentProcess();
                K32GetMappedFileNameW(process, at as *const _, name.as_mut_ptr(), 64)
            };
            if file == 0 {
                sum += region.RegionSize as u64;
            }
        }
        at = region.BaseAddress as usize + region.RegionSize;
    }
}

#[cfg(windows)]
fn private_bytes_of(id: u32) -> u64 {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: a plain call; the handle is closed after its only use.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return 0;
        }
        let bytes = private_bytes(process).unwrap_or(0);
        CloseHandle(process);
        bytes
    }
}

/// When process `id` began (Unix seconds); `None`: there is none.
#[cfg(windows)]
pub fn process_started(id: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut began, mut ended, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: the four times are live plain-data structs; the handle is
    // closed after its only use.
    let known = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
        if process.is_null() {
            return None;
        }
        let known = GetProcessTimes(process, &mut began, &mut ended, &mut kernel, &mut user) != 0;
        CloseHandle(process);
        known
    };
    // (One that ended is there as long as somebody holds it.)
    let over = ended.dwLowDateTime != 0 || ended.dwHighDateTime != 0;
    let ticks = u64::from(began.dwHighDateTime) << 32 | u64::from(began.dwLowDateTime);
    (known && !over).then(|| (ticks / 10_000_000).saturating_sub(11_644_473_600))
}

#[cfg(not(windows))]
pub fn process_started(_: u32) -> Option<u64> {
    None
}

/// Private bytes of this process and of those its pages run in (as of a
/// moment ago: looking for them takes milliseconds).
#[cfg(windows)]
pub fn pages_private_bytes() -> Option<u64> {
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};
    static OTHERS: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let own = process_private_bytes()?;
    if !crate::site_processes::wanted() {
        return Some(own);
    }
    let mut others = OTHERS.lock().unwrap_or_else(PoisonError::into_inner);
    let known = others.filter(|(at, _)| at.elapsed() < Duration::from_secs(2));
    let (_, bytes) = known.unwrap_or_else(|| {
        let sum = children().into_iter().map(private_bytes_of).sum();
        *others.insert((Instant::now(), sum))
    });
    Some(own + bytes)
}

#[cfg(not(windows))]
pub fn pages_private_bytes() -> Option<u64> {
    None
}

/// What Lumen takes with its helpers. (Some milliseconds: for people and
/// tests.)
#[cfg(windows)]
pub fn memory_use() -> MemoryUse {
    MemoryUse {
        browser: process_private_bytes().unwrap_or(0),
        helpers: children().into_iter().map(private_bytes_of).sum(),
        shared: shared_bytes(),
    }
}

#[cfg(not(windows))]
pub fn memory_use() -> MemoryUse {
    MemoryUse::default()
}

/// Private bytes of this process (what `MEMORY.md` reports), or `None` when
/// the OS call fails or on other platforms.
#[cfg(windows)]
pub fn process_private_bytes() -> Option<u64> {
    // SAFETY: a plain call; the pseudo handle needs no closing.
    private_bytes(unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() })
}

#[cfg(not(windows))]
pub fn process_private_bytes() -> Option<u64> {
    None
}

/// The computer's memory; zeros where nobody says.
#[cfg(windows)]
pub fn memory() -> crate::footprint::Memory {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Memory::{
        CreateMemoryResourceNotification, LowMemoryResourceNotification,
        QueryMemoryResourceNotification,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    /// Windows' signal that memory is low; it lives as long as the process.
    static SIGNAL: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let signal = *SIGNAL.get_or_init(|| {
        // SAFETY: a plain call; null when there is no such object.
        unsafe { CreateMemoryResourceNotification(LowMemoryResourceNotification) as usize }
    });
    let mut low = 0;
    if signal != 0 {
        // SAFETY: a handle that is never closed, and a live out-pointer.
        unsafe { QueryMemoryResourceNotification(signal as HANDLE, &raw mut low) };
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: writes the live local, whose size `dwLength` gives.
    let known = unsafe { GlobalMemoryStatusEx(&raw mut status) } != 0;
    let known = |bytes| if known { bytes } else { 0 };
    crate::footprint::Memory {
        total: known(status.ullTotalPhys),
        free: known(status.ullAvailPhys),
        commit_left: known(status.ullAvailPageFile),
        low: low != 0,
    }
}

#[cfg(not(windows))]
pub fn memory() -> crate::footprint::Memory {
    Default::default()
}

/// Encryption for the current Windows user: saved passwords on disk.
#[cfg(windows)]
pub use lumen_import::dpapi::{protect as protect_data, unprotect as unprotect_data};

/// Without DPAPI nothing is written: passwords stay in memory.
#[cfg(not(windows))]
pub fn protect_data(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(not(windows))]
pub fn unprotect_data(_blob: &[u8]) -> Option<Vec<u8>> {
    None
}

/// From now on an allocation that fails waits, and [`memory_is_short`] says
/// so. To be called on the thread of the event loop, which is woken.
#[cfg(windows)]
pub fn watch_memory() {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};
    // SAFETY: a plain call.
    let shell = unsafe { GetCurrentThreadId() };
    lumen_memory::start(move || {
        SHORT.store(true, std::sync::atomic::Ordering::Relaxed);
        // (Not through the event loop's proxy, which allocates.)
        // SAFETY: a message without contents for this process's own thread.
        unsafe { PostThreadMessageW(shell, WM_NULL, 0, 0) };
    });
}

#[cfg(not(windows))]
pub fn watch_memory() {}

static SHORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether memory was short since the last call.
pub fn memory_is_short() -> bool {
    SHORT.load(std::sync::atomic::Ordering::Relaxed)
        && SHORT.swap(false, std::sync::atomic::Ordering::Relaxed)
}

/// Timers at 1 ms resolution for this process. Windows' default tick is
/// 15.6 ms and every timed wait of the engine loops rounds up to it: chained
/// `setTimeout(f, 0)` (clamped to 4 ms) took 15 ms each, and Cloudflare's
/// challenge scripts run on such chains (Chrome raises the resolution too).
/// Also opts out of Windows 11 dropping the request while no window of the
/// process is visible (headless, minimized).
#[cfg(windows)]
pub fn high_resolution_timers() {
    use windows_sys::Win32::Media::timeBeginPeriod;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    // SAFETY: `state` is a live, correctly sized plain-data struct the call
    // only reads; the pseudo handle needs no closing. `timeBeginPeriod` has
    // no pointer arguments (the period lasts until the process exits).
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
pub fn high_resolution_timers() {}

/// Text printed from here on goes to the console that started Lumen (a
/// release build has none of its own), unless it is redirected already.
#[cfg(windows)]
pub fn attach_console() {
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
    };
    // SAFETY: no pointers; without such a console nothing changes.
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_null() && GetStdHandle(STD_ERROR_HANDLE).is_null() {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}

/// The user's own `%APPDATA%` and `%LOCALAPPDATA%`, whatever the environment
/// says.
#[cfg(windows)]
pub fn profile_folders() -> [Option<std::path::PathBuf>; 2] {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_LocalAppData, FOLDERID_RoamingAppData, SHGetKnownFolderPath,
    };
    [FOLDERID_RoamingAppData, FOLDERID_LocalAppData].map(|id| {
        let mut path: *mut u16 = std::ptr::null_mut();
        // SAFETY: `id` and `path` live across the call; on success `path` is
        // a zero-terminated string, and ours to free in either case.
        unsafe {
            let found = SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut path) >= 0;
            let text = found.then(|| {
                let len = (0..).take_while(|&i| *path.add(i) != 0).count();
                std::ffi::OsString::from_wide(std::slice::from_raw_parts(path, len)).into()
            });
            CoTaskMemFree(path.cast());
            text
        }
    })
}

#[cfg(not(windows))]
pub fn profile_folders() -> [Option<std::path::PathBuf>; 2] {
    [None, None]
}

/// The local time zone's current offset from UTC in seconds (east
/// positive; daylight saving included), for `about:history`'s days and
/// times.
#[cfg(windows)]
pub fn local_utc_offset() -> i64 {
    #[repr(C)]
    struct SystemTime([u16; 8]);
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SystemTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SystemTime,
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
    }
    let mut info = TimeZoneInformation {
        bias: 0,
        standard_name: [0; 32],
        standard_date: SystemTime([0; 8]),
        standard_bias: 0,
        daylight_name: [0; 32],
        daylight_date: SystemTime([0; 8]),
        daylight_bias: 0,
    };
    // SAFETY: `info` is a live, correctly laid out TIME_ZONE_INFORMATION.
    let id = unsafe { GetTimeZoneInformation(&mut info) };
    // UTC = local + bias (minutes); 1 = standard time, 2 = daylight time.
    let bias = match id {
        1 => info.bias + info.standard_bias,
        2 => info.bias + info.daylight_bias,
        _ => info.bias,
    };
    -i64::from(bias) * 60
}

#[cfg(not(windows))]
pub fn local_utc_offset() -> i64 {
    0
}

#[cfg(windows)]
pub use win::{
    cloak, cursor_position, install, post_close, resize_border, set_dark_mode, set_inner_size,
    set_regions, window_handle, work_area,
};

/// The native "Open" dialog (`IFileOpenDialog`) owned by window `owner`
/// (a [`window_handle`], 0 = none): several files with `multiple`, a
/// folder with `directory`; `filter` is a `(label, "*.a;*.b")` file type
/// offered before "All Files". Blocks until the dialog closes, so call it
/// on a helper thread (COM is initialized apartment-threaded there; the
/// owner window stays responsive but disabled, as with any modal dialog).
/// Empty when canceled or when the dialog could not be shown.
#[cfg(windows)]
pub fn pick_files(
    owner: isize,
    multiple: bool,
    directory: bool,
    filter: Option<(String, String)>,
) -> Vec<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
        FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let filter = filter
        .filter(|_| !directory)
        .map(|(name, spec)| [wide(&name), wide(&spec), wide("All Files"), wide("*.*")]);
    // SAFETY: COM is initialized on this thread for the closure's duration
    // and released after every interface it created is dropped (they live
    // inside the closure); the filter strings outlive `SetFileTypes`, which
    // copies them; each display name is freed once with `CoTaskMemFree`.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let run = || -> windows::core::Result<Vec<std::path::PathBuf>> {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
            if directory {
                options |= FOS_PICKFOLDERS;
            } else {
                options |= FOS_FILEMUSTEXIST;
                if multiple {
                    options |= FOS_ALLOWMULTISELECT;
                }
            }
            dialog.SetOptions(options)?;
            if let Some([name, spec, all, any]) = &filter {
                let specs = [
                    COMDLG_FILTERSPEC {
                        pszName: PCWSTR(name.as_ptr()),
                        pszSpec: PCWSTR(spec.as_ptr()),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: PCWSTR(all.as_ptr()),
                        pszSpec: PCWSTR(any.as_ptr()),
                    },
                ];
                dialog.SetFileTypes(&specs)?;
                dialog.SetFileTypeIndex(1)?;
            }
            let owner = (owner != 0).then_some(HWND(owner as *mut _));
            if dialog.Show(owner).is_err() {
                // Canceled (ERROR_CANCELLED) or no dialog.
                return Ok(Vec::new());
            }
            let items = dialog.GetResults()?;
            let mut out = Vec::new();
            for i in 0..items.GetCount()? {
                let name = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let path = name.to_string();
                CoTaskMemFree(Some(name.0 as *const _));
                if let Ok(path) = path {
                    out.push(std::path::PathBuf::from(path));
                }
            }
            Ok(out)
        };
        let paths = run().unwrap_or_default();
        if init.is_ok() {
            CoUninitialize();
        }
        paths
    }
}

/// The native "Save As" dialog (`IFileSaveDialog`) owned by window `owner`
/// (0 = none), opened in `dir` with `name` proposed and `filter` (label,
/// `*.ext`) as the only file type; asks before overwriting. Blocks like
/// [`pick_files`] (call it on a helper thread). `None` when canceled.
#[cfg(windows)]
pub fn pick_save_path(
    owner: isize,
    dir: Option<&std::path::Path>,
    name: &str,
    filter: (&str, &str),
) -> Option<std::path::PathBuf> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FileSaveDialog,
        IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows::core::PCWSTR;

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (label, spec) = (wide(filter.0), wide(filter.1));
    let ext = wide(filter.1.trim_start_matches("*."));
    let name = wide(name);
    let dir = dir.map(|d| wide(&d.to_string_lossy()));
    // SAFETY: as in `pick_files`: COM is initialized on this thread for the
    // closure's duration and released after every interface it created is
    // dropped; the wide strings outlive the calls that read them; the
    // result's display name is freed once with `CoTaskMemFree`.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let run = || -> windows::core::Result<Option<std::path::PathBuf>> {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            let options = dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_PATHMUSTEXIST
                | FOS_OVERWRITEPROMPT;
            dialog.SetOptions(options)?;
            let specs = [COMDLG_FILTERSPEC {
                pszName: PCWSTR(label.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            }];
            dialog.SetFileTypes(&specs)?;
            dialog.SetDefaultExtension(PCWSTR(ext.as_ptr()))?;
            dialog.SetFileName(PCWSTR(name.as_ptr()))?;
            if let Some(dir) = &dir
                && let Ok(folder) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(dir.as_ptr()), None)
            {
                dialog.SetFolder(&folder)?;
            }
            let owner = (owner != 0).then_some(HWND(owner as *mut _));
            if dialog.Show(owner).is_err() {
                return Ok(None);
            }
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string();
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(path.ok().map(std::path::PathBuf::from))
        };
        let path = run().ok().flatten();
        if init.is_ok() {
            CoUninitialize();
        }
        path
    }
}

#[cfg(not(windows))]
pub fn pick_save_path(
    _owner: isize,
    _dir: Option<&std::path::Path>,
    _name: &str,
    _filter: (&str, &str),
) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(windows))]
pub fn pick_files(
    _owner: isize,
    _multiple: bool,
    _directory: bool,
    _filter: Option<(String, String)>,
) -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// The proxy set up in Windows for the user, as Windows writes it down.
pub struct SystemProxy {
    /// Address of a setup script.
    pub script: String,
    pub servers: String,
    /// Hosts reached directly.
    pub bypass: String,
}

#[cfg(windows)]
pub fn system_proxy() -> Option<SystemProxy> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WinHttpGetIEProxyConfigForCurrentUser,
    };
    let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    // SAFETY: the call fills the live struct.
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) } == 0 {
        return None;
    }
    let take = |text: *mut u16| {
        if text.is_null() {
            return String::new();
        }
        // SAFETY: a null-terminated string of the call above, ours to free,
        // which happens once and after it is copied.
        unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            GlobalFree(text.cast());
            copy
        }
    };
    let found = SystemProxy {
        script: take(config.lpszAutoConfigUrl),
        servers: take(config.lpszProxy),
        bypass: take(config.lpszProxyBypass),
    };
    (!found.script.is_empty() || !found.servers.is_empty()).then_some(found)
}

#[cfg(not(windows))]
pub fn system_proxy() -> Option<SystemProxy> {
    None
}

/// The DNS servers Windows asks, those of the connected adapters.
#[cfg(windows)]
pub fn dns_servers() -> Vec<std::net::IpAddr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_FRIENDLY_NAME, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_FRIENDLY_NAME;
    // (Aligned for the list; the size Microsoft recommends to start with.)
    let mut buffer = vec![0u64; 2 << 10];
    for _ in 0..3 {
        let mut size = (buffer.len() * 8) as u32;
        // SAFETY: the call writes at most `size` bytes into the live buffer.
        let result = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC.into(),
                flags,
                std::ptr::null(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        const TOO_SMALL: u32 = windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
        match result {
            0 => break,
            TOO_SMALL => buffer = vec![0u64; size as usize / 8 + 1],
            _ => return Vec::new(),
        }
    }
    let mut out = Vec::new();
    let mut adapter: *const IP_ADAPTER_ADDRESSES_LH = buffer.as_ptr().cast();
    // SAFETY: the call above (or the zeroed buffer) left a list whose links
    // and addresses all lie in the buffer, which is alive and not written to;
    // each address is as its family says.
    unsafe {
        while let Some(a) = adapter.as_ref() {
            let mut server = a.FirstDnsServerAddress;
            while let Some(s) = server.as_ref()
                && a.OperStatus == IfOperStatusUp
            {
                if let Some(address) = s.Address.lpSockaddr.as_ref() {
                    match address.sa_family {
                        AF_INET => {
                            let v4 = &*s.Address.lpSockaddr.cast::<SOCKADDR_IN>();
                            let bits = u32::from_be(v4.sin_addr.S_un.S_addr);
                            out.push(std::net::Ipv4Addr::from_bits(bits).into());
                        }
                        AF_INET6 => {
                            let v6 = &*s.Address.lpSockaddr.cast::<SOCKADDR_IN6>();
                            out.push(std::net::Ipv6Addr::from(v6.sin6_addr.u.Byte).into());
                        }
                        _ => {}
                    }
                }
                server = s.Next;
            }
            adapter = a.Next;
        }
    }
    out
}

#[cfg(not(windows))]
pub fn dns_servers() -> Vec<std::net::IpAddr> {
    Vec::new()
}

/// The user's regional settings print on US Letter (`LOCALE_IPAPERSIZE`
/// = 1) rather than A4.
#[cfg(windows)]
pub fn letter_paper() -> bool {
    use windows_sys::Win32::Globalization::{
        GetLocaleInfoEx, LOCALE_IPAPERSIZE, LOCALE_RETURN_NUMBER,
    };
    let mut value = 0u32;
    // SAFETY: with LOCALE_RETURN_NUMBER the call writes one DWORD (two
    // WCHARs, as passed) into `value`; a null name is the user default.
    let n = unsafe {
        GetLocaleInfoEx(
            std::ptr::null(),
            LOCALE_IPAPERSIZE | LOCALE_RETURN_NUMBER,
            (&raw mut value).cast::<u16>(),
            2,
        )
    };
    n > 0 && value == 1
}

#[cfg(not(windows))]
pub fn letter_paper() -> bool {
    false
}

/// A printer chosen in the print dialog, with its device context; the
/// print job runs on the thread that opened the dialog.
#[cfg(windows)]
pub struct PrinterJob {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    /// Copies and whether they are collated.
    pub copies: u32,
    pub collate: bool,
    /// Chosen page ranges (1-based, inclusive); empty: all pages.
    pub ranges: Vec<(u32, u32)>,
}

#[cfg(windows)]
impl PrinterJob {
    fn caps(&self, index: windows_sys::Win32::Graphics::Gdi::GET_DEVICE_CAPS_INDEX) -> i32 {
        // SAFETY: a plain query on the live printer DC.
        unsafe { windows_sys::Win32::Graphics::Gdi::GetDeviceCaps(self.dc, index as i32) }
    }

    /// The printer's paper (CSS px, orientation applied) and resolution
    /// (device px per CSS px).
    pub fn paper(&self) -> (lumen_common::geom::Size, f32) {
        use windows_sys::Win32::Graphics::Gdi::{
            LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT, PHYSICALWIDTH,
        };
        let dpi_x = self.caps(LOGPIXELSX).max(1) as f32;
        let dpi_y = self.caps(LOGPIXELSY).max(1) as f32;
        let size = lumen_common::geom::Size::new(
            self.caps(PHYSICALWIDTH) as f32 / dpi_x * 96.0,
            self.caps(PHYSICALHEIGHT) as f32 / dpi_y * 96.0,
        );
        (size, dpi_x / 96.0)
    }

    /// Print `pages` (whole-paper images) as one document named `title`,
    /// each stretched over the physical page. `Ok(false)`: the user
    /// canceled (e.g. the file dialog of "Microsoft Print to PDF").
    pub fn print(
        &self,
        title: &str,
        pages: &mut dyn Iterator<Item = crate::print::PageImage>,
    ) -> Result<bool, String> {
        use windows_sys::Win32::Foundation::{ERROR_CANCELLED, GetLastError};
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, HALFTONE, PHYSICALHEIGHT,
            PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, SRCCOPY, SetStretchBltMode,
            StretchDIBits,
        };
        use windows_sys::Win32::Storage::Xps::{
            AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage,
        };
        let name: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let info = DOCINFOW {
            cbSize: std::mem::size_of::<DOCINFOW>() as i32,
            lpszDocName: name.as_ptr(),
            ..DOCINFOW::default()
        };
        // SAFETY: `info` and `name` outlive the call.
        if unsafe { StartDocW(self.dc, &info) } <= 0 {
            // SAFETY: reads this thread's last error.
            let err = unsafe { GetLastError() };
            return if err == ERROR_CANCELLED {
                Ok(false)
            } else {
                Err(format!("StartDoc failed ({err})"))
            };
        }
        let (width, height) = (self.caps(PHYSICALWIDTH), self.caps(PHYSICALHEIGHT));
        let (off_x, off_y) = (self.caps(PHYSICALOFFSETX), self.caps(PHYSICALOFFSETY));
        for img in pages {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.width as i32,
                    // Negative: top-down rows.
                    biHeight: -(img.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..BITMAPINFOHEADER::default()
                },
                ..BITMAPINFO::default()
            };
            // SAFETY: the DC is live; `img.pixels` holds width × height
            // 32-bit pixels as `bmi` describes and outlives the call.
            let ok = unsafe {
                StartPage(self.dc) > 0
                    && {
                        SetStretchBltMode(self.dc, HALFTONE);
                        StretchDIBits(
                            self.dc,
                            -off_x,
                            -off_y,
                            width,
                            height,
                            0,
                            0,
                            img.width as i32,
                            img.height as i32,
                            img.pixels.as_ptr().cast(),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        ) != 0
                    }
                    && EndPage(self.dc) > 0
            };
            if !ok {
                // SAFETY: as above.
                let err = unsafe { GetLastError() };
                // SAFETY: the document was started on this DC.
                unsafe { AbortDoc(self.dc) };
                return if err == ERROR_CANCELLED {
                    Ok(false)
                } else {
                    Err(format!("printing a page failed ({err})"))
                };
            }
        }
        // SAFETY: the document was started on this DC.
        if unsafe { EndDoc(self.dc) } <= 0 {
            return Err("EndDoc failed".to_owned());
        }
        Ok(true)
    }
}

#[cfg(windows)]
impl Drop for PrinterJob {
    fn drop(&mut self) {
        // SAFETY: the DC came from PrintDlgEx (PD_RETURNDC) and is ours.
        unsafe { windows_sys::Win32::Graphics::Gdi::DeleteDC(self.dc) };
    }
}

/// The printers set up for the user, by name, and the one Windows prefers.
#[cfg(windows)]
pub fn printers() -> (Vec<String>, Option<String>) {
    use windows_sys::Win32::Graphics::Printing::{
        EnumPrintersW, GetDefaultPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL,
        PRINTER_INFO_4W,
    };
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let (mut size, mut count) = (0u32, 0u32);
    // SAFETY: with no buffer the call only tells the size it needs.
    unsafe {
        let nobody = std::ptr::null();
        let none = std::ptr::null_mut();
        EnumPrintersW(flags, nobody, 4, none, 0, &mut size, &mut count);
    }
    // (Aligned for the entries at its start.)
    let mut buffer = vec![0u64; size as usize / 8 + 1];
    let mut names = Vec::new();
    // SAFETY: the call writes at most the size passed into the live buffer:
    // `count` entries, whose strings end in a zero and lie in it, too.
    unsafe {
        let len = (buffer.len() * 8) as u32;
        let at = buffer.as_mut_ptr().cast();
        if EnumPrintersW(flags, std::ptr::null(), 4, at, len, &mut size, &mut count) != 0 {
            let all: *const PRINTER_INFO_4W = buffer.as_ptr().cast();
            for i in 0..count as usize {
                let name = (*all.add(i)).pPrinterName;
                if !name.is_null() {
                    let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                    names.push(String::from_utf16_lossy(std::slice::from_raw_parts(
                        name, len,
                    )));
                }
            }
        }
    }
    names.sort_by_key(|n| n.to_lowercase());
    let mut usual = [0u16; 512];
    let mut len = usual.len() as u32;
    // SAFETY: the buffer has the length passed.
    let known = unsafe { GetDefaultPrinterW(usual.as_mut_ptr(), &mut len) } != 0;
    let usual = known.then(|| {
        let end = usual.iter().position(|&u| u == 0).unwrap_or(usual.len());
        String::from_utf16_lossy(&usual[..end])
    });
    (names, usual)
}

#[cfg(not(windows))]
pub fn printers() -> (Vec<String>, Option<String>) {
    (Vec::new(), None)
}

/// The printer `name` with paper `paper` (`DMPAPER_…`); `Err`: why not.
#[cfg(windows)]
pub fn open_printer(
    name: &str,
    paper: i16,
    landscape: bool,
    color: bool,
) -> Result<PrinterJob, String> {
    use windows_sys::Win32::Graphics::Gdi::{
        CreateDCW, DEVMODEW, DM_COLOR, DM_IN_BUFFER, DM_ORIENTATION, DM_OUT_BUFFER, DM_PAPERSIZE,
        DMCOLOR_COLOR, DMCOLOR_MONOCHROME, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT,
    };
    use windows_sys::Win32::Graphics::Printing::{
        ClosePrinter, DocumentPropertiesW, OpenPrinterW, PRINTER_HANDLE,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let failed = |what: &str| format!("{what} failed ({})", std::io::Error::last_os_error());
    // SAFETY: the name is null-terminated and outlives the calls; the printer
    // is closed once; the device mode lies in a live, zeroed buffer of the
    // size the driver asked for, aligned for it, and is changed only in the
    // public part every one has.
    unsafe {
        let mut printer = PRINTER_HANDLE::default();
        if OpenPrinterW(wide.as_ptr(), &mut printer, std::ptr::null()) == 0 {
            return Err(failed("OpenPrinter"));
        }
        let ask = |out: *mut DEVMODEW, with: *const DEVMODEW, mode| {
            let nobody = std::ptr::null_mut();
            DocumentPropertiesW(nobody, printer, wide.as_ptr(), out, with, mode)
        };
        let size = ask(std::ptr::null_mut(), std::ptr::null(), 0);
        let room = usize::try_from(size)
            .unwrap_or(0)
            .max(size_of::<DEVMODEW>());
        let mut buffer = vec![0u64; room / 8 + 1];
        let mode: *mut DEVMODEW = buffer.as_mut_ptr().cast();
        let known = size > 0 && ask(mode, std::ptr::null(), DM_OUT_BUFFER) >= 0;
        if known {
            let place = &mut (*mode).Anonymous1.Anonymous1;
            place.dmPaperSize = paper;
            place.dmOrientation = match landscape {
                true => DMORIENT_LANDSCAPE as i16,
                false => DMORIENT_PORTRAIT as i16,
            };
            (*mode).dmColor = match color {
                true => DMCOLOR_COLOR,
                false => DMCOLOR_MONOCHROME,
            };
            (*mode).dmFields |= DM_PAPERSIZE | DM_ORIENTATION | DM_COLOR;
            ask(mode, mode, DM_IN_BUFFER | DM_OUT_BUFFER);
        }
        ClosePrinter(printer);
        let mode = if known {
            mode.cast_const()
        } else {
            std::ptr::null()
        };
        let dc = CreateDCW(std::ptr::null(), wide.as_ptr(), std::ptr::null(), mode);
        if dc.is_null() {
            return Err(failed("CreateDC"));
        }
        Ok(PrinterJob {
            dc,
            copies: 1,
            collate: true,
            ranges: Vec::new(),
        })
    }
}

/// The Windows print dialog (printer, copies, page range), modal to
/// `owner`. Blocks until it closes, so call it on a helper thread (COM is
/// initialized apartment-threaded there, as the dialog requires). `None`
/// when canceled or when no dialog could be shown.
#[cfg(windows)]
pub fn print_dialog(owner: isize) -> Option<PrinterJob> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        PD_COLLATE, PD_NOCURRENTPAGE, PD_NOSELECTION, PD_PAGENUMS, PD_RESULT_PRINT, PD_RETURNDC,
        PRINTDLGEXW, PRINTPAGERANGE, PrintDlgExW, START_PAGE_GENERAL,
    };
    const MAX_RANGES: usize = 16;
    let mut ranges = [PRINTPAGERANGE::default(); MAX_RANGES];
    let mut dlg = PRINTDLGEXW {
        lStructSize: std::mem::size_of::<PRINTDLGEXW>() as u32,
        hwndOwner: owner as _,
        Flags: PD_RETURNDC | PD_NOSELECTION | PD_NOCURRENTPAGE,
        nMaxPageRanges: MAX_RANGES as u32,
        lpPageRanges: ranges.as_mut_ptr(),
        nMinPage: 1,
        nMaxPage: 9999,
        nCopies: 1,
        nStartPage: START_PAGE_GENERAL,
        ..PRINTDLGEXW::default()
    };
    // SAFETY: COM is initialized for the call and released after; `dlg`
    // and `ranges` outlive it; the device mode/names handles it returns are
    // freed once here, the DC is owned by the returned job.
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hr = PrintDlgExW(&mut dlg);
        if !dlg.hDevMode.is_null() {
            GlobalFree(dlg.hDevMode);
        }
        if !dlg.hDevNames.is_null() {
            GlobalFree(dlg.hDevNames);
        }
        if init.is_ok() {
            CoUninitialize();
        }
        if hr < 0 || dlg.dwResultAction != PD_RESULT_PRINT || dlg.hDC.is_null() {
            if !dlg.hDC.is_null() {
                windows_sys::Win32::Graphics::Gdi::DeleteDC(dlg.hDC);
            }
            return None;
        }
    }
    let ranges = if dlg.Flags & PD_PAGENUMS != 0 {
        ranges[..(dlg.nPageRanges as usize).min(MAX_RANGES)]
            .iter()
            .map(|r| (r.nFromPage.min(r.nToPage), r.nFromPage.max(r.nToPage)))
            .collect()
    } else {
        Vec::new()
    };
    Some(PrinterJob {
        dc: dlg.hDC,
        copies: dlg.nCopies.max(1),
        collate: dlg.Flags & PD_COLLATE != 0,
        ranges,
    })
}

/// The name of the program Windows opens `scheme:` addresses with.
#[cfg_attr(test, expect(dead_code))]
pub fn program_for(scheme: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::{
        ASSOCF_IS_PROTOCOL, ASSOCSTR, ASSOCSTR_EXECUTABLE, ASSOCSTR_FRIENDLYAPPNAME,
        AssocQueryStringW,
    };
    let scheme: Vec<u16> = scheme.encode_utf16().chain(Some(0)).collect();
    let ask = |what: ASSOCSTR| {
        let mut out = [0u16; 512];
        let mut len = out.len() as u32;
        // SAFETY: NUL-terminated input; `len` is the size of `out`.
        let result = unsafe {
            AssocQueryStringW(
                ASSOCF_IS_PROTOCOL,
                what,
                scheme.as_ptr(),
                std::ptr::null(),
                out.as_mut_ptr(),
                &mut len,
            )
        };
        let end = out.iter().position(|&c| c == 0)?;
        let text = String::from_utf16_lossy(&out[..end]);
        (result == 0 && !text.trim().is_empty()).then_some(text)
    };
    let name = ask(ASSOCSTR_FRIENDLYAPPNAME)?;
    // (There are several and none is chosen: Windows asks which, and calls
    // that program "Pick an app".)
    let undecided = ask(ASSOCSTR_EXECUTABLE)
        .is_some_and(|path| path.to_ascii_lowercase().ends_with("\\openwith.exe"));
    Some(if undecided {
        "another application".to_owned()
    } else {
        name
    })
}

/// Open `url` ([`lumen_common::external::launchable`]) in its program. It is
/// the whole of what Windows gets: no command line, no parameters.
pub fn launch(url: &str) {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, url) = (wide("open"), wide(url));
    // (Windows may take its time to find and start the program.)
    let started = std::thread::Builder::new()
        .name("lumen-external".to_owned())
        .spawn(move || {
            // SAFETY: NUL-terminated strings that outlive the call; COM is
            // initialized for this thread as shell extensions want it.
            unsafe {
                let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                let none = std::ptr::null();
                ShellExecuteW(
                    std::ptr::null_mut(),
                    verb.as_ptr(),
                    url.as_ptr(),
                    none,
                    none,
                    SW_SHOWNORMAL,
                );
                if com.is_ok() {
                    CoUninitialize();
                }
            }
        });
    if let Err(e) = started {
        eprintln!("lumen: external program: {e}");
    }
}

#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::rc::Rc;

    use lumen_common::msg::WindowPlace;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAK, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient,
    };
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWL_STYLE, GWLP_WNDPROC, GetClientRect, GetCursorPos,
        GetWindowLongW, GetWindowRect, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT,
        HTLEFT, HTMAXBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, IsZoomed, NCCALCSIZE_PARAMS,
        PostMessageW, SM_CXSIZEFRAME, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, WM_CLOSE, WM_GETOBJECT,
        WM_NCCALCSIZE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
        WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_QUERYENDSESSION, WNDPROC,
        WS_THICKFRAME,
    };
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{ResizeDirection, Window};

    use crate::frame::{FrameEvent, HitRegions, MaxButtonState, NcHit};

    /// Subclass state; the window procedure runs on the UI thread.
    struct State {
        hwnd: HWND,
        original: WNDPROC,
        regions: HitRegions,
        notify: Rc<dyn Fn(FrameEvent)>,
        /// Pointer state of the non-client maximize button.
        max: MaxButtonState,
    }

    thread_local! {
        /// One entry per subclassed window (every browser window).
        static STATE: RefCell<Vec<State>> = const { RefCell::new(Vec::new()) };
    }

    /// Whether `hwnd` is subclassed.
    fn subclassed(hwnd: HWND) -> bool {
        STATE.with_borrow(|s| s.iter().any(|s| s.hwnd == hwnd))
    }

    fn hwnd(window: &Window) -> Option<HWND> {
        match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        }
    }

    /// `window`'s HWND as an integer (owner of the file dialog, which runs
    /// on another thread); 0 when unknown.
    pub fn window_handle(window: &Window) -> isize {
        hwnd(window).map_or(0, |h| h as isize)
    }

    /// The mouse pointer in `window`'s client area, physical px (also while
    /// an OS drag is over the window, which delivers no pointer moves).
    pub fn cursor_position(window: &Window) -> Option<(f64, f64)> {
        let hwnd = hwnd(window)?;
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: plain queries into a live local on our live window.
        let ok = unsafe { GetCursorPos(&mut p) != 0 && ScreenToClient(hwnd, &mut p) != 0 };
        ok.then_some((f64::from(p.x), f64::from(p.y)))
    }

    /// Subclass `window` for `WM_NCHITTEST`, the non-client maximize button
    /// and a real resize frame: while restored, the left, right and bottom
    /// sizing borders are non-client area again (invisible under DWM, as on
    /// any Windows 10/11 window), so the page reaches the visible window
    /// edge and only the top band resizes from inside. The window grows by
    /// the frame so its client keeps the requested size. A second call for
    /// the same window is ignored.
    pub fn install(window: &Window, notify: Box<dyn Fn(FrameEvent)>) {
        let Some(hwnd) = hwnd(window) else { return };
        if subclassed(hwnd) {
            return;
        }
        // SAFETY: `hwnd` is the live window winit created on this thread;
        // `wnd_proc` matches `WNDPROC` and forwards everything it does not
        // handle to the procedure returned here, which is stored before any
        // message can reach `wnd_proc` (messages are dispatched on this
        // thread, which is busy in this function).
        let original =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, wnd_proc as *const () as isize) };
        // SAFETY: a non-zero previous `GWLP_WNDPROC` is a window procedure
        // pointer; `WNDPROC` is an `Option` of that function pointer type.
        let original: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(original) };
        STATE.with_borrow_mut(|s| {
            s.push(State {
                hwnd,
                original,
                regions: HitRegions::default(),
                notify: Rc::from(notify),
                max: MaxButtonState::default(),
            });
        });
        let (mut client, mut outer) = (empty_rect(), empty_rect());
        // SAFETY: plain queries on our live window into live locals.
        let ok = unsafe {
            GetClientRect(hwnd, &mut client) != 0 && GetWindowRect(hwnd, &mut outer) != 0
        };
        if !ok {
            return;
        }
        let f = if framed(hwnd) {
            frame_insets(hwnd)
        } else {
            empty_rect()
        };
        // SAFETY: repositioning our own window; `SWP_FRAMECHANGED` sends the
        // `WM_NCCALCSIZE` handled below.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                outer.left - f.left,
                outer.top,
                client.right + f.left + f.right,
                client.bottom + f.bottom,
                SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    fn empty_rect() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }
    }

    /// Restored and resizable (not maximized, not fullscreen): the window
    /// has the side and bottom sizing frame.
    fn framed(hwnd: HWND) -> bool {
        // SAFETY: plain queries on a live window handle.
        unsafe {
            IsZoomed(hwnd) == 0 && (GetWindowLongW(hwnd, GWL_STYLE) as u32) & WS_THICKFRAME != 0
        }
    }

    /// The sizing frame's thickness per side (`left`, `right`, `bottom`;
    /// `top` is 0: the client reaches the window top).
    fn frame_insets(hwnd: HWND) -> RECT {
        const SIDE: i32 = 1000;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: SIDE,
            bottom: SIDE,
        };
        // SAFETY: with `wparam` FALSE the default procedure turns the live
        // window rect at `lparam` into the client rect for this window's
        // style, the same computation as our `WM_NCCALCSIZE`.
        unsafe { DefWindowProcW(hwnd, WM_NCCALCSIZE, 0, (&raw mut r) as LPARAM) };
        RECT {
            left: r.left,
            top: 0,
            right: SIDE - r.right,
            bottom: SIDE - r.bottom,
        }
    }

    /// Set the client size (physical px), keeping the position: the outer
    /// size adds the sizing frame (winit's request path assumes none).
    pub fn set_inner_size(window: &Window, w: u32, h: u32) {
        let Some(hwnd) = hwnd(window) else { return };
        let f = if subclassed(hwnd) && framed(hwnd) {
            frame_insets(hwnd)
        } else {
            empty_rect()
        };
        // SAFETY: resizing our own window.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                w as i32 + f.left + f.right,
                h as i32 + f.bottom,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    pub fn set_regions(window: &Window, regions: HitRegions) {
        let Some(hwnd) = hwnd(window) else { return };
        STATE.with_borrow_mut(|s| {
            if let Some(s) = s.iter_mut().find(|s| s.hwnd == hwnd) {
                s.regions = regions;
            }
        });
    }

    /// DWM dark-mode border and system menu.
    pub fn set_dark_mode(window: &Window, dark: bool) {
        let Some(hwnd) = hwnd(window) else { return };
        let value: i32 = dark.into();
        // SAFETY: `value` is a live BOOL for the duration of the call and the
        // size passed matches it.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const value).cast(),
                size_of::<i32>() as u32,
            );
        }
    }

    /// What windows may cover (no taskbar) of the screen that most of the
    /// window at `place` is on, or the nearest: `[x, y, width, height]`,
    /// device px.
    pub fn work_area(place: WindowPlace) -> Option<[i32; 4]> {
        let rect = RECT {
            left: place.x,
            top: place.y,
            right: place.x + place.width,
            bottom: place.y + place.height,
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            rcMonitor: empty_rect(),
            rcWork: empty_rect(),
            dwFlags: 0,
        };
        // SAFETY: plain queries of live locals; the second fills one, whose
        // size `cbSize` gives.
        let known = unsafe {
            let monitor = MonitorFromRect(&raw const rect, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &raw mut info) != 0
        };
        let r = info.rcWork;
        known.then_some([r.left, r.top, r.right - r.left, r.bottom - r.top])
    }

    /// Cloak the window (`--headless`): DWM never shows it, but it keeps
    /// painting and receiving messages like a visible window, so rendering,
    /// automation and captures work unchanged. Returns whether DWM agreed.
    pub fn cloak(window: &Window) -> bool {
        let Some(hwnd) = hwnd(window) else {
            return false;
        };
        let value: i32 = 1;
        // SAFETY: `value` is a live BOOL for the duration of the call and the
        // size passed matches it.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK as u32,
                (&raw const value).cast(),
                size_of::<i32>() as u32,
            ) >= 0
        }
    }

    /// Ask the window to close through the normal `WM_CLOSE` path (winit
    /// turns it into `CloseRequested`).
    pub fn post_close(window: &Window) {
        let Some(hwnd) = hwnd(window) else { return };
        // SAFETY: posting a parameterless message to our own live window.
        unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        }
    }

    /// Side/bottom resize band inside the client, device px: none once the
    /// subclass gives the window its real sizing frame, else the
    /// DPI-aware system metric.
    pub fn resize_border(window: &Window) -> f64 {
        match hwnd(window) {
            Some(h) if subclassed(h) => 0.0,
            h => h.map_or(4.0, border_of),
        }
    }

    fn border_of(hwnd: HWND) -> f64 {
        // SAFETY: plain queries on a live window handle.
        let px = unsafe { GetSystemMetricsForDpi(SM_CXSIZEFRAME, GetDpiForWindow(hwnd)) };
        f64::from(px.max(1))
    }

    fn nc_code(hit: NcHit) -> u32 {
        use ResizeDirection as D;
        match hit {
            NcHit::Client => HTCLIENT,
            NcHit::Caption => HTCAPTION,
            NcHit::MaxButton => HTMAXBUTTON,
            NcHit::Resize(d) => match d {
                D::North => HTTOP,
                D::South => HTBOTTOM,
                D::West => HTLEFT,
                D::East => HTRIGHT,
                D::NorthWest => HTTOPLEFT,
                D::NorthEast => HTTOPRIGHT,
                D::SouthWest => HTBOTTOMLEFT,
                D::SouthEast => HTBOTTOMRIGHT,
            },
        }
    }

    fn hit_test(hwnd: HWND, lparam: LPARAM) -> Option<u32> {
        let mut pt = POINT {
            x: i32::from((lparam & 0xFFFF) as u16 as i16),
            y: i32::from(((lparam >> 16) & 0xFFFF) as u16 as i16),
        };
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `pt`/`rc` are live locals; `hwnd` is our window.
        let (zoomed, ok) = unsafe {
            (
                IsZoomed(hwnd) != 0,
                ScreenToClient(hwnd, &mut pt) != 0 && GetClientRect(hwnd, &mut rc) != 0,
            )
        };
        if !ok {
            return None;
        }
        // Inside the client only the top band resizes (the sides and the
        // bottom are the real frame, answered by `DefWindowProc`).
        let border = if framed(hwnd) { 0.0 } else { border_of(hwnd) };
        STATE.with_borrow(|s| {
            let s = s.iter().find(|s| s.hwnd == hwnd)?;
            let hit = s.regions.nc_hit(
                f64::from(pt.x),
                f64::from(pt.y),
                f64::from(rc.right - rc.left),
                f64::from(rc.bottom - rc.top),
                border,
                zoomed,
            );
            Some(nc_code(hit))
        })
    }

    /// Update `hwnd`'s maximize-button state; returns the event to report.
    fn update(hwnd: HWND, f: impl FnOnce(&mut State) -> Option<FrameEvent>) {
        let out = STATE.with_borrow_mut(|s| {
            let s = s.iter_mut().find(|s| s.hwnd == hwnd)?;
            Some((f(s)?, s.notify.clone()))
        });
        // Called without the borrow held: `notify` may re-enter.
        if let Some((event, notify)) = out {
            notify(event);
        }
    }

    fn track_leave(hwnd: HWND) {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | TME_NONCLIENT,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `tme` is a correctly sized live struct.
        unsafe {
            TrackMouseEvent(&mut tme);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let original = STATE.with_borrow(|s| s.iter().find(|s| s.hwnd == hwnd).map(|s| s.original));
        let Some(original) = original else {
            return 0;
        };
        let forward = || {
            // SAFETY: forwarding the message unchanged to the procedure we
            // replaced, as classic subclassing requires.
            unsafe { CallWindowProcW(original, hwnd, msg, wparam, lparam) }
        };
        let on_max = wparam == HTMAXBUTTON as usize;
        match msg {
            WM_NCCALCSIZE if wparam != 0 && framed(hwnd) => {
                // SAFETY: with `wparam` TRUE, `lparam` points to the
                // system's live `NCCALCSIZE_PARAMS` for this message.
                let params = unsafe { &mut *(lparam as *mut NCCALCSIZE_PARAMS) };
                let top = params.rgrc[0].top;
                // SAFETY: the default procedure computes the standard frame
                // into the same live struct.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
                params.rgrc[0].top = top;
                0
            }
            WM_NCHITTEST => {
                let code = forward();
                if code != HTCLIENT as isize {
                    return code;
                }
                hit_test(hwnd, lparam).map_or(code, |c| c as isize)
            }
            WM_NCMOUSEMOVE => {
                update(hwnd, |s| {
                    let event = s.max.moved(on_max);
                    if on_max && event.is_some() {
                        track_leave(hwnd);
                    }
                    event
                });
                if on_max { 0 } else { forward() }
            }
            WM_NCMOUSELEAVE => {
                update(hwnd, |s| s.max.leave());
                forward()
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if on_max => {
                update(hwnd, |s| {
                    if !s.max.hover {
                        // Pressed without a move seen first: still track
                        // the leave, which ends the press.
                        track_leave(hwnd);
                    }
                    Some(s.max.press())
                });
                0
            }
            WM_NCLBUTTONUP if on_max => {
                update(hwnd, |s| s.max.release());
                0
            }
            WM_QUERYENDSESSION => {
                update(hwnd, |_| Some(FrameEvent::SessionEnding));
                forward()
            }
            WM_NCDESTROY => {
                // SAFETY: restoring the original procedure on our window.
                unsafe {
                    SetWindowLongPtrW(
                        hwnd,
                        GWLP_WNDPROC,
                        original.map_or(0, |f| f as usize as isize),
                    );
                }
                STATE.with_borrow_mut(|s| s.retain(|s| s.hwnd != hwnd));
                super::uia::remove(hwnd as isize);
                forward()
            }
            WM_GETOBJECT => {
                super::uia::answer(hwnd as isize, wparam, lparam).unwrap_or_else(forward)
            }
            _ => forward(),
        }
    }
}

#[cfg(not(windows))]
pub fn install(_window: &Window, _notify: Box<dyn Fn(FrameEvent)>) {}

#[cfg(not(windows))]
pub fn window_handle(_window: &Window) -> isize {
    0
}

#[cfg(not(windows))]
pub fn cursor_position(_window: &Window) -> Option<(f64, f64)> {
    None
}

#[cfg(not(windows))]
pub fn set_regions(_window: &Window, _regions: HitRegions) {}

#[cfg(not(windows))]
pub fn set_dark_mode(_window: &Window, _dark: bool) {}

#[cfg(not(windows))]
pub fn work_area(_place: lumen_common::msg::WindowPlace) -> Option<[i32; 4]> {
    None
}

#[cfg(not(windows))]
pub fn cloak(_window: &Window) -> bool {
    false
}

#[cfg(not(windows))]
pub fn post_close(_window: &Window) {}

#[cfg(not(windows))]
pub fn resize_border(_window: &Window) -> f64 {
    4.0
}

#[cfg(not(windows))]
pub fn set_inner_size(window: &Window, w: u32, h: u32) {
    let _ = window.request_inner_size(winit::dpi::PhysicalSize::new(w, h));
}

/// The clipboard, open; closed when dropped.
#[cfg(windows)]
struct OpenClipboard {
    /// Owns what is put there: Windows wants a window for that.
    window: windows_sys::Win32::Foundation::HWND,
}

#[cfg(windows)]
impl OpenClipboard {
    fn new() -> Option<OpenClipboard> {
        use windows_sys::Win32::System::DataExchange::OpenClipboard as open;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE,
        };
        use windows_sys::w;
        // SAFETY: a window without a place on the screen, of a class of
        // Windows' own, used on this thread only.
        unsafe {
            let none = std::ptr::null_mut();
            let window = CreateWindowExW(
                0,
                w!("STATIC"),
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                none,
                none,
                none,
            );
            if window.is_null() {
                return None;
            }
            // Another program has it for a moment now and then.
            for _ in 0..10 {
                if open(window) != 0 {
                    return Some(OpenClipboard { window });
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            DestroyWindow(window);
        }
        None
    }
}

#[cfg(windows)]
impl Drop for OpenClipboard {
    fn drop(&mut self) {
        // SAFETY: opened and made in `new`, on this thread.
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.window);
        }
    }
}

/// `CF_UNICODETEXT`: UTF-16 with a zero at the end.
#[cfg(windows)]
const UNICODE_TEXT: u32 = 13;

/// Put `text` on the clipboard.
#[cfg(windows)]
pub fn set_clipboard_text(text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let Some(_open) = OpenClipboard::new() else {
        return false;
    };
    // SAFETY: the block is as long as `units`; Windows owns it once
    // `SetClipboardData` took it, otherwise it is freed here.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        if block.is_null() {
            return false;
        }
        let to = GlobalLock(block).cast::<u16>();
        if !to.is_null() {
            std::ptr::copy_nonoverlapping(units.as_ptr(), to, units.len());
            GlobalUnlock(block);
            EmptyClipboard();
            if !SetClipboardData(UNICODE_TEXT, block).is_null() {
                return true;
            }
        }
        GlobalFree(block);
    }
    false
}

/// The clipboard's text, exactly.
#[cfg(windows)]
pub fn clipboard_text() -> Option<String> {
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    let _open = OpenClipboard::new()?;
    // SAFETY: the block belongs to the clipboard, which stays open and
    // unchanged; only its own length is read, up to the zero.
    unsafe {
        let block = GetClipboardData(UNICODE_TEXT);
        if block.is_null() {
            return None;
        }
        let from = GlobalLock(block).cast::<u16>();
        if from.is_null() {
            return None;
        }
        let units = std::slice::from_raw_parts(from, GlobalSize(block) / 2);
        let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(&units[..end]);
        GlobalUnlock(block);
        (!text.is_empty()).then_some(text)
    }
}

/// Set a text value under `HKEY_CURRENT_USER`, making its key.
#[cfg(windows)]
pub fn set_user_registry_text(key: &str, name: &str, value: &str) -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name, value) = (wide(key), wide(name), wide(value));
    // SAFETY: terminated strings; the length counts the value's bytes.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    /// On a clipboard of its own, not the user's: each window station has
    /// one, and this runs in a process that moves to a new station.
    #[test]
    #[cfg(windows)]
    fn text_goes_through_the_clipboard() {
        use std::ptr::null;
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError};
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, OpenClipboard};
        use windows_sys::Win32::System::StationsAndDesktops::{
            CreateDesktopW, CreateWindowStationW, SetProcessWindowStation, SetThreadDesktop,
        };
        const NAME: &str = "sys::tests::text_goes_through_the_clipboard";
        const INSIDE: &str = "LUMEN_TEST_STATION";
        if std::env::var_os(INSIDE).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([NAME, "--exact", "--test-threads=1"])
                .env(INSIDE, "1")
                .status();
            assert!(status.unwrap().success());
            return;
        }
        // SAFETY: a new station and desktop, for this process only.
        unsafe {
            const ALL: u32 = 0x1000_0000; // GENERIC_ALL
            let station = CreateWindowStationW(null(), 0, ALL, null());
            assert!(!station.is_null() && SetProcessWindowStation(station) != 0);
            let name = windows_sys::w!("test");
            let desktop = CreateDesktopW(name, null(), null(), 0, ALL, null());
            assert!(!desktop.is_null() && SetThreadDesktop(desktop) != 0);
            // Windows opens no clipboard at all while the lock screen shows.
            if OpenClipboard(std::ptr::null_mut()) == 0 && GetLastError() == ERROR_ACCESS_DENIED {
                eprintln!("skipping: the computer is locked");
                return;
            }
            CloseClipboard();
        }
        // (An earlier run may have left something: such stations share a name.)
        for text in ["a\r\nb\n\n", " \u{1F600} ä", "x"] {
            assert!(super::set_clipboard_text(text));
            assert_eq!(super::clipboard_text().as_deref(), Some(text));
        }
    }

    #[test]
    #[cfg(windows)]
    fn private_bytes_are_plausible() {
        let bytes = super::process_private_bytes().expect("K32GetProcessMemoryInfo");
        assert!(bytes > 100_000, "{bytes}");
        let used = super::memory_use();
        assert!(
            used.sum() >= used.browser && used.browser > 100_000,
            "{used:?}"
        );
        let memory = super::memory();
        assert!(memory.total > memory.free && memory.free > 0, "{memory:?}");
    }
}
