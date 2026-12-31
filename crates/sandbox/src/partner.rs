//! A process without rights that is no servant: both sides send when they
//! have something to say, and neither waits for the other to take it.
//!
//! A message is its length and that many bytes. Sending puts it into a queue
//! that a thread writes out, so a process that hangs never holds up the
//! browser; one that lets too much pile up is ended.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

use crate::Role;
use crate::broker::Helper;
use crate::sys::{self, Section};

/// Most memory (commit) that all pages of a site get together.
pub const MEMORY: usize = 8 << 30;

/// The longest message (a form with files in it).
pub const MAX_MESSAGE: usize = 256 << 20;

/// Most bytes that wait to be written before the other side counts as lost.
const MOST_WAITING: usize = 512 << 20;

/// The way to the other side. Clones share it.
#[derive(Clone)]
pub struct Outbox(Arc<Out>);

struct Out {
    queue: Mutex<Sender<Vec<u8>>>,
    waiting: AtomicUsize,
    /// The other side is gone, or takes nothing.
    closed: AtomicBool,
}

impl Outbox {
    fn new(mut pipe: File) -> io::Result<Outbox> {
        let (queue, messages): (_, Receiver<Vec<u8>>) = channel();
        let out = Arc::new(Out {
            queue: Mutex::new(queue),
            waiting: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        });
        let own = Arc::downgrade(&out);
        std::thread::Builder::new()
            .name("lumen-site-out".to_owned())
            .stack_size(64 << 10)
            .spawn(move || {
                let mut batch = Vec::new();
                while let Ok(message) = messages.recv() {
                    // (Small ones go together: one write, one wake-up.)
                    let mut taken = message.len();
                    batch.clear();
                    frame(&message, &mut batch);
                    while batch.len() < 64 << 10
                        && let Ok(message) = messages.try_recv()
                    {
                        taken += message.len();
                        frame(&message, &mut batch);
                    }
                    let written = pipe.write_all(&batch);
                    if batch.capacity() > 1 << 20 {
                        batch = Vec::new();
                    }
                    let Some(out) = own.upgrade() else { return };
                    out.waiting.fetch_sub(taken, Ordering::Relaxed);
                    if written.is_err() {
                        out.closed.store(true, Ordering::Release);
                        return;
                    }
                }
            })?;
        Ok(Outbox(out))
    }

    /// `false`: the other side is gone (or takes nothing any more).
    pub fn send(&self, message: Vec<u8>) -> bool {
        let out = &self.0;
        if message.len() > MAX_MESSAGE || out.closed.load(Ordering::Acquire) {
            return false;
        }
        let waiting = out.waiting.fetch_add(message.len(), Ordering::Relaxed);
        if waiting > MOST_WAITING {
            out.closed.store(true, Ordering::Release);
            return false;
        }
        let queue = out.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.send(message).is_ok()
    }

    /// The other side has gone, or has let too much pile up.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }
}

fn frame(message: &[u8], batch: &mut Vec<u8>) {
    batch.extend_from_slice(&(message.len() as u32).to_le_bytes());
    batch.extend_from_slice(message);
}

/// What arrives.
pub struct Inbox(File);

impl Inbox {
    /// The next message; `Err` when the other side is gone or breaks the
    /// rules.
    pub fn receive(&mut self) -> io::Result<Vec<u8>> {
        let mut len = [0; 4];
        self.0.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_MESSAGE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "too long"));
        }
        // (Grows with what arrives, not with what was announced.)
        let mut message = Vec::with_capacity(len.min(1 << 20));
        if (&mut self.0).take(len as u64).read_to_end(&mut message)? != len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(message)
    }
}

/// The process, seen from the browser. It ends when this is dropped.
pub struct Partner {
    helper: Helper,
}

impl Partner {
    /// Start `program` (Lumen itself) for a site, with at most `memory` bytes.
    pub fn start(program: &Path, memory: usize) -> io::Result<(Partner, Outbox, Inbox)> {
        let helper = Helper::start(&sys::where_now(program), Role::Site, memory)?;
        let (rx, tx) = helper.pipes()?;
        Ok((Partner { helper }, Outbox::new(tx)?, Inbox(rx)))
    }

    pub(crate) fn process(&self) -> &std::os::windows::io::OwnedHandle {
        &self.helper.process.process
    }

    pub fn id(&self) -> u32 {
        self.helper.process.id()
    }

    pub fn ended(&self) -> bool {
        self.helper.process.ended()
    }

    pub fn end(&self) {
        self.helper.process.end();
    }

    /// Memory that the process writes and the browser only reads, and the
    /// name of it there.
    pub fn memory(&self, len: usize) -> io::Result<(Shared, u64)> {
        let section = Section::new(len)?;
        let there = section.give(Some(&self.helper.process.process))?;
        Ok((Shared(section), there))
    }
}

/// Memory that a process writes, in the browser, which only reads it.
pub struct Shared(Section);

impl Shared {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Copy the pixels from the `at`th on. (As [`Shared::append_to`].)
    pub fn copy_pixels(&self, at: usize, out: &mut [u32]) {
        self.0.copy_pixels(at, out);
    }

    /// Append the bytes `part` to `out`. Whoever writes them may do so at any
    /// time: they are copied once, and only the copy is looked at.
    pub fn append_to(&self, part: std::ops::Range<usize>, out: &mut Vec<u8>) {
        self.0.append_to(part, out);
    }
}

/// The same memory in the process that writes it.
pub struct Given(Section);

impl Given {
    /// What [`Partner::memory`] gave.
    pub fn new(there: u64, len: usize) -> io::Result<Given> {
        sys::given_section(there, len).map(Given)
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.0.bytes_mut()
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        self.0.pixels_mut()
    }
}

/// The pipes of a process for a site ([`crate::broker::run_helper`] calls
/// `serve` with them).
pub fn connect(to: crate::channel::Answerer) -> io::Result<(Outbox, Inbox)> {
    let (rx, tx) = to.into_pipes();
    Ok((Outbox::new(tx)?, Inbox(rx)))
}
