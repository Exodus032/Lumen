//! Between a page's WebGL context and the card: a thread per context that
//! hands over its commands and brings the pictures back, so that the page
//! waits for neither.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use lumen_sandbox::broker::{Broker, Session};
use lumen_sandbox::channel::Answerer;
use lumen_sandbox::wire::{Malformed, Reader, Result as WireResult, Writer};

use crate::command::{Format, Id, Layer};
use crate::sys::{self, Page};

/// `0`: WebGL never runs on the graphics card.
const SWITCH: &str = "LUMEN_WEBGL_HARDWARE";
/// How often to look whether a game runs.
const LOOK: Duration = Duration::from_secs(2);
/// Pictures on their way to the page: with more than this it waits.
const AHEAD: usize = 2;
/// A canvas that draws nothing for so long gives the memory back that only
/// drawing takes.
const REST_AFTER: Duration = Duration::from_secs(3);
/// So often may contexts bring the card down (a draw without an end resets it
/// after two seconds, for every program) before Lumen leaves it alone.
const FORGIVEN: usize = 3;

// Questions.
const OPEN: u8 = 1;
const RUN: u8 = 2;
const SHOW: u8 = 3;
const READ: u8 = 4;
const CHECK: u8 = 5;
const COUNT: u8 = 6;
const REST: u8 = 7;

// Answers.
const DONE: u8 = 0;
/// Not possible; the body says why.
const REFUSED: u8 = 1;
/// The card is gone; the body: 1 because of what this page did.
const LOST: u8 = 2;

static PROCESS: OnceLock<Arc<Broker>> = OnceLock::new();

/// The driver runs in the helper of `broker`
/// ([`lumen_sandbox::Role::Webgl`]) from now on.
pub fn isolate(broker: Arc<Broker>) {
    let _ = PROCESS.set(broker);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Contexts that brought the card down.
static RESETS: AtomicUsize = AtomicUsize::new(0);

/// Whether a new context may have the card: never without a helper process
/// for the driver, nor while a program has the whole screen to itself.
pub fn allowed() -> bool {
    static SWITCHED: OnceLock<bool> = OnceLock::new();
    let on = *SWITCHED.get_or_init(|| std::env::var_os(SWITCH).is_none_or(|v| v != "0"));
    on && PROCESS.get().is_some() && RESETS.load(Ordering::Relaxed) < FORGIVEN && !game_runs()
}

/// Whether a program has the whole screen to itself. (Asking costs a few
/// microseconds, but some hundred times a second would be too much.)
pub fn game_runs() -> bool {
    static SEEN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut seen = lock(&SEEN);
    match *seen {
        Some((when, runs)) if when.elapsed() < LOOK => runs,
        _ => {
            let runs = sys::full_screen_game();
            *seen = Some((Instant::now(), runs));
            runs
        }
    }
}

/// Why a context lost the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// There is none, or it cannot do what the page wants.
    Refused,
    /// It was reset, or its driver ended.
    Gone,
    /// The same because of what this context did, as far as one can tell.
    Guilty,
}

// --- the helper's side ------------------------------------------------------

/// One context as it answers questions, wherever that is.
struct Server {
    page: Option<Page>,
    /// What went wrong: nothing works from then on.
    broken: Option<(Loss, String)>,
}

/// Has a place for that many bytes written.
type Room<'a> = &'a mut dyn FnMut(usize, &mut dyn FnMut(&mut [u8]));

/// An answer; its pixels are in the buffer that was asked for.
struct Reply {
    tag: u8,
    body: Vec<u8>,
}

impl Reply {
    fn done(body: Vec<u8>) -> Reply {
        Reply { tag: DONE, body }
    }
}

impl Server {
    fn new() -> Server {
        Server {
            page: None,
            broken: None,
        }
    }

    fn failed(&mut self, why: &windows::core::Error) {
        let lost = self.page.as_ref().and_then(Page::lost);
        let loss = match lost {
            Some(true) => Loss::Guilty,
            Some(false) => Loss::Gone,
            None => Loss::Refused,
        };
        self.broken.get_or_insert((loss, why.to_string()));
    }

    /// `room(len)`: a place for that many bytes of pixels, all of which are
    /// written.
    fn answer(&mut self, tag: u8, body: &[u8], room: Room<'_>) -> WireResult<Reply> {
        let mut r = Reader::new(body);
        if tag == OPEN {
            match Page::open(r.bool()?) {
                Ok(page) => self.page = Some(page),
                Err(e) => self.failed(&e),
            }
        }
        let Some(page) = self.page.as_mut().filter(|_| self.broken.is_none()) else {
            return Ok(self.gone());
        };
        let mut failure = None;
        if tag != REST
            && let Err(e) = page.wake()
        {
            self.failed(&e);
            return Ok(self.gone());
        }
        let Some(page) = self.page.as_mut() else {
            return Ok(self.gone());
        };
        let reply = match tag {
            OPEN => {
                let mut w = Writer::new();
                for format in [Format::Rgba8, Format::Rgba16F, Format::D24S8] {
                    w.u32(page.samples(format));
                }
                Reply::done(w.finish())
            }
            RUN => {
                failure = page.run(r.rest()).err();
                Reply::done(Vec::new())
            }
            SHOW => {
                let (id, way) = (r.u32()?, r.u32()?);
                let Some((w, h)) = page.picture(id) else {
                    return Ok(refused("no picture"));
                };
                room(w as usize * h as usize * 4, &mut |out| {
                    failure = page.show(id, way, out).err();
                });
                let mut to = Writer::new();
                to.u32(w).u32(h);
                Reply::done(to.finish())
            }
            READ => {
                let at = Layer {
                    image: r.u32()?,
                    layer: r.u32()?,
                };
                let rect = [r.u32()?, r.u32()?, r.u32()?, r.u32()?];
                let Some((format, size)) = page.readable(at) else {
                    return Ok(refused("an image that cannot be read"));
                };
                let ends = [
                    u64::from(rect[0]) + u64::from(rect[2]),
                    u64::from(rect[1]) + u64::from(rect[3]),
                ];
                if ends[0] > size[0].into() || ends[1] > size[1].into() {
                    return Ok(refused("beyond the image"));
                }
                let len = rect[2] as usize * rect[3] as usize * format.bytes();
                room(len, &mut |out| {
                    failure = page.read(at, rect, out).err();
                });
                Reply::done(vec![format as u8])
            }
            CHECK => {
                let mut ids = Vec::new();
                for _ in 0..r.u32()? {
                    ids.push(r.u32()?);
                }
                match page.check(&ids) {
                    Ok(()) => Reply::done(Vec::new()),
                    Err(why) => refused(&why),
                }
            }
            REST => {
                let mut spent = Vec::new();
                for _ in 0..r.u32()? {
                    spent.push(r.u32()?);
                }
                page.rest(&spent);
                Reply::done(Vec::new())
            }
            COUNT => match page.count(r.u32()?, r.bool()?) {
                Ok(count) => {
                    let mut w = Writer::new();
                    w.bool(count.is_some()).u64(count.unwrap_or(0));
                    Reply::done(w.finish())
                }
                Err(e) => {
                    failure = Some(e);
                    refused("")
                }
            },
            _ => return Err(Malformed),
        };
        if let Some(e) = failure {
            self.failed(&e);
            return Ok(self.gone());
        }
        Ok(reply)
    }

    fn gone(&self) -> Reply {
        let (loss, why) = match &self.broken {
            Some((loss, why)) => (*loss, why.as_str()),
            None => (Loss::Refused, "no device"),
        };
        let mut w = Writer::new();
        w.u8(loss as u8).str(why);
        Reply {
            tag: LOST,
            body: w.finish(),
        }
    }
}

fn refused(why: &str) -> Reply {
    let mut end = why.len().min(4096);
    while !why.is_char_boundary(end) {
        end -= 1;
    }
    Reply {
        tag: REFUSED,
        body: why.as_bytes()[..end].to_vec(),
    }
}

/// One conversation of a [`lumen_sandbox::Role::Webgl`] helper: a context.
pub fn serve(mut to: Answerer) {
    let mut server = Server::new();
    while let Ok((tag, body)) = to.question() {
        if tag == RUN {
            // (Whether that went well the next answer says: the page's thread
            // goes on meanwhile.)
            let early = server.broken.is_none();
            if early && to.answer(DONE, Vec::new(), &[]).is_err() {
                return;
            }
            let Ok(reply) = server.answer(tag, &body, &mut |_, _| {}) else {
                return;
            };
            if !early && to.answer(reply.tag, reply.body, &[]).is_err() {
                return;
            }
            continue;
        }
        let (mut pixels, mut large, mut hung_up) = (0, Vec::new(), false);
        let reply = server.answer(tag, &body, &mut |len, write| {
            pixels = len;
            match to.scratch(len) {
                Ok(Some(room)) => write(room),
                Ok(None) => {
                    large.resize(len, 0);
                    write(&mut large);
                }
                Err(_) => hung_up = true,
            }
        });
        let Ok(reply) = reply else {
            return;
        };
        let answered = if hung_up {
            return;
        } else if reply.tag != DONE || pixels == 0 {
            to.answer(reply.tag, reply.body, &[])
        } else if large.is_empty() {
            to.answer_from_room(reply.tag, reply.body, pixels)
        } else {
            to.answer(reply.tag, reply.body, &[&large])
        };
        if answered.is_err() {
            return;
        }
    }
}

// --- the page's side --------------------------------------------------------

/// Copies the pixels to where they belong; `false`: they do not fit there.
pub type Fill<'a> = &'a mut dyn FnMut(&mut [u8]) -> bool;

/// Takes a finished picture and its size.
type Shown = Box<dyn FnOnce((u32, u32), Fill<'_>) + Send>;

/// The images whose contents nobody needs any more once a picture was seen.
pub type Spent = Box<dyn Fn() -> Vec<Id> + Send>;

enum Task {
    Run(Vec<u8>),
    Show(Id, u32, Shown, Spent),
    Read(Layer, [u32; 4], Sender<(Format, Vec<u8>)>),
    Check(Vec<Id>, Sender<Result<(), String>>),
    Count(Id, bool, Sender<Option<u64>>),
}

/// What a context's thread tells the page.
#[derive(Default)]
struct State {
    loss: Option<(Loss, String)>,
    /// Pictures asked for that did not arrive.
    ahead: usize,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

/// A WebGL context's way to the card.
pub struct Card {
    tasks: Sender<Task>,
    shared: Shared,
    /// Samples of colours, half floats and depths.
    pub samples: [u32; 3],
}

enum Link {
    Remote(Box<Session>),
    /// In this process (tests).
    Here(Box<Server>, Vec<u8>),
}

struct Answered {
    tag: u8,
    body: Vec<u8>,
    pixels: usize,
}

/// Whose fault it is that the helper is gone.
fn ended(session: &Session) -> Loss {
    if session.guilty() {
        Loss::Guilty
    } else {
        Loss::Gone
    }
}

impl Link {
    fn ask(&mut self, tag: u8, fields: &[u8], data: &[u8]) -> Result<Answered, Loss> {
        match self {
            Link::Remote(session) => {
                let answer = session.ask(tag, fields, data);
                let answer = answer.map_err(|_| ended(session))?;
                Ok(Answered {
                    tag: answer.tag,
                    body: answer.body,
                    pixels: answer.pixels,
                })
            }
            Link::Here(server, pixels) => {
                pixels.clear();
                let question = [fields, data].concat();
                let reply = server.answer(tag, &question, &mut |len, write| {
                    pixels.resize(len, 0);
                    write(pixels);
                });
                let reply = reply.map_err(|_| Loss::Refused)?;
                Ok(Answered {
                    tag: reply.tag,
                    body: reply.body,
                    pixels: pixels.len(),
                })
            }
        }
    }

    /// All pixels of the last answer.
    fn pixels(&mut self, out: &mut [u8]) -> Result<(), Loss> {
        match self {
            Link::Remote(session) => session.pixels_to(out).map_err(|_| ended(session)),
            Link::Here(_, pixels) => {
                out.copy_from_slice(pixels);
                Ok(())
            }
        }
    }

    /// The helper says things that make no sense.
    fn distrust(&mut self) -> Loss {
        if let Link::Remote(session) = self {
            session.distrust();
        }
        Loss::Guilty
    }
}

/// The answer unless the context is lost.
fn sound(answer: Answered) -> Result<Answered, (Loss, String)> {
    if answer.tag != LOST {
        return Ok(answer);
    }
    let mut r = Reader::new(&answer.body);
    let loss = match r.u8() {
        Ok(0) => Loss::Refused,
        Ok(1) => Loss::Gone,
        _ => Loss::Guilty,
    };
    Err((loss, r.str().unwrap_or_default().to_owned()))
}

fn work(link: &mut Link, task: Task) -> Result<(), (Loss, String)> {
    let stopped = |loss| (loss, "the helper process stopped".to_owned());
    match task {
        Task::Run(batch) => {
            sound(link.ask(RUN, &batch, &[]).map_err(stopped)?)?;
        }
        Task::Show(id, way, shown, _) => {
            let mut w = Writer::new();
            w.u32(id).u32(way);
            let answer = sound(link.ask(SHOW, &w.finish(), &[]).map_err(stopped)?)?;
            if answer.tag != DONE {
                return Ok(());
            }
            let mut r = Reader::new(&answer.body);
            let size = r.u32().and_then(|w| Ok((w, r.u32()?)));
            let bytes = |(w, h): (u32, u32)| u64::from(w) * u64::from(h) * 4;
            let Some(size) = size.ok().filter(|s| bytes(*s) == answer.pixels as u64) else {
                return Err(stopped(link.distrust()));
            };
            let mut result = None;
            shown(size, &mut |out| {
                let fits = out.len() == answer.pixels && result.is_none();
                if fits {
                    result = Some(link.pixels(out));
                }
                fits && matches!(result, Some(Ok(())))
            });
            match result {
                Some(result) => result.map_err(stopped)?,
                None => {
                    // (The canvas has another size by now.)
                    let mut nowhere = vec![0; answer.pixels];
                    link.pixels(&mut nowhere).map_err(stopped)?;
                }
            }
        }
        Task::Read(at, rect, reply) => {
            let mut w = Writer::new();
            w.u32(at.image).u32(at.layer);
            for v in rect {
                w.u32(v);
            }
            let answer = sound(link.ask(READ, &w.finish(), &[]).map_err(stopped)?)?;
            if answer.tag != DONE {
                return Ok(());
            }
            let format = answer.body.first().map(|f| usize::from(*f));
            let format = format.and_then(|f| Format::ALL.get(f)).copied();
            let texels = u64::from(rect[2]) * u64::from(rect[3]);
            let sound = |f: &Format| texels * f.bytes() as u64 == answer.pixels as u64;
            let Some(format) = format.filter(sound) else {
                return Err(stopped(link.distrust()));
            };
            let mut pixels = vec![0; answer.pixels];
            link.pixels(&mut pixels).map_err(stopped)?;
            let _ = reply.send((format, pixels));
        }
        Task::Check(ids, reply) => {
            let mut w = Writer::new();
            w.u32(ids.len() as u32);
            for id in ids {
                w.u32(id);
            }
            let answer = sound(link.ask(CHECK, &w.finish(), &[]).map_err(stopped)?)?;
            let _ = reply.send(if answer.tag == DONE {
                Ok(())
            } else {
                Err(String::from_utf8_lossy(&answer.body).into_owned())
            });
        }
        Task::Count(id, wait, reply) => {
            let mut w = Writer::new();
            w.u32(id).bool(wait);
            let answer = sound(link.ask(COUNT, &w.finish(), &[]).map_err(stopped)?)?;
            let mut r = Reader::new(&answer.body);
            let known = r.bool().unwrap_or(false);
            let count = r.u64().unwrap_or(0);
            let _ = reply.send(known.then_some(count));
        }
    }
    Ok(())
}

fn rest(link: &mut Link, spent: &[Id]) -> Result<(), (Loss, String)> {
    let mut w = Writer::new();
    w.u32(spent.len() as u32);
    for id in spent {
        w.u32(*id);
    }
    let answer = link.ask(REST, &w.finish(), &[]);
    sound(answer.map_err(|loss| (loss, "the helper process stopped".to_owned()))?).map(drop)
}

fn open(software: bool) -> Result<(Link, [u32; 3]), (Loss, String)> {
    let mut link = match PROCESS.get().filter(|_| !software) {
        Some(broker) => {
            let session = broker.session();
            let session = session.map_err(|e| (Loss::Refused, e.to_string()))?;
            Link::Remote(Box::new(session))
        }
        None => Link::Here(Box::new(Server::new()), Vec::new()),
    };
    let stopped = |loss| (loss, "the helper process stopped".to_owned());
    let answer = link.ask(OPEN, &[software.into()], &[]).map_err(stopped)?;
    let answer = sound(answer)?;
    let mut r = Reader::new(&answer.body);
    let mut samples = || r.u32().map(|n| n.clamp(1, 8)).unwrap_or(1);
    Ok((link, [samples(), samples(), samples()]))
}

/// A thread's end, however it comes: nobody waits for it any more.
struct Ended<'a>(&'a Shared, &'a dyn Fn());

impl Ended<'_> {
    fn lose(&self, loss: Loss, why: String) {
        lock(&self.0.0).loss.get_or_insert((loss, why));
        self.0.1.notify_all();
        (self.1)();
    }
}

impl Drop for Ended<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.lose(Loss::Guilty, "an error in Lumen".to_owned());
        }
    }
}

fn run(
    software: bool,
    tasks: &Receiver<Task>,
    shared: &Shared,
    ready: &Sender<Option<[u32; 3]>>,
    lost: &dyn Fn(),
) {
    let ended = Ended(shared, lost);
    let mut link = match open(software) {
        Ok((link, samples)) => {
            let _ = ready.send(Some(samples));
            link
        }
        Err(_) => {
            let _ = ready.send(None);
            return;
        }
    };
    // What is spent when the page draws nothing more for a while.
    let mut spent: Option<Spent> = None;
    loop {
        let next = match &spent {
            Some(_) => tasks.recv_timeout(REST_AFTER),
            None => tasks.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let mut picture = false;
        let result = match (next, spent.take()) {
            (Ok(mut task), _) => {
                if let Task::Show(.., known) = &mut task {
                    picture = true;
                    spent = Some(std::mem::replace(known, Box::new(Vec::new)));
                }
                work(&mut link, task)
            }
            (Err(RecvTimeoutError::Timeout), Some(spent)) => rest(&mut link, &spent()),
            _ => return,
        };
        if picture {
            lock(&shared.0).ahead -= 1;
            shared.1.notify_all();
        }
        if let Err((loss, why)) = result {
            if loss == Loss::Guilty && !software {
                RESETS.fetch_add(1, Ordering::Relaxed);
            }
            ended.lose(loss, why);
            return;
        }
    }
}

impl Card {
    /// A context on the card, or `None`. `lost` is called (by another thread)
    /// once it is no more. `software`: on Windows' own rasterizer, in this
    /// process (for tests).
    pub fn open(software: bool, lost: impl Fn() + Send + 'static) -> Option<Card> {
        // (Once refused, the card is not asked for every context again.)
        static REFUSED: AtomicBool = AtomicBool::new(false);
        if REFUSED.load(Ordering::Relaxed) && !software {
            return None;
        }
        let shared = Shared::default();
        let (tasks, queue) = channel();
        let (ready, answer) = channel();
        let to = shared.clone();
        std::thread::Builder::new()
            .name("webgl-card".to_owned())
            .spawn(move || run(software, &queue, &to, &ready, &lost))
            .ok()?;
        let samples = answer.recv().ok().flatten();
        if samples.is_none() && !software {
            REFUSED.store(true, Ordering::Relaxed);
        }
        Some(Card {
            tasks,
            shared,
            samples: samples?,
        })
    }

    pub fn loss(&self) -> Option<(Loss, String)> {
        lock(&self.shared.0).loss.clone()
    }

    /// Commands ([`crate::command::Command::write`]) in order.
    pub fn run(&self, batch: Vec<u8>) {
        let _ = self.tasks.send(Task::Run(batch));
    }

    /// Have the picture of image `id` made; `shown` gets it on another
    /// thread, and is dropped if there is none. `spent` is asked when nothing
    /// follows for a while.
    pub fn show(
        &self,
        id: Id,
        way: u32,
        shown: impl FnOnce((u32, u32), Fill<'_>) + Send + 'static,
        spent: Spent,
    ) {
        let (state, changed) = &*self.shared;
        let mut state = lock(state);
        while state.ahead >= AHEAD && state.loss.is_none() {
            state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.ahead += 1;
        drop(state);
        let _ = self.tasks.send(Task::Show(id, way, Box::new(shown), spent));
    }

    /// Wait until every picture arrived.
    pub fn settle(&self) {
        let (state, changed) = &*self.shared;
        let mut state = lock(state);
        while state.ahead > 0 && state.loss.is_none() {
            state = changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Texels x, y, width, height of a layer, as they are.
    pub fn read(&self, at: Layer, rect: [u32; 4]) -> Option<(Format, Vec<u8>)> {
        let (reply, answer) = channel();
        self.tasks.send(Task::Read(at, rect, reply)).ok()?;
        answer.recv().ok()
    }

    /// Whether the shaders compiled, once they did. (`Ok` also when the
    /// context is lost.)
    pub fn check(&self, ids: Vec<Id>) -> Result<(), String> {
        let (reply, answer) = channel();
        let _ = self.tasks.send(Task::Check(ids, reply));
        answer.recv().unwrap_or(Ok(()))
    }

    /// Samples a query counted; `None`: not known yet.
    pub fn count(&self, id: Id, wait: bool) -> Option<u64> {
        let (reply, answer) = channel();
        let _ = self.tasks.send(Task::Count(id, wait, reply));
        answer.recv().unwrap_or(Some(0))
    }
}
