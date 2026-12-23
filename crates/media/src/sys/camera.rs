//! Cameras through a Media Foundation source reader.
//!
//! One thread per open camera; all tracks of the process that want the same
//! camera share it (a camera delivers one format at a time).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use lumen_common::permissions::{CameraFormat, CaptureResult};
use lumen_common::tracks::{FramePool, PixelFormat, TrackKind, TrackSource, now_us};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_YUV_MATRIX, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MFCreateAttributes,
    MFCreateDeviceSource, MFCreateMediaType, MFCreateSourceReaderFromMediaSource,
    MFMediaType_Video, MFVideoFormat_MJPG, MFVideoFormat_NV12, MFVideoTransferMatrix_BT709,
};
use windows::core::{HRESULT, HSTRING};

use super::com::ComGuard;
use super::nv12::{Geometry, geometry_of};
use crate::convert::Crop;

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// Largest picture asked from a camera (Chrome's limit is far higher; a
/// 4K stream already costs 250 MB/s).
const MAX_SIZE: (u32, u32) = (3840, 2160);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The cameras running now, by symbolic link.
static OPEN: LazyLock<Mutex<HashMap<String, Arc<Camera>>>> = LazyLock::new(Mutex::default);

struct Camera {
    format: CameraFormat,
    sources: Mutex<Vec<Arc<TrackSource>>>,
    closing: AtomicBool,
    /// Set while the device is open.
    device: Mutex<Option<Device>>,
}

struct Device(IMFMediaSource);

// SAFETY: Media Foundation's objects are free-threaded; every thread that
// uses one is in the multithreaded apartment (`ComGuard`).
unsafe impl Send for Device {}

impl Camera {
    /// Release the device now, from a thread that may use COM.
    fn close(self: &Arc<Camera>) {
        self.closing.store(true, Ordering::Release);
        let camera = Arc::clone(self);
        let shutdown = move || {
            let _com = ComGuard::new();
            camera.shutdown();
        };
        // (Without a thread the reader notices at its next frame.)
        let _ = std::thread::Builder::new()
            .name("lumen-camera-close".to_owned())
            .spawn(shutdown);
    }

    fn shutdown(&self) {
        if let Some(device) = lock(&self.device).take() {
            // SAFETY: valid source; a pending `ReadSample` returns with an
            // error.
            let _ = unsafe { device.0.Shutdown() };
        }
    }

    /// A new source of this camera.
    fn attach(camera: &Arc<Camera>, id: &str) -> Arc<TrackSource> {
        let (weak, id) = (Arc::downgrade(camera), id.to_owned());
        // The source to drop is found by its being idle: it has no tracks.
        let slot: Arc<Mutex<Option<std::sync::Weak<TrackSource>>>> = Arc::default();
        let own = Arc::clone(&slot);
        let source = TrackSource::new(TrackKind::Video, move || {
            let Some(camera) = weak.upgrade() else { return };
            let own = lock(&own).take();
            // `open` attaches under the same lock.
            let mut open = lock(&OPEN);
            let mut sources = lock(&camera.sources);
            sources.retain(|s| {
                own.as_ref()
                    .is_none_or(|own| own.as_ptr() != Arc::as_ptr(s))
            });
            if sources.is_empty() {
                camera.close();
                if open.get(&id).is_some_and(|c| Arc::ptr_eq(c, &camera)) {
                    open.remove(&id);
                }
            }
        });
        *lock(&slot) = Some(Arc::downgrade(&source));
        source.set_video_size(camera.format.width, camera.format.height);
        lock(&camera.sources).push(Arc::clone(&source));
        source
    }
}

fn device_source(id: &str) -> windows::core::Result<IMFMediaSource> {
    super::mf_startup()?;
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: valid out-pointer; attribute writes on the new store.
    unsafe {
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
        attributes.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        attributes.SetString(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            &HSTRING::from(id),
        )?;
        MFCreateDeviceSource(&attributes)
    }
}

fn source_reader(source: &IMFMediaSource) -> windows::core::Result<IMFSourceReader> {
    let mut attributes: Option<IMFAttributes> = None;
    // SAFETY: valid out-pointer and interfaces.
    unsafe {
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        MFCreateSourceReaderFromMediaSource(source, &attributes)
    }
}

/// The camera's own types with their format.
fn native_types(reader: &IMFSourceReader) -> Vec<(CameraFormat, IMFMediaType)> {
    let mut out = Vec::new();
    // (A camera lists some hundred types at most.)
    for index in 0..4096 {
        // SAFETY: valid reader; past the last type it fails.
        let Ok(native) = (unsafe { reader.GetNativeMediaType(STREAM, index) }) else {
            break;
        };
        // SAFETY: attribute reads on a valid media type.
        let (size, rate) = unsafe {
            (
                native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0),
                native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0),
            )
        };
        let (width, height) = ((size >> 32) as u32, size as u32);
        let (num, den) = ((rate >> 32) as u32, rate as u32);
        if width == 0 || height == 0 || width > MAX_SIZE.0 || height > MAX_SIZE.1 || num == 0 {
            continue;
        }
        let format = CameraFormat {
            width,
            height,
            rate: f64::from(num) / f64::from(den.max(1)),
        };
        out.push((format, native));
    }
    out
}

/// The formats of camera `id`. Its light stays off: nothing streams.
pub fn formats(id: &str) -> Vec<CameraFormat> {
    static KNOWN: LazyLock<Mutex<HashMap<String, Vec<CameraFormat>>>> =
        LazyLock::new(Mutex::default);
    if let Some(known) = lock(&KNOWN).get(id) {
        return known.clone();
    }
    let _com = ComGuard::new();
    let Ok(source) = device_source(id) else {
        return Vec::new();
    };
    let mut out: Vec<CameraFormat> = Vec::new();
    if let Ok(reader) = source_reader(&source) {
        for (format, _) in native_types(&reader) {
            if !out.contains(&format) {
                out.push(format);
            }
        }
    }
    // SAFETY: valid source; required to release the device.
    let _ = unsafe { source.Shutdown() };
    if !out.is_empty() {
        lock(&KNOWN).insert(id.to_owned(), out.clone());
    }
    out
}

/// Open camera `id`, or join it when it already runs (then its running
/// format counts).
pub fn open(id: &str, format: CameraFormat) -> CaptureResult {
    // Held until the camera runs: a second request waits and joins.
    let mut open = lock(&OPEN);
    if let Some(camera) = open.get(id) {
        return Ok(Camera::attach(camera, id));
    }
    let camera = Arc::new(Camera {
        format,
        sources: Mutex::default(),
        closing: AtomicBool::new(false),
        device: Mutex::default(),
    });
    let (ready, started) = channel();
    let (run_id, run_camera) = (id.to_owned(), Arc::clone(&camera));
    std::thread::Builder::new()
        .name("lumen-camera".to_owned())
        .spawn(move || run(&run_id, &run_camera, &ready))
        .map_err(|e| e.to_string())?;
    started.recv().map_err(|e| e.to_string())??;
    open.insert(id.to_owned(), Arc::clone(&camera));
    Ok(Camera::attach(&camera, id))
}

/// Hand a sample's picture to the camera's sources.
fn publish(
    sample: &IMFSample,
    shape: &Geometry,
    bt709: bool,
    pool: &mut FramePool,
    sources: &[Arc<TrackSource>],
) {
    // SAFETY: valid sample.
    let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
        return;
    };
    let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
    // SAFETY: valid out-pointers; unlocked below.
    if unsafe { buffer.Lock(&mut ptr, None, Some(&mut len)) }.is_err() {
        return;
    }
    let needed = shape.stride * shape.height as usize * 3 / 2;
    if !ptr.is_null() && len as usize >= needed {
        // SAFETY: `len` valid bytes until `Unlock`.
        let data = unsafe { std::slice::from_raw_parts(ptr, needed) };
        let Crop {
            x,
            y,
            width,
            height,
        } = shape.crop;
        let frame = pool.frame(width, height, PixelFormat::Nv12, |f| {
            f.bt709 = bt709;
            f.timestamp_us = now_us();
            let (w, h) = (width as usize, height as usize);
            let (luma, chroma) = f.data.split_at_mut(w * h);
            let from = |row: usize| &data[row * shape.stride + x as usize..][..w];
            for (i, row) in luma.chunks_exact_mut(w).enumerate() {
                row.copy_from_slice(from(y as usize + i));
            }
            let first = shape.height as usize + y as usize / 2;
            for (i, row) in chroma.chunks_exact_mut(w).enumerate() {
                row.copy_from_slice(from(first + i));
            }
        });
        for source in sources {
            source.push_video(Arc::clone(&frame));
        }
    }
    // SAFETY: matches the successful `Lock`.
    let _ = unsafe { buffer.Unlock() };
}

/// The reading thread. A camera that stalls keeps it inside `ReadSample`
/// until [`Camera::close`] shuts the device down.
fn run(id: &str, camera: &Arc<Camera>, ready: &Sender<Result<(), String>>) {
    let _com = ComGuard::new();
    let (reader, shape, bt709) = match start(id, camera) {
        Ok(started) => started,
        Err(e) => {
            camera.shutdown();
            let _ = ready.send(Err(format!("camera: {e}")));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut pool = FramePool::default();
    while !camera.closing.load(Ordering::Acquire) {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: valid out-pointers; blocks until the next frame.
        let read = unsafe {
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
        };
        let bad = (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32;
        if read.is_err() || flags & bad != 0 {
            break;
        }
        if let Some(sample) = sample {
            let sources = lock(&camera.sources).clone();
            if sources.iter().any(|s| s.wanted()) {
                publish(&sample, &shape, bt709, &mut pool, &sources);
            }
        }
    }
    drop(reader);
    camera.shutdown();
    if !camera.closing.load(Ordering::Acquire) {
        // The device is gone or broken.
        lock(&OPEN).retain(|_, c| !Arc::ptr_eq(c, camera));
        let sources = std::mem::take(&mut *lock(&camera.sources));
        for source in sources {
            source.end();
        }
    }
}

fn start(id: &str, camera: &Camera) -> windows::core::Result<(IMFSourceReader, Geometry, bool)> {
    // A camera closed a moment ago may still be busy.
    let mut tries = 0;
    let source = loop {
        match device_source(id) {
            Ok(source) => break source,
            Err(e) if tries == 3 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    };
    *lock(&camera.device) = Some(Device(source.clone()));
    let reader = source_reader(&source)?;
    // Uncompressed formats first: the reader converts anything to NV12, but
    // MJPEG costs a decoder.
    let rank = |t: &IMFMediaType| {
        // SAFETY: attribute read.
        let subtype = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        if subtype == MFVideoFormat_NV12 {
            0
        } else if subtype == MFVideoFormat_MJPG {
            2
        } else {
            1
        }
    };
    let native = native_types(&reader)
        .into_iter()
        .filter(|(format, _)| *format == camera.format)
        .map(|(_, t)| t)
        .min_by_key(rank)
        .ok_or_else(windows::core::Error::empty)?;
    // SAFETY: valid reader and media types.
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(STREAM, true)?;
        reader.SetCurrentMediaType(STREAM, None, &native)?;
        let output = MFCreateMediaType()?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        reader.SetCurrentMediaType(STREAM, None, &output)?;
        let current = reader.GetCurrentMediaType(STREAM)?;
        let geometry = geometry_of(&current)
            .map_err(|e| windows::core::Error::new(HRESULT(-1), e.to_string()))?;
        let bt709 = match current.GetUINT32(&MF_MT_YUV_MATRIX) {
            Ok(matrix) => matrix == MFVideoTransferMatrix_BT709.0 as u32,
            Err(_) => crate::yuv::default_bt709(geometry.crop.height),
        };
        Ok((reader, geometry, bt709))
    }
}
