//! Process-wide Web Audio engine: one audio thread, one WASAPI stream,
//! a mixer for every running context, plus offline contexts and
//! `decodeAudioData`.
//!
//! The tab thread never blocks on this: online contexts own a shared state
//! and an mpsc sender; the audio thread drains commands, renders 128-frame
//! quanta and writes interleaved f32 to the device. With no running context
//! (suspended/closed) the thread blocks on the channel and the device stream
//! is closed, so idle CPU is ~0.

use std::collections::HashMap;
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_common::media::{
    AnalyserMode, AnalyserRing, AudioBufferData, AudioCommand, AudioContextDesc,
    AudioContextHandle, AudioContextState, AudioEngine,
};

use super::decode;
use super::fft;
use super::graph::{Graph, QUANTUM};

const DEVICE_CHANNELS: usize = 2;

fn state_code(state: AudioContextState) -> u8 {
    match state {
        AudioContextState::Suspended => 0,
        AudioContextState::Running => 1,
        AudioContextState::Closed => 2,
    }
}

fn state_from(code: u8) -> AudioContextState {
    match code {
        0 => AudioContextState::Suspended,
        1 => AudioContextState::Running,
        _ => AudioContextState::Closed,
    }
}

/// State shared by an online context's JS handle and the audio thread.
struct OnlineShared {
    rate: f64,
    state: AtomicU8,
    frames: AtomicU64,
    rings: Mutex<HashMap<u32, Arc<AnalyserRing>>>,
    smoothing: Mutex<HashMap<u32, Vec<f32>>>,
    ended: Mutex<Vec<u32>>,
}

impl OnlineShared {
    fn new(rate: f64, state: AudioContextState) -> OnlineShared {
        OnlineShared {
            rate,
            state: AtomicU8::new(state_code(state)),
            frames: AtomicU64::new(0),
            rings: Mutex::new(HashMap::new()),
            smoothing: Mutex::new(HashMap::new()),
            ended: Mutex::new(Vec::new()),
        }
    }

    fn state(&self) -> AudioContextState {
        state_from(self.state.load(Ordering::Acquire))
    }

    fn running(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
    }
}

enum EngineMsg {
    Create { id: u32, shared: Arc<OnlineShared> },
    Command { id: u32, command: AudioCommand },
    Close { id: u32 },
}

/// JS-side handle for an `AudioContext` (online).
struct OnlineHandle {
    id: u32,
    shared: Arc<OnlineShared>,
    tx: Sender<EngineMsg>,
}

impl AudioContextHandle for OnlineHandle {
    fn send(&self, command: AudioCommand) {
        match &command {
            AudioCommand::SetState { state } => {
                self.shared
                    .state
                    .store(state_code(*state), Ordering::Release);
                if *state == AudioContextState::Closed {
                    let _ = self.tx.send(EngineMsg::Close { id: self.id });
                } else {
                    let _ = self.tx.send(EngineMsg::Command {
                        id: self.id,
                        command,
                    });
                }
            }
            AudioCommand::CreateNode {
                node, kind, ring, ..
            } => {
                if *kind == lumen_common::media::AudioNodeKind::Analyser {
                    let ring = ring
                        .clone()
                        .unwrap_or_else(|| Arc::new(AnalyserRing::new()));
                    self.shared
                        .rings
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(*node, ring.clone());
                }
                let _ = self.tx.send(EngineMsg::Command {
                    id: self.id,
                    command: command_with_ring(command, &self.shared),
                });
            }
            AudioCommand::RemoveNode { node } => {
                self.shared
                    .rings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(node);
                let _ = self.tx.send(EngineMsg::Command {
                    id: self.id,
                    command,
                });
            }
            _ => {
                let _ = self.tx.send(EngineMsg::Command {
                    id: self.id,
                    command,
                });
            }
        }
    }

    fn state(&self) -> AudioContextState {
        self.shared.state()
    }

    fn current_time(&self) -> f64 {
        self.shared.frames.load(Ordering::Acquire) as f64 / self.shared.rate
    }

    fn sample_rate(&self) -> f64 {
        self.shared.rate
    }

    fn render_offline(&self) -> Option<AudioBufferData> {
        None
    }

    fn analyser_data(
        &self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
    ) -> Option<Vec<f32>> {
        let ring = self
            .shared
            .rings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&node)
            .cloned()?;
        let n = (fft_size as usize).clamp(32, 32768).next_power_of_two();
        let samples = ring.latest(n);
        Some(analyser_transform_generic(
            &*self.shared,
            node,
            mode,
            &samples,
            n,
            min_db,
            max_db,
            smoothing,
        ))
    }

    fn take_ended(&self) -> Vec<u32> {
        std::mem::take(&mut *self.shared.ended.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Carry the analyser ring created by the handle into the graph command.
fn command_with_ring(command: AudioCommand, shared: &OnlineShared) -> AudioCommand {
    match command {
        AudioCommand::CreateNode {
            node,
            kind,
            count,
            ring,
        } => {
            let ring = ring.or_else(|| {
                shared
                    .rings
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&node)
                    .cloned()
            });
            AudioCommand::CreateNode {
                node,
                kind,
                count,
                ring,
            }
        }
        other => other,
    }
}

/// Offline context: commands queue up and apply to the graph at quantum
/// boundaries; rendering runs once (on a helper thread) and returns the
/// buffer. The tab thread never waits for the render: script processors and
/// worklets answer the render thread while it runs, and their handlers may
/// change the graph and read `currentTime` meanwhile.
struct OfflineHandle {
    graph: Mutex<Graph>,
    /// Commands not yet applied to the graph.
    queued: Mutex<Vec<AudioCommand>>,
    /// Frames rendered so far (`currentTime`).
    frames: AtomicU64,
    state: AtomicU8,
    rate: f64,
    length: usize,
    channels: usize,
    rendered: Mutex<Option<AudioBufferData>>,
    rings: Mutex<HashMap<u32, Arc<AnalyserRing>>>,
    smoothing: Mutex<HashMap<u32, Vec<f32>>>,
}

impl AudioContextHandle for OfflineHandle {
    fn send(&self, command: AudioCommand) {
        if let AudioCommand::SetState { state } = &command {
            self.state.store(state_code(*state), Ordering::Release);
            if *state == AudioContextState::Closed {
                return;
            }
        }
        let mut command = command;
        if let AudioCommand::CreateNode {
            node,
            kind,
            count,
            ring,
        } = &command
            && *kind == lumen_common::media::AudioNodeKind::Analyser
        {
            let ring = ring
                .clone()
                .unwrap_or_else(|| Arc::new(AnalyserRing::new()));
            self.rings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(*node, ring.clone());
            command = AudioCommand::CreateNode {
                node: *node,
                kind: *kind,
                count: *count,
                ring: Some(ring),
            };
        }
        self.queued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(command);
    }

    fn state(&self) -> AudioContextState {
        state_from(self.state.load(Ordering::Acquire))
    }

    fn current_time(&self) -> f64 {
        self.frames.load(Ordering::Acquire).min(self.length as u64) as f64 / self.rate
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn render_offline(&self) -> Option<AudioBufferData> {
        let mut rendered = self.rendered.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(buffer) = rendered.as_ref() {
            return Some(buffer.clone());
        }
        let mut graph = self.graph.lock().unwrap_or_else(|e| e.into_inner());
        let channels = graph.render_offline_with(self.channels, self.length, |graph| {
            let commands =
                std::mem::take(&mut *self.queued.lock().unwrap_or_else(|e| e.into_inner()));
            for command in commands {
                graph.apply(command);
            }
            self.frames.store(graph.frame(), Ordering::Release);
        });
        self.frames.store(self.length as u64, Ordering::Release);
        let buffer = AudioBufferData {
            sample_rate: self.rate,
            channels,
        };
        self.state
            .store(state_code(AudioContextState::Closed), Ordering::Release);
        *rendered = Some(buffer.clone());
        Some(buffer)
    }

    fn analyser_data(
        &self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
    ) -> Option<Vec<f32>> {
        let ring = self
            .rings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&node)
            .cloned()?;
        let n = (fft_size as usize).clamp(32, 32768).next_power_of_two();
        let samples = ring.latest(n);
        let provider = OfflineSmoothing {
            map: &self.smoothing,
        };
        Some(analyser_transform_generic(
            &provider, node, mode, &samples, n, min_db, max_db, smoothing,
        ))
    }

    fn take_ended(&self) -> Vec<u32> {
        Vec::new()
    }
}

struct OfflineSmoothing<'a> {
    map: &'a Mutex<HashMap<u32, Vec<f32>>>,
}

impl SmoothingProvider for OfflineSmoothing<'_> {
    fn smoothing_map(&self) -> &Mutex<HashMap<u32, Vec<f32>>> {
        self.map
    }
}

trait SmoothingProvider {
    fn smoothing_map(&self) -> &Mutex<HashMap<u32, Vec<f32>>>;
}

impl SmoothingProvider for OnlineShared {
    fn smoothing_map(&self) -> &Mutex<HashMap<u32, Vec<f32>>> {
        &self.smoothing
    }
}

#[allow(clippy::too_many_arguments)]
fn analyser_transform_generic<P: SmoothingProvider>(
    provider: &P,
    node: u32,
    mode: AnalyserMode,
    samples: &[f32],
    fft_size: usize,
    min_db: f64,
    max_db: f64,
    smoothing: f64,
) -> Vec<f32> {
    match mode {
        AnalyserMode::ByteTimeDomain => fft::time_to_bytes(samples),
        AnalyserMode::FloatTimeDomain => samples.to_vec(),
        AnalyserMode::ByteFrequency | AnalyserMode::FloatFrequency => {
            let mut prev = provider
                .smoothing_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&node)
                .unwrap_or_default();
            let mags = fft::magnitude_spectrum(samples, fft_size, smoothing as f32, &mut prev);
            provider
                .smoothing_map()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(node, prev);
            if mode == AnalyserMode::ByteFrequency {
                fft::magnitudes_to_bytes(&mags, min_db as f32, max_db as f32)
            } else {
                fft::magnitudes_to_db(&mags, min_db as f32, max_db as f32)
                    .into_iter()
                    .map(|v| if v.is_finite() { v } else { min_db as f32 })
                    .collect()
            }
        }
    }
}

struct Slot {
    graph: Graph,
    shared: Arc<OnlineShared>,
    resampler: Resampler,
}

/// One context's render output resampled from its rate to the device rate.
struct Resampler {
    buf: Vec<f32>,
    pos: f64,
}

impl Resampler {
    fn new() -> Resampler {
        Resampler {
            buf: Vec::new(),
            pos: 0.0,
        }
    }

    fn pull(&mut self, graph: &mut Graph, device_rate: f64, frames: usize, mix: &mut [f32]) {
        let ctx_rate = graph.sample_rate();
        let step = ctx_rate / device_rate.max(1.0);
        for i in 0..frames {
            while (self.pos.floor() as usize + 2) * 2 > self.buf.len() {
                graph.render_quantum();
                let m = graph.mix();
                for j in 0..QUANTUM {
                    self.buf.push(m.l[j]);
                    self.buf.push(m.r[j]);
                }
            }
            let i0 = self.pos.floor() as usize;
            let frac = (self.pos - i0 as f64) as f32;
            let l0 = self.buf[i0 * 2];
            let r0 = self.buf[i0 * 2 + 1];
            let l1 = self.buf[(i0 + 1) * 2];
            let r1 = self.buf[(i0 + 1) * 2 + 1];
            mix[i * 2] += l0 + (l1 - l0) * frac;
            mix[i * 2 + 1] += r0 + (r1 - r0) * frac;
            self.pos += step;
        }
        let consumed = (self.pos.floor() as usize).saturating_sub(1);
        if consumed > 2048 {
            self.buf.drain(..consumed * 2);
            self.pos -= consumed as f64;
        }
    }
}

/// The mixer owns every online context; the audio thread and the unit tests
/// drive it identically.
struct Mixer {
    device_rate: f64,
    contexts: HashMap<u32, Slot>,
    mix_buffer: Vec<f32>,
}

impl Mixer {
    fn new(device_rate: f64) -> Mixer {
        Mixer {
            device_rate,
            contexts: HashMap::new(),
            mix_buffer: Vec::new(),
        }
    }

    fn any_running(&self) -> bool {
        self.contexts.values().any(|s| s.shared.running())
    }

    fn apply(&mut self, msg: EngineMsg) {
        match msg {
            EngineMsg::Create { id, shared } => {
                let rate = shared.rate;
                self.contexts.insert(
                    id,
                    Slot {
                        graph: Graph::new(rate),
                        shared,
                        resampler: Resampler::new(),
                    },
                );
            }
            EngineMsg::Command { id, command } => {
                if let AudioCommand::SetState { state } = &command
                    && let Some(slot) = self.contexts.get_mut(&id)
                {
                    slot.shared
                        .state
                        .store(state_code(*state), Ordering::Release);
                    if *state == AudioContextState::Closed {
                        self.contexts.remove(&id);
                        return;
                    }
                }
                if let Some(slot) = self.contexts.get_mut(&id) {
                    slot.graph.apply(command);
                }
            }
            EngineMsg::Close { id } => {
                self.contexts.remove(&id);
            }
        }
    }

    fn apply_all(&mut self, rx: &Receiver<EngineMsg>) {
        while let Ok(msg) = rx.try_recv() {
            self.apply(msg);
        }
    }

    /// Fill `frames` device-rate interleaved stereo frames (additive) and
    /// publish each context's clock and `ended` list.
    fn mix_into(&mut self, frames: usize) -> &[f32] {
        self.mix_buffer.clear();
        self.mix_buffer.resize(frames * 2, 0.0);
        for slot in self.contexts.values_mut() {
            if !slot.shared.running() {
                continue;
            }
            slot.resampler.pull(
                &mut slot.graph,
                self.device_rate,
                frames,
                &mut self.mix_buffer,
            );
            slot.shared
                .frames
                .store(slot.graph.frame(), Ordering::Release);
            let ended = slot.graph.take_ended();
            if !ended.is_empty() {
                slot.shared
                    .ended
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(ended);
            }
        }
        &self.mix_buffer
    }
}

// ---------------------------------------------------------------------------
// Device sinks
// ---------------------------------------------------------------------------

trait Sink {
    fn available(&mut self) -> u32;
    /// Writes whole frames; returns the frames consumed.
    fn write(&mut self, samples: &[f32]) -> usize;
}

#[cfg(windows)]
struct DeviceSink(crate::sys::AudioOut);

#[cfg(windows)]
impl Sink for DeviceSink {
    fn available(&mut self) -> u32 {
        self.0.available().unwrap_or(0)
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        self.0.write(samples).unwrap_or(0) as usize
    }
}

/// Real-time paced sink used when there is no output device (and by the
/// `LUMEN_AUDIO_NULL` test hook) so contexts still advance and
/// `LUMEN_AUDIO_DUMP` captures the mix.
struct NullSink {
    rate: f64,
    start: Instant,
    written: u64,
}

impl NullSink {
    fn new(rate: f64) -> NullSink {
        NullSink {
            rate,
            start: Instant::now(),
            written: 0,
        }
    }
}

impl Sink for NullSink {
    fn available(&mut self) -> u32 {
        let elapsed = self.start.elapsed().as_secs_f64();
        let target = (elapsed * self.rate) as u64;
        target
            .saturating_sub(self.written)
            .min(4096)
            .try_into()
            .unwrap_or(4096)
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        let frames = samples.len() / DEVICE_CHANNELS;
        self.written += frames as u64;
        frames
    }
}

/// `LUMEN_AUDIO_DUMP=<path>`: write the rendered device mix as 32-bit float
/// WAV, for headless verification of audible output.
struct WavDump {
    file: std::fs::File,
    frames: u32,
    rate: u32,
}

impl WavDump {
    fn from_env(rate: f64) -> Option<WavDump> {
        let path = std::env::var_os("LUMEN_AUDIO_DUMP")?;
        let mut file = std::fs::File::create(path).ok()?;
        write_wav_header(&mut file, rate as u32, 0).ok()?;
        Some(WavDump {
            file,
            frames: 0,
            rate: rate as u32,
        })
    }

    fn write(&mut self, samples: &[f32]) {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        if self.file.write_all(&bytes).is_ok() {
            self.frames += (samples.len() / DEVICE_CHANNELS) as u32;
        }
    }
}

impl Drop for WavDump {
    fn drop(&mut self) {
        let _ = self.file.seek(SeekFrom::Start(0));
        let _ = write_wav_header(&mut self.file, self.rate, self.frames);
    }
}

fn write_wav_header(file: &mut std::fs::File, rate: u32, frames: u32) -> std::io::Result<()> {
    let channels: u16 = DEVICE_CHANNELS as u16;
    let bits: u16 = 32;
    let block = channels as u32 * (bits as u32 / 8);
    let data = frames.saturating_mul(block);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&3u16.to_le_bytes())?; // IEEE float
    file.write_all(&channels.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&(rate * block).to_le_bytes())?;
    file.write_all(&(block as u16).to_le_bytes())?;
    file.write_all(&bits.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data.to_le_bytes())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------

fn run_engine(rx: Receiver<EngineMsg>, device_rate: f64) {
    #[cfg(windows)]
    let _com = crate::sys::com::ComGuard::new();
    let mut mixer = Mixer::new(device_rate);
    let mut sink: Option<Box<dyn Sink>> = None;
    let mut dump = WavDump::from_env(device_rate);
    let null = std::env::var_os("LUMEN_AUDIO_NULL").is_some();

    loop {
        if !mixer.any_running() {
            // No device stream and no rendering while every context is
            // suspended/closed: block until a command arrives.
            if sink.is_some() {
                sink = None;
            }
            match rx.recv() {
                Ok(msg) => mixer.apply(msg),
                Err(_) => break,
            }
            continue;
        }
        if sink.is_none() {
            sink = Some(open_sink(device_rate, null));
        }
        mixer.apply_all(&rx);
        if !mixer.any_running() {
            continue;
        }
        let Some(dev) = sink.as_mut() else {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        };
        let available = dev.available();
        if available >= QUANTUM as u32 {
            let frames = (available as usize / QUANTUM) * QUANTUM;
            if frames == 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            let samples = mixer.mix_into(frames);
            if let Some(dump) = dump.as_mut() {
                dump.write(samples);
            }
            let written = dev.write(samples);
            if written == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn open_sink(device_rate: f64, null: bool) -> Box<dyn Sink> {
    #[cfg(windows)]
    if !null && let Ok(out) = crate::sys::AudioOut::new(device_rate as u32, DEVICE_CHANNELS as u16)
    {
        return Box::new(DeviceSink(out));
    }
    let _ = null;
    Box::new(NullSink::new(device_rate))
}

// ---------------------------------------------------------------------------
// Public engine
// ---------------------------------------------------------------------------

/// Process-wide engine handle. Cheap; the audio thread starts on the first
/// context and stays blocked whenever nothing is running.
pub struct WebAudioEngine {
    tx: Sender<EngineMsg>,
    device_rate: f64,
    next_id: AtomicU64,
}

impl std::fmt::Debug for WebAudioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebAudioEngine")
            .field("device_rate", &self.device_rate)
            .finish_non_exhaustive()
    }
}

impl Default for WebAudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WebAudioEngine {
    pub fn new() -> WebAudioEngine {
        let device_rate = {
            #[cfg(windows)]
            {
                crate::sys::wasapi::device_sample_rate()
                    .map(|r| r as f64)
                    .unwrap_or(48_000.0)
            }
            #[cfg(not(windows))]
            {
                48_000.0
            }
        };
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("lumen-webaudio".to_owned())
            .spawn(move || run_engine(rx, device_rate))
            .expect("spawn web audio thread");
        WebAudioEngine {
            tx,
            device_rate,
            next_id: AtomicU64::new(1),
        }
    }

    fn next_id(&self) -> u32 {
        (self.next_id.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff) as u32
    }
}

impl AudioEngine for WebAudioEngine {
    fn device_sample_rate(&self) -> f64 {
        self.device_rate
    }

    fn create_context(&self, desc: AudioContextDesc) -> Option<Arc<dyn AudioContextHandle>> {
        let rate = if desc.sample_rate > 0.0 {
            desc.sample_rate.clamp(3000.0, 768_000.0)
        } else {
            self.device_rate
        };
        if desc.offline {
            let graph = Graph::new(rate);
            let handle = OfflineHandle {
                graph: Mutex::new(graph),
                queued: Mutex::new(Vec::new()),
                frames: AtomicU64::new(0),
                state: AtomicU8::new(state_code(AudioContextState::Suspended)),
                rate,
                length: desc.length as usize,
                channels: desc.channels.max(1) as usize,
                rendered: Mutex::new(None),
                rings: Mutex::new(HashMap::new()),
                smoothing: Mutex::new(HashMap::new()),
            };
            return Some(Arc::new(handle));
        }
        let state = if desc.running {
            AudioContextState::Running
        } else {
            AudioContextState::Suspended
        };
        let shared = Arc::new(OnlineShared::new(rate, state));
        let id = self.next_id();
        let handle = Arc::new(OnlineHandle {
            id,
            shared: shared.clone(),
            tx: self.tx.clone(),
        });
        let _ = self.tx.send(EngineMsg::Create { id, shared });
        Some(handle)
    }

    fn decode(&self, bytes: &[u8], sample_rate: f64) -> Result<AudioBufferData, String> {
        decode::decode(bytes, sample_rate)
    }
}

impl Drop for OnlineHandle {
    fn drop(&mut self) {
        if self.shared.state() != AudioContextState::Closed {
            let _ = self.tx.send(EngineMsg::Close { id: self.id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::media::AudioNodeKind;

    #[test]
    fn current_time_advances_only_while_running() {
        let rate = 48_000.0;
        let shared = Arc::new(OnlineShared::new(rate, AudioContextState::Running));
        let mut mixer = Mixer::new(rate);
        mixer.apply(EngineMsg::Create {
            id: 1,
            shared: shared.clone(),
        });
        mixer.apply(EngineMsg::Command {
            id: 1,
            command: AudioCommand::CreateNode {
                node: 1,
                kind: AudioNodeKind::Oscillator,
                count: 1,
                ring: None,
            },
        });
        mixer.apply(EngineMsg::Command {
            id: 1,
            command: AudioCommand::Start {
                node: 1,
                when: 0.0,
                offset: 0.0,
                duration: 0.0,
            },
        });
        mixer.mix_into(1024);
        let running_frames = shared.frames.load(Ordering::Acquire);
        assert!(running_frames >= 1024, "running frames {running_frames}");

        shared
            .state
            .store(state_code(AudioContextState::Suspended), Ordering::Release);
        mixer.mix_into(1024);
        let suspended_frames = shared.frames.load(Ordering::Acquire);
        assert_eq!(
            running_frames, suspended_frames,
            "time moved while suspended"
        );

        shared
            .state
            .store(state_code(AudioContextState::Running), Ordering::Release);
        mixer.mix_into(512);
        assert!(shared.frames.load(Ordering::Acquire) > suspended_frames);
    }

    #[test]
    fn offline_context_renders_deterministically() {
        let handle = OfflineHandle {
            graph: Mutex::new(Graph::new(48_000.0)),
            queued: Mutex::new(Vec::new()),
            frames: AtomicU64::new(0),
            state: AtomicU8::new(state_code(AudioContextState::Suspended)),
            rate: 48_000.0,
            length: 480,
            channels: 2,
            rendered: Mutex::new(None),
            rings: Mutex::new(HashMap::new()),
            smoothing: Mutex::new(HashMap::new()),
        };
        handle.send(AudioCommand::CreateNode {
            node: 1,
            kind: AudioNodeKind::Oscillator,
            count: 1,
            ring: None,
        });
        handle.send(AudioCommand::SetParam {
            node: 1,
            param: 0,
            value: 1000.0,
        });
        handle.send(AudioCommand::CreateNode {
            node: 2,
            kind: AudioNodeKind::Gain,
            count: 1,
            ring: None,
        });
        handle.send(AudioCommand::SetParam {
            node: 2,
            param: 0,
            value: 0.5,
        });
        handle.send(AudioCommand::Connect {
            src: 1,
            dst: 2,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
        handle.send(AudioCommand::Connect {
            src: 2,
            dst: 0,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
        handle.send(AudioCommand::Start {
            node: 1,
            when: 0.0,
            offset: 0.0,
            duration: 0.0,
        });
        let a = handle.render_offline().expect("rendered");
        assert_eq!(a.channels.len(), 2);
        assert_eq!(a.frames(), 480);
        let expected = 0.5 * (std::f32::consts::TAU * 1000.0 * 1.0 / 48_000.0).sin();
        assert!((a.channels[0][1] - expected).abs() < 1e-5);
        let b = handle.render_offline().expect("cached");
        assert_eq!(a, b);
        assert_eq!(handle.state(), AudioContextState::Closed);
    }

    #[test]
    fn mix_sums_contexts() {
        let rate = 48_000.0;
        let mut mixer = Mixer::new(rate);
        for id in 1..=2 {
            let shared = Arc::new(OnlineShared::new(rate, AudioContextState::Running));
            mixer.apply(EngineMsg::Create {
                id,
                shared: shared.clone(),
            });
            mixer.apply(EngineMsg::Command {
                id,
                command: AudioCommand::CreateNode {
                    node: 1,
                    kind: AudioNodeKind::ConstantSource,
                    count: 1,
                    ring: None,
                },
            });
            mixer.apply(EngineMsg::Command {
                id,
                command: AudioCommand::Connect {
                    src: 1,
                    dst: 0,
                    output: 0,
                    input: 0,
                    param: u8::MAX,
                },
            });
            mixer.apply(EngineMsg::Command {
                id,
                command: AudioCommand::Start {
                    node: 1,
                    when: 0.0,
                    offset: 0.0,
                    duration: 0.0,
                },
            });
        }
        let out = mixer.mix_into(512);
        assert!((out[0] - 2.0).abs() < 1e-6, "{}", out[0]);
    }

    #[test]
    fn analyser_reports_signal() {
        let rate = 48_000.0;
        let shared = Arc::new(OnlineShared::new(rate, AudioContextState::Running));
        let ring = Arc::new(AnalyserRing::new());
        shared.rings.lock().unwrap().insert(2, ring.clone());
        let mut mixer = Mixer::new(rate);
        mixer.apply(EngineMsg::Create {
            id: 1,
            shared: shared.clone(),
        });
        for (node, kind, kind_ring) in [
            (1u32, AudioNodeKind::Oscillator, None),
            (2, AudioNodeKind::Analyser, Some(ring.clone())),
        ] {
            mixer.apply(EngineMsg::Command {
                id: 1,
                command: AudioCommand::CreateNode {
                    node,
                    kind,
                    count: 1,
                    ring: kind_ring,
                },
            });
        }
        mixer.apply(EngineMsg::Command {
            id: 1,
            command: AudioCommand::Connect {
                src: 1,
                dst: 2,
                output: 0,
                input: 0,
                param: u8::MAX,
            },
        });
        mixer.apply(EngineMsg::Command {
            id: 1,
            command: AudioCommand::Connect {
                src: 2,
                dst: 0,
                output: 0,
                input: 0,
                param: u8::MAX,
            },
        });
        mixer.apply(EngineMsg::Command {
            id: 1,
            command: AudioCommand::Start {
                node: 1,
                when: 0.0,
                offset: 0.0,
                duration: 0.0,
            },
        });
        mixer.mix_into(2048);
        let data = analyser_transform_generic(
            &*shared,
            2,
            AnalyserMode::FloatTimeDomain,
            &ring.latest(256),
            256,
            -100.0,
            -30.0,
            0.8,
        );
        assert!(data.iter().any(|v| v.abs() > 0.1));
    }
}
