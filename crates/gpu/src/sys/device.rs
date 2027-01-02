//! The Direct3D device all pages share, and the compiler of its shaders.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, HMODULE};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_DEVICE_HUNG,
    DXGI_GPU_PREFERENCE_MINIMUM_POWER, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice3, IDXGIFactory6,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{HRESULT, Interface, PCSTR, Result, s, w};

use crate::command::Stage;

/// The card that needs the least power of those a screen is connected to: it
/// is awake anyway. (Another one would be woken.)
pub fn adapter() -> Result<IDXGIAdapter1> {
    // SAFETY: plain calls.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
        let by_power = |i| {
            factory
                .EnumAdapterByGpuPreference::<IDXGIAdapter1>(i, DXGI_GPU_PREFERENCE_MINIMUM_POWER)
        };
        let awake = |adapter: &IDXGIAdapter1| {
            let real = adapter
                .GetDesc1()
                .is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0);
            real && adapter.EnumOutputs(0).is_ok()
        };
        (0..)
            .map_while(|i| by_power(i).ok())
            .find(awake)
            .ok_or_else(|| E_FAIL.into())
    }
}

/// Whether a program has the whole screen to itself.
pub fn full_screen_game() -> bool {
    use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    // SAFETY: a question without arguments.
    let state = unsafe { SHQueryUserNotificationState() };
    state.is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN)
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The device of this process, as long as a page uses it.
pub struct Device {
    pub device: ID3D11Device,
    pub level: D3D_FEATURE_LEVEL,
    /// The page whose state the context has; to be locked by who draws.
    pub context: Mutex<Context>,
}

pub struct Context {
    pub context: ID3D11DeviceContext,
    pub page: u64,
    /// Bytes of pictures dropped since the last [`Device::trim`], and when
    /// that was.
    dropped: u64,
    trimmed: Instant,
}

/// The driver keeps the memory of what was dropped, for more of the same
/// size: a canvas that is resized thirty times leaves 350 MB behind. With so
/// many bytes dropped it has to give them back,
const KEPT: u64 = 8 << 20;
/// but not more often than this.
const TRIM_INTERVAL: Duration = Duration::from_millis(500);

// SAFETY: the device is free-threaded, and the context is only used by the
// thread that holds its lock.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

impl Device {
    /// `software`: Windows' own rasterizer, for tests.
    fn new(software: bool) -> Result<Device> {
        let card = (!software).then(|| adapter()?.cast::<IDXGIAdapter>());
        let card = card.transpose()?;
        let (mut device, mut context, mut level) = (None, None, D3D_FEATURE_LEVEL::default());
        // SAFETY: valid out-pointers.
        unsafe {
            D3D11CreateDevice(
                card.as_ref(),
                if software {
                    D3D_DRIVER_TYPE_WARP
                } else {
                    D3D_DRIVER_TYPE_UNKNOWN
                },
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG::default(),
                Some(&[D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )?;
        }
        Ok(Device {
            device: device.ok_or(E_FAIL)?,
            level,
            context: Mutex::new(Context {
                context: context.ok_or(E_FAIL)?,
                page: 0,
                dropped: 0,
                trimmed: Instant::now(),
            }),
        })
    }

    /// Pictures of `bytes` were dropped, by commands the card has by now.
    pub fn dropped(&self, held: &mut Context, bytes: u64) {
        held.dropped += bytes;
        if held.dropped > KEPT && held.trimmed.elapsed() >= TRIM_INTERVAL {
            self.trim(held);
        }
    }

    /// Have the driver give back what it does not use.
    pub fn trim(&self, held: &mut Context) {
        (held.dropped, held.trimmed) = (0, Instant::now());
        if let Ok(device) = self.device.cast::<IDXGIDevice3>() {
            // SAFETY: a plain call; the lock on the context is held.
            unsafe { device.Trim() };
        }
    }

    pub fn shared(software: bool) -> Result<Arc<Device>> {
        static SHARED: Mutex<Weak<Device>> = Mutex::new(Weak::new());
        let mut shared = lock(&SHARED);
        // (A lost device stays with the pages that lost it.)
        if let Some(device) = shared.upgrade().filter(|d| d.lost().is_none()) {
            return Ok(device);
        }
        let device = Arc::new(Device::new(software)?);
        *shared = Arc::downgrade(&device);
        Ok(device)
    }

    /// The device is gone; `true`: because of what it was told to do.
    pub fn lost(&self) -> Option<bool> {
        // SAFETY: plain call.
        let reason = unsafe { self.device.GetDeviceRemovedReason() };
        reason
            .err()
            .map(|e| e.code() == HRESULT(DXGI_ERROR_DEVICE_HUNG.0))
    }
}

// --- shaders ----------------------------------------------------------------

type D3DCompile = unsafe extern "system" fn(
    *const c_void,
    usize,
    PCSTR,
    *const c_void,
    *const c_void,
    PCSTR,
    PCSTR,
    u32,
    u32,
    *mut Option<ID3DBlob>,
    *mut Option<ID3DBlob>,
) -> HRESULT;

const SKIP_OPTIMIZATION: u32 = 1 << 2;

/// The compiler of Windows, loaded with the first shader.
fn compiler() -> Option<D3DCompile> {
    static COMPILER: LazyLock<Option<D3DCompile>> = LazyLock::new(|| {
        // SAFETY: a library of the system, which stays loaded; the function
        // has the documented type.
        unsafe {
            let library =
                LoadLibraryExW(w!("d3dcompiler_47.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
            let function = GetProcAddress(library.ok()?, s!("D3DCompile"))?;
            Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                D3DCompile,
            >(function))
        }
    });
    *COMPILER
}

fn bytes(blob: &ID3DBlob) -> Vec<u8> {
    // SAFETY: the blob owns this many bytes as long as it lives.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
            .to_vec()
    }
}

fn compile_once(
    code: &str,
    stage: Stage,
    modern: bool,
    flags: u32,
) -> std::result::Result<Vec<u8>, String> {
    let compile = compiler().ok_or("d3dcompiler_47.dll is missing")?;
    let target = match (stage, modern) {
        (Stage::Vertex, true) => s!("vs_5_0"),
        (Stage::Geometry, true) => s!("gs_5_0"),
        (Stage::Pixel, true) => s!("ps_5_0"),
        (Stage::Vertex, false) => s!("vs_4_1"),
        (Stage::Geometry, false) => s!("gs_4_1"),
        (Stage::Pixel, false) => s!("ps_4_1"),
    };
    let (mut out, mut errors) = (None, None);
    // SAFETY: the source is `code.len()` bytes; no includes and no macros;
    // valid out-pointers.
    let result = unsafe {
        compile(
            code.as_ptr().cast(),
            code.len(),
            PCSTR::null(),
            std::ptr::null(),
            std::ptr::null(),
            s!("main"),
            target,
            flags,
            0,
            &mut out,
            &mut errors,
        )
    };
    match out {
        Some(blob) if result.is_ok() => Ok(bytes(&blob)),
        _ => Err(errors.map_or_else(
            || format!("{result}"),
            |e| String::from_utf8_lossy(&bytes(&e)).into_owned(),
        )),
    }
}

pub type Compiled = std::result::Result<Arc<[u8]>, String>;

/// Machine code that is being made.
#[derive(Clone)]
pub struct Making(Arc<(Mutex<Option<Compiled>>, Condvar)>);

/// What was compiled lately or is being compiled, by stage and source: pages
/// make the same shaders again and again, and many of them at once (Mapbox:
/// the same eight times in a row).
#[derive(Default)]
struct Known {
    shaders: HashMap<(Stage, String), Making>,
    /// Of sources and machine code that is done.
    bytes: usize,
}

impl Known {
    /// What `key` stands for is ready; failures are not kept.
    fn done(&mut self, key: &(Stage, String), made: &Compiled) {
        let Ok(code) = made else {
            self.shaders.remove(key);
            return;
        };
        self.bytes += key.1.len() + code.len();
        if self.bytes > KNOWN {
            self.bytes = 0;
            self.shaders.retain(|_, making| !making.is_done());
        }
    }
}

/// Most of [`Known::bytes`].
const KNOWN: usize = 8 << 20;
/// How long a page waits for a shader.
const PATIENCE: Duration = Duration::from_secs(20);
/// Shaders compiled at the same time.
const AT_ONCE: usize = 3;

static CACHE: Mutex<Option<Known>> = Mutex::new(None);
static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

fn compile(stage: Stage, code: &str, again: &str, modern: bool) -> Compiled {
    let first = compile_once(code, stage, modern, 0);
    let result = match first {
        Err(_) if !again.is_empty() => compile_once(again, stage, modern, 0),
        first => first,
    };
    // (It gives up on some that are fine without its optimizations.)
    let result =
        result.or_else(|why| compile_once(code, stage, modern, SKIP_OPTIMIZATION).map_err(|_| why));
    result.map(Arc::from)
}

impl Making {
    pub fn start(stage: Stage, code: &str, again: &str, modern: bool) -> Making {
        let key = (stage, code.to_owned());
        let making = {
            let mut cache = lock(&CACHE);
            match cache.get_or_insert_default().shaders.entry(key.clone()) {
                Entry::Occupied(known) => return known.get().clone(),
                Entry::Vacant(free) => free
                    .insert(Making(Arc::new((Mutex::new(None), Condvar::new()))))
                    .clone(),
            }
        };
        let (to, of, again) = (making.clone(), key.clone(), again.to_owned());
        let run = move || {
            let (count, ended) = &RUNNING;
            let mut running = lock(count);
            while *running >= AT_ONCE {
                running = ended.wait(running).unwrap_or_else(PoisonError::into_inner);
            }
            *running += 1;
            drop(running);
            let made = compile(of.0, &of.1, &again, modern);
            *lock(count) -= 1;
            ended.notify_one();
            to.end(&of, made);
        };
        let thread = std::thread::Builder::new()
            .name("webgl-shader".to_owned())
            // (The compiler goes deep; only what it uses is taken.)
            .stack_size(16 << 20)
            .spawn(run);
        if let Err(e) = thread {
            making.end(&key, Err(e.to_string()));
        }
        making
    }

    /// The compiler is through with it.
    fn end(&self, key: &(Stage, String), made: Compiled) {
        self.finish(made.clone());
        if let Some(known) = &mut *lock(&CACHE) {
            known.done(key, &made);
        }
    }

    fn is_done(&self) -> bool {
        lock(&self.0.0).is_some()
    }

    fn finish(&self, made: Compiled) {
        *lock(&self.0.0) = Some(made);
        self.0.1.notify_all();
    }

    /// The code, or why there is none; also after [`PATIENCE`]. (Some shaders
    /// keep the compiler busy for hours.)
    pub fn wait(&self) -> Compiled {
        let made = self
            .0
            .1
            .wait_timeout_while(lock(&self.0.0), PATIENCE, |made| made.is_none());
        let (made, _) = made.unwrap_or_else(PoisonError::into_inner);
        let late = || Err("the compiler takes too long".to_owned());
        made.clone().unwrap_or_else(late)
    }
}

/// `made` or an error.
pub fn some<T>(made: Option<T>) -> Result<T> {
    made.ok_or_else(|| E_FAIL.into())
}

/// The same object as a more general one.
pub fn cast<T: Interface>(from: &impl Interface) -> Result<T> {
    from.cast()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mapbox links the same program eight times in a row: while the first is
    /// being compiled, the others wait for it.
    #[test]
    fn the_same_shader_is_compiled_once() {
        // (Keeps the compiler busy for a while.)
        const CODE: &str = "cbuffer C : register(b0) { float4 c[64]; };\n\
            float4 main(float4 p : SV_Position) : SV_Target {\n\
            float4 v = p; [unroll] for (uint i = 0u; i < 200u; i++)\n\
            v = sin(v * c[i % 64u] + v.yzwx); return v; }";
        let start = || Making::start(Stage::Pixel, CODE, "", true);
        let (first, second) = (start(), start());
        assert!(Arc::ptr_eq(&first.0, &second.0));
        let (a, b) = (first.wait().unwrap(), second.wait().unwrap());
        assert!(Arc::ptr_eq(&a, &b));
        // What does not compile is tried again.
        let wrong = || Making::start(Stage::Pixel, "nonsense", "", true);
        let first = wrong();
        assert!(first.wait().is_err());
        for _ in 0..100 {
            if !Arc::ptr_eq(&first.0, &wrong().0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the failure stays");
    }
}
