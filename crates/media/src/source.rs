//! Progressive media loading: a [`Fetcher`]'s responses, read as they arrive.
//!
//! The loader asks for ranges of [`SPAN`] with [`CacheMode::NoStore`] (a
//! cached full `200` response would break the offsets) and hands bytes on as
//! soon as they are there, so that a slow server's film starts before a range
//! is complete. Whoever reads decides the pace: a range nobody reads waits
//! after [`QUEUE`] bytes. At most [`MAX_HELD`] bytes stay in memory; those
//! behind the read position go on request. A server that ignores `Range` and
//! answers `200` is read from the start, however long the file is.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use lumen_common::net::{CacheMode, FetchStream, Fetcher, Request, ResponseHead, Tainting};
use lumen_common::{Error, Result, Url};

use crate::surface::SharedSurface;

/// Requested range size. (HTTP/2 may buffer that much of a range that nobody
/// reads.)
pub const SPAN: u64 = 2 << 20;
/// Bytes that arrived and wait for the reader, per range.
const QUEUE: usize = 256 << 10;
/// Bytes given to the reader at once, at most.
const PIECE: usize = 64 << 10;
/// Reading goes on in a running range instead of asking for another one if
/// the position is at most this far ahead.
const SKIP: u64 = 512 << 10;
/// A range nobody has read for so long gives its connection back.
const REST: Duration = Duration::from_secs(3);
/// How often a reader that waits looks whether it still has to.
const LOOK: Duration = Duration::from_millis(20);
/// How often a broken connection is made again without getting anywhere.
const TRIES: u32 = 4;
/// Bytes held at once.
pub const MAX_HELD: usize = 16 << 20;
/// Of a file whose server ignores `Range`: up to this size it stays whole.
pub const WHOLE_LIMIT: u64 = 32 << 20;

/// Random access to a file's bytes.
pub trait ByteSource {
    /// `len` bytes at `offset`; fewer only at the end of the file.
    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>>;
    /// Like [`Self::read_at`] for a look somewhere else in the file (finding
    /// its end, a seek position) that sequential reading does not continue.
    fn probe(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.read_at(offset, len)
    }
    /// The file's size, when known.
    fn size(&mut self) -> Result<Option<u64>>;
}

impl ByteSource for &[u8] {
    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let start = (offset as usize).min(self.len());
        let end = start.saturating_add(len).min(self.len());
        Ok(self[start..end].to_vec())
    }

    fn size(&mut self) -> Result<Option<u64>> {
        Ok(Some(self.len() as u64))
    }
}

/// A response on its way: a helper thread fills it, the loader reads.
#[derive(Default)]
struct Flow {
    state: Mutex<FlowState>,
    changed: Condvar,
}

#[derive(Default)]
struct FlowState {
    head: Option<ResponseHead>,
    parts: VecDeque<Vec<u8>>,
    queued: usize,
    /// No more follows.
    end: Option<Result<()>>,
    /// The loader has gone.
    closed: bool,
}

impl Flow {
    fn lock(&self) -> MutexGuard<'_, FlowState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The helper thread's side.
struct Filler<'a>(&'a Flow);

impl FetchStream for Filler<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        let mut state = self.0.lock();
        state.head = Some(head);
        self.0.changed.notify_all();
        !state.closed
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        let state = self.0.lock();
        let full = |s: &mut FlowState| !s.closed && s.queued >= QUEUE;
        let waited = self.0.changed.wait_while(state, full);
        let mut state = waited.unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return false;
        }
        state.queued += chunk.len();
        match state.parts.back_mut() {
            Some(last) if last.len() + chunk.len() <= PIECE => last.extend_from_slice(chunk),
            _ => state.parts.push_back(chunk.to_vec()),
        }
        self.0.changed.notify_all();
        true
    }
}

/// A short answer as a whole: the first `most` bytes of it.
struct Look<'a> {
    stopped: &'a dyn Fn() -> bool,
    most: usize,
    head: Option<ResponseHead>,
    body: Vec<u8>,
}

impl FetchStream for Look<'_> {
    fn head(&mut self, head: ResponseHead) -> bool {
        // (Only a part of the file is what was asked for.)
        let part = head.status == 206;
        self.head = Some(head);
        part && !(self.stopped)()
    }

    fn chunk(&mut self, chunk: &[u8]) -> bool {
        let left = self.most - self.body.len();
        self.body.extend_from_slice(&chunk[..chunk.len().min(left)]);
        self.body.len() < self.most && !(self.stopped)()
    }
}

/// A running request, read from the front.
struct Stream {
    flow: Arc<Flow>,
    /// Where in the file its next byte belongs.
    at: u64,
    /// Where the range it asked for ends.
    end: u64,
    /// When something was last read from it.
    used: Instant,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut state = self.flow.lock();
        state.closed = true;
        state.parts.clear();
        self.flow.changed.notify_all();
    }
}

/// Bounded reader over one media URL.
pub struct RangeLoader {
    request: Request,
    /// Where redirects led: later ranges are asked for there.
    found: Option<Url>,
    fetcher: Arc<dyn Fetcher>,
    /// Marked before unreadable (opaque) bytes are handed out.
    surface: Arc<SharedSurface>,
    /// Whether nobody wants the bytes any more: for good, or those that are
    /// being waited for.
    stopped: Box<dyn Fn() -> bool + Send>,
    /// Two of them: badly interleaved files are read in two places in turn.
    streams: Vec<Stream>,
    /// What is held, by its start; without overlaps.
    pieces: BTreeMap<u64, Vec<u8>>,
    /// The server knows ranges, once it has answered.
    ranges: Option<bool>,
    total: Option<u64>,
    held: usize,
    /// Up to where bytes were dropped, and whether some of them were wanted
    /// again: a film that loops.
    dropped: u64,
    again: bool,
    fetched: u64,
    /// The last [`ByteSource::probe`]: offset and bytes.
    probed: (u64, Vec<u8>),
}

impl RangeLoader {
    /// `request`'s cache mode is forced to [`CacheMode::NoStore`]; any
    /// caller-supplied `Range` header is replaced per request.
    pub fn new(
        mut request: Request,
        fetcher: Arc<dyn Fetcher>,
        surface: Arc<SharedSurface>,
        stopped: impl Fn() -> bool + Send + 'static,
    ) -> RangeLoader {
        request.cache = CacheMode::NoStore;
        request.unbounded = true;
        request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("range"));
        RangeLoader {
            request,
            found: None,
            fetcher,
            surface,
            stopped: Box::new(stopped),
            streams: Vec::new(),
            pieces: BTreeMap::new(),
            ranges: None,
            total: None,
            held: 0,
            dropped: 0,
            again: false,
            fetched: 0,
            probed: (0, Vec::new()),
        }
    }

    /// Total resource size in bytes, once a response revealed it.
    pub fn total(&mut self) -> Result<Option<u64>> {
        if self.ranges.is_none() {
            let _ = self.read(0, 1)?;
        }
        Ok(self.total)
    }

    /// Whether reading further on does not fetch what is in between.
    pub fn jumps(&self) -> bool {
        self.ranges == Some(true)
    }

    /// Bytes actually transferred so far.
    pub fn fetched_bytes(&self) -> u64 {
        self.fetched
    }

    /// Read `len` bytes at `offset`. Short only at end of resource.
    pub fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len as u64);
        self.again |= offset < self.dropped;
        // Lengths stated in a file may be anything; what is there is not.
        let present = self
            .total
            .map_or(PIECE as u64, |total| total.saturating_sub(offset));
        let mut out = Vec::with_capacity(len.min(present as usize));
        let mut pos = offset;
        while pos < end && self.total.is_none_or(|total| pos < total) {
            let piece = self.pieces.range(..=pos).next_back();
            let rest = piece.and_then(|(at, bytes)| bytes.get((pos - at) as usize..));
            match rest.filter(|rest| !rest.is_empty()) {
                Some(rest) => {
                    let n = rest.len().min((end - pos) as usize);
                    out.extend_from_slice(&rest[..n]);
                    pos += n as u64;
                }
                None => {
                    if !self.pull(pos)? {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Wait for the bytes at `pos`; `false`: the file ends before them.
    fn pull(&mut self, pos: u64) -> Result<bool> {
        let mut failures = 0;
        loop {
            // (Without ranges everything in front has to go by.)
            let reach = |s: &Stream| match self.ranges {
                Some(false) => s.at <= pos,
                _ => s.at <= pos && pos - s.at <= SKIP && pos < s.end,
            };
            let near = (0..self.streams.len()).filter(|&i| reach(&self.streams[i]));
            let near = near.max_by_key(|&i| self.streams[i].at);
            let result = match near {
                Some(index) => self.next(index),
                None => self.open(pos).map(|()| Next::Bytes(0)),
            };
            match result {
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Ok(Next::Bytes(n)) => {
                    if n > 0 {
                        failures = 0;
                    }
                    if self
                        .pieces
                        .range(..=pos)
                        .next_back()
                        .is_some_and(|(at, piece)| pos - at < piece.len() as u64)
                    {
                        return Ok(true);
                    }
                }
                Ok(Next::End) => {
                    if self.total.is_some_and(|total| pos >= total) {
                        return Ok(false);
                    }
                }
                // A connection that broke, not one that never was.
                Err(error) => {
                    let broken = matches!(
                        error,
                        Error::Network(_) | Error::Connection(_) | Error::Timeout | Error::Io(_)
                    );
                    failures += 1;
                    if self.found.take().is_some() && failures == 1 {
                        continue;
                    }
                    if self.fetched == 0 || !broken || failures >= TRIES {
                        return Err(error);
                    }
                    let until = Instant::now() + Duration::from_millis(250 << failures);
                    while Instant::now() < until && !(self.stopped)() {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            if (self.stopped)() {
                return Err(Error::Cancelled);
            }
        }
    }

    /// Ask for the bytes from `pos` on.
    fn open(&mut self, pos: u64) -> Result<()> {
        while self.streams.len() >= 2 {
            let oldest = (0..self.streams.len()).min_by_key(|&i| self.streams[i].used);
            self.streams.swap_remove(oldest.unwrap_or(0));
        }
        let end = pos.saturating_add(SPAN);
        let request = self.ranged(pos, end);
        let (fetcher, flow) = (self.fetcher.clone(), Arc::new(Flow::default()));
        let filled = flow.clone();
        std::thread::Builder::new()
            .name("lumen-media-net".to_owned())
            .stack_size(1 << 20)
            .spawn(move || {
                // (Whatever happens, the reader hears that it is over.)
                let work = std::panic::AssertUnwindSafe(|| {
                    fetcher.fetch_stream(&request, &mut Filler(&filled))
                });
                let result = std::panic::catch_unwind(work)
                    .unwrap_or_else(|_| Err(Error::Other("network thread panicked".to_owned())));
                filled.lock().end = Some(result);
                filled.changed.notify_all();
            })
            .map_err(|e| Error::Io(e.to_string()))?;
        let mut stream = Stream {
            flow,
            at: pos,
            end,
            used: Instant::now(),
        };
        let head = {
            let state = self.wait(&stream, |s| s.head.is_some() || s.end.is_some())?;
            match (&state.head, &state.end) {
                (Some(head), _) => head.clone(),
                (None, Some(Err(error))) => return Err(error.clone()),
                _ => return Err(Error::Network("no response".to_owned())),
            }
        };
        if self.accept(&head, pos)? {
            match head.status {
                200 => (stream.at, stream.end) = (0, u64::MAX),
                _ => {
                    stream.at = range_start(head.header("content-range")).unwrap_or(pos);
                    // (Asking again would bring the same.)
                    if stream.at > pos || pos - stream.at > SKIP {
                        let what = "another part of the file than asked for";
                        return Err(Error::Decode(what.to_owned()));
                    }
                }
            }
            self.streams.push(stream);
        }
        Ok(())
    }

    fn ranged(&self, start: u64, end: u64) -> Request {
        let mut request = self.request.clone();
        if let Some(found) = &self.found {
            request.url = found.clone();
        }
        let last = end - 1;
        request
            .headers
            .push(("Range".to_owned(), format!("bytes={start}-{last}")));
        request
    }

    /// Learn from the response to a request for the bytes from `start` on.
    /// `false`: there are none.
    fn accept(&mut self, head: &ResponseHead, start: u64) -> Result<bool> {
        if head.tainting == Tainting::Opaque {
            self.surface.set_opaque();
        }
        let stated = head.header("content-range").and_then(total_of);
        match head.status {
            200 => {
                self.total = head.length().or(self.total);
                self.ranges = Some(false);
            }
            206 => {
                self.total = stated.or(self.total);
                self.ranges = Some(true);
            }
            416 => {
                self.total = stated.or(self.total).or(Some(start));
                self.ranges = Some(true);
                return Ok(false);
            }
            status => {
                let what = format!("media request failed: HTTP {status}");
                return Err(Error::Network(what));
            }
        }
        if head.url != self.request.url {
            self.found = Some(head.url.clone());
        }
        Ok(true)
    }

    /// Wait until the helper of `stream` has got somewhere.
    fn wait<'a>(
        &self,
        stream: &'a Stream,
        done: impl Fn(&FlowState) -> bool,
    ) -> Result<MutexGuard<'a, FlowState>> {
        let mut state = stream.flow.lock();
        while !done(&state) {
            if (self.stopped)() {
                return Err(Error::Cancelled);
            }
            let waited = stream.flow.changed.wait_timeout(state, LOOK);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        Ok(state)
    }

    /// The next bytes of a running request, into [`Self::pieces`].
    fn next(&mut self, index: usize) -> Result<Next> {
        let stream = &self.streams[index];
        let mut state = self.wait(stream, |s| !s.parts.is_empty() || s.end.is_some())?;
        let part = state.parts.pop_front();
        let end = if part.is_none() {
            state.end.take()
        } else {
            None
        };
        state.queued -= part.as_ref().map_or(0, Vec::len);
        drop(state);
        stream.flow.changed.notify_all();
        let Some(part) = part else {
            let stream = self.streams.swap_remove(index);
            end.unwrap_or(Ok(()))?;
            if stream.at < stream.end.min(self.total.unwrap_or(u64::MAX)) {
                if self.total.is_some() {
                    return Err(Error::Network("the connection ended early".to_owned()));
                }
                // The size nobody told.
                self.total = Some(stream.at);
            }
            return Ok(Next::End);
        };
        let stream = &mut self.streams[index];
        stream.used = Instant::now();
        let (at, len) = (stream.at, part.len());
        stream.at = at
            .checked_add(len as u64)
            .ok_or_else(|| Error::Decode("a file without an end".to_owned()))?;
        self.fetched += len as u64;
        self.keep(at, part);
        Ok(Next::Bytes(len))
    }

    /// Hold `part`, which belongs at `at`.
    fn keep(&mut self, at: u64, part: Vec<u8>) {
        let end = at + part.len() as u64;
        // What was there already gives way.
        if let Some((&before, piece)) = self.pieces.range_mut(..at).next_back() {
            let left = (at - before) as usize;
            if piece.len() > left {
                let over = piece.split_off(left);
                self.held -= over.len();
                let beyond = before + (left + over.len()) as u64;
                if beyond > end {
                    let tail = over[(end - at) as usize..].to_vec();
                    self.held += tail.len();
                    self.pieces.insert(end, tail);
                }
            }
        }
        while let Some((&next, _)) = self.pieces.range(at..end).next() {
            let mut piece = self.pieces.remove(&next).unwrap_or_default();
            self.held -= piece.len();
            if next + piece.len() as u64 > end {
                let tail = piece.split_off((end - next) as usize);
                self.held += tail.len();
                self.pieces.insert(end, tail);
            }
        }
        self.held += part.len();
        self.pieces.insert(at, part);
        // Seeking around leaves pieces on both sides of the position: the
        // farthest ones go.
        let limit = match self.whole() {
            true => WHOLE_LIMIT as usize,
            false => MAX_HELD,
        };
        while self.held > limit {
            let first = self.pieces.first_key_value().map_or(at, |(&k, _)| k);
            let last = self.pieces.last_key_value().map_or(at, |(&k, _)| k);
            let farthest = if at - first.min(at) >= last.max(at) - at {
                first
            } else {
                last
            };
            match self.pieces.remove(&farthest) {
                Some(piece) => self.held -= piece.len(),
                None => break,
            }
        }
    }

    /// A file that stays, because its server cannot give parts of it again,
    /// or because it is short and played again and again.
    fn whole(&self) -> bool {
        match self.ranges {
            Some(false) => self.total.is_none_or(|total| total <= WHOLE_LIMIT),
            _ => self.again && self.total.is_some_and(|total| total <= MAX_HELD as u64),
        }
    }

    /// Nothing is read for now: requests that have waited for long give
    /// their connections back.
    pub fn rest(&mut self) {
        if self.ranges == Some(true) {
            self.streams.retain(|s| s.used.elapsed() < REST);
        }
    }

    /// Drop pieces that end at or before `offset` (behind playback).
    pub fn drop_before(&mut self, offset: u64) {
        if self.whole() {
            return;
        }
        while let Some(piece) = self.pieces.first_entry() {
            if piece.key() + piece.get().len() as u64 > offset {
                break;
            }
            self.dropped = piece.key() + piece.get().len() as u64;
            self.held -= piece.remove().len();
        }
    }
}

enum Next {
    /// So many more bytes are held.
    Bytes(usize),
    /// The request is done.
    End,
}

impl ByteSource for RangeLoader {
    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.read(offset, len)
    }

    fn probe(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len as u64);
        let end = self.total()?.map_or(end, |total| end.min(total));
        if offset >= end {
            return Ok(Vec::new());
        }
        let mut have = offset;
        while let Some((at, piece)) = self.pieces.range(..=have).next_back()
            && at + (piece.len() as u64) > have
            && have < end
        {
            have = at + piece.len() as u64;
        }
        if have >= end || self.ranges != Some(true) {
            return self.read(offset, len);
        }
        let (at, bytes) = &self.probed;
        if *at > offset || at + (bytes.len() as u64) < end {
            let mut look = Look {
                stopped: &*self.stopped,
                most: (end - offset) as usize,
                head: None,
                body: Vec::new(),
            };
            self.fetcher
                .fetch_stream(&self.ranged(offset, end), &mut look)?;
            let Look { head, body, .. } = look;
            if (self.stopped)() {
                return Err(Error::Cancelled);
            }
            let head = head.ok_or_else(|| Error::Network("no response".to_owned()))?;
            self.fetched += body.len() as u64;
            if !self.accept(&head, offset)? {
                return Ok(Vec::new());
            }
            let start = range_start(head.header("content-range")).unwrap_or(offset);
            if head.status != 206 || start != offset {
                return self.read(offset, len);
            }
            self.probed = (offset, body);
        }
        let (at, bytes) = &self.probed;
        let start = ((offset - at) as usize).min(bytes.len());
        let stop = ((end - at) as usize).min(bytes.len());
        Ok(bytes[start..stop].to_vec())
    }

    fn size(&mut self) -> Result<Option<u64>> {
        self.total()
    }
}

/// `bytes 0-1023/4096` → `4096`.
fn total_of(range: &str) -> Option<u64> {
    range.rsplit('/').next()?.trim().parse().ok()
}

/// `bytes 5-1023/4096` → `5`.
fn range_start(range: Option<&str>) -> Option<u64> {
    let (start, _) = range?.trim().strip_prefix("bytes")?.split_once('-')?;
    start.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use lumen_common::net::{Destination, Response};

    use super::*;

    #[derive(Default)]
    struct Log {
        calls: Vec<(Option<String>, CacheMode)>,
    }

    struct FakeFetcher {
        data: Vec<u8>,
        honor_range: bool,
        log: Mutex<Log>,
    }

    impl FakeFetcher {
        fn new(data: Vec<u8>, honor_range: bool) -> FakeFetcher {
            FakeFetcher {
                data,
                honor_range,
                log: Mutex::new(Log::default()),
            }
        }
    }

    impl Fetcher for FakeFetcher {
        fn fetch(&self, request: &Request) -> Result<Response> {
            let range = request
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.clone());
            self.log
                .lock()
                .unwrap()
                .calls
                .push((range.clone(), request.cache));
            let total = self.data.len();
            if self.honor_range
                && let Some(range) = range
                && let Some(rest) = range.strip_prefix("bytes=")
                && let Some((a, b)) = rest.split_once('-')
            {
                let start: usize = a.parse().unwrap_or(0);
                let end: usize = b.parse().unwrap_or(total.saturating_sub(1));
                let end = end.min(total.saturating_sub(1));
                if start >= total {
                    return Ok(Response {
                        url: request.url.clone(),
                        status: 416,
                        headers: vec![("content-range".to_owned(), format!("bytes */{total}"))],
                        body: Vec::new(),
                        tainting: lumen_common::net::Tainting::Basic,
                    });
                }
                return Ok(Response {
                    url: request.url.clone(),
                    status: 206,
                    headers: vec![(
                        "content-range".to_owned(),
                        format!("bytes {start}-{end}/{total}"),
                    )],
                    body: self.data[start..=end].to_vec(),
                    tainting: lumen_common::net::Tainting::Basic,
                });
            }
            Ok(Response {
                url: request.url.clone(),
                status: 200,
                headers: vec![("content-length".to_owned(), total.to_string())],
                body: self.data.clone(),
                tainting: lumen_common::net::Tainting::Basic,
            })
        }
    }

    fn request() -> Request {
        let mut url =
            lumen_common::Url::parse("http://127.0.0.1:8137/out/progressive.mp4").unwrap();
        url.set_port(None).ok();
        Request::from_browser(url, Destination::Other)
    }

    fn loader(data: Vec<u8>, honor: bool) -> (RangeLoader, Arc<FakeFetcher>) {
        let fetcher = Arc::new(FakeFetcher::new(data, honor));
        let loader = RangeLoader::new(request(), fetcher.clone(), Arc::default(), || false);
        (loader, fetcher)
    }

    fn bytes(len: u64) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    /// Answers every request with this `Content-Range` and a body without an
    /// end (well, one of 64 MB).
    struct Strange {
        range: fn(u64) -> String,
        calls: Mutex<u32>,
        sent: Mutex<u64>,
    }

    impl Strange {
        fn head(&self, request: &Request) -> ResponseHead {
            *self.calls.lock().unwrap() += 1;
            let range = request.headers.iter().find(|(name, _)| name == "Range");
            let start = range
                .and_then(|(_, value)| value.strip_prefix("bytes=")?.split_once('-'))
                .and_then(|(start, _)| start.parse().ok());
            ResponseHead {
                url: request.url.clone(),
                status: 206,
                headers: vec![(
                    "content-range".to_owned(),
                    (self.range)(start.expect("a range")),
                )],
                tainting: Tainting::Basic,
            }
        }
    }

    impl Fetcher for Strange {
        fn fetch(&self, request: &Request) -> Result<Response> {
            let head = self.head(request);
            *self.sent.lock().unwrap() += 64 << 20;
            Ok(Response {
                url: head.url,
                status: head.status,
                headers: head.headers,
                body: vec![7; 64 << 20],
                tainting: head.tainting,
            })
        }

        fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
            if !out.head(self.head(request)) {
                return Ok(());
            }
            for _ in 0..1024 {
                *self.sent.lock().unwrap() += 64 << 10;
                if !out.chunk(&[7; 64 << 10]) {
                    break;
                }
            }
            Ok(())
        }
    }

    fn strange(range: fn(u64) -> String) -> (RangeLoader, Arc<Strange>) {
        let server = Arc::new(Strange {
            range,
            calls: Mutex::new(0),
            sent: Mutex::new(0),
        });
        let asked = server.clone();
        let stopped = move || *asked.calls.lock().unwrap() > 50;
        let loader = RangeLoader::new(request(), server.clone(), Arc::default(), stopped);
        (loader, server)
    }

    /// Nobody asks for the same bytes again and again when others come.
    #[test]
    fn another_part_of_the_file_than_asked_for_is_an_error() {
        for range in [
            |start| {
                format!(
                    "bytes {}-{}/99999999999",
                    start + 9_000_000,
                    start + 9_000_099
                )
            },
            |_| format!("bytes {}-{}/*", u64::MAX - 1, u64::MAX),
        ] {
            let (mut loader, server) = strange(range);
            let result = loader.read(0, 4);
            assert!(matches!(result, Err(Error::Decode(_))), "{result:?}");
            assert!(*server.calls.lock().unwrap() < 10);
        }
    }

    /// A look at the end of a file takes what it asked for.
    #[test]
    fn a_look_elsewhere_has_an_end() {
        let (mut loader, server) =
            strange(|start| format!("bytes {start}-{}/900000000", start + 99));
        assert_eq!(loader.read(0, 4).unwrap(), [7; 4]);
        loader.streams.clear();
        let before = *server.sent.lock().unwrap();
        assert_eq!(loader.probe(800_000_000, 100).unwrap(), [7; 100]);
        let sent = *server.sent.lock().unwrap() - before;
        assert!(loader.probed.1.len() == 100 && sent <= 1 << 20, "{sent}");
    }

    #[test]
    fn reads_ranges_with_no_store() {
        let data = bytes(3 * SPAN + 100);
        let (mut loader, fetcher) = loader(data.clone(), true);
        assert_eq!(loader.read(0, 4).unwrap(), data[..4]);
        assert_eq!(loader.total().unwrap(), Some(data.len() as u64));
        let calls = || fetcher.log.lock().unwrap().calls.clone();
        let first = format!("bytes=0-{}", SPAN - 1);
        assert_eq!(calls(), [(Some(first), CacheMode::NoStore)]);
        // Reading on asks for the next range only.
        let at = SPAN as usize - 2;
        assert_eq!(loader.read(at as u64, 4).unwrap(), data[at..at + 4]);
        assert_eq!(calls().len(), 2);
        loader.drop_before(SPAN);
        // Two places in turn, as badly interleaved files need it.
        let far = 2 * SPAN;
        for i in 0..50 {
            for start in [SPAN + i * 9000, far + i * 9000] {
                let start = start as usize;
                let read = loader.read(start as u64, 9000).unwrap();
                assert_eq!(read, data[start..start + 9000]);
            }
        }
        assert_eq!(calls().len(), 3);
        assert!(loader.held < MAX_HELD);
    }

    #[test]
    fn any_order_of_reads_gives_the_files_bytes() {
        for (honor, len) in [(true, 30 << 20), (false, 5 << 20)] {
            let data = bytes(len);
            let (mut loader, _) = loader(data.clone(), honor);
            let mut at = 1u64;
            for i in 0..300u64 {
                // (Any numbers will do.)
                at = (at * 6_364_136 + i * 7_919) % len;
                let start = if i % 3 == 0 { at } else { at / 64 };
                let size = 1 + (at as usize * 31) % 200_000;
                let end = (start as usize + size).min(data.len());
                let read = loader.read(start, size).unwrap();
                assert!(read == data[start as usize..end], "{start} {size}");
                let held: usize = loader.pieces.values().map(Vec::len).sum();
                assert_eq!(loader.held, held);
                assert!(held <= WHOLE_LIMIT as usize);
            }
        }
    }

    #[test]
    fn a_server_without_ranges_is_read_from_the_start() {
        let data = bytes(5000);
        let (mut loader, fetcher) = loader(data.clone(), false);
        assert_eq!(loader.read(1000, 10).unwrap(), data[1000..1010]);
        loader.drop_before(2000);
        assert_eq!(loader.read(1000, 10).unwrap(), data[1000..1010]);
        assert_eq!(loader.probe(4995, 100).unwrap(), data[4995..5000]);
        assert_eq!(fetcher.log.lock().unwrap().calls.len(), 1);
        assert_eq!(loader.total().unwrap(), Some(5000));
        // However long it is: 40 MB are not kept, but read again.
        let data = bytes(40 << 20);
        let (mut loader, _) = super::tests::loader(data.clone(), false);
        for at in [0, 39 << 20, 1 << 20] {
            assert_eq!(loader.read(at, 9).unwrap(), data[at as usize..][..9]);
            loader.drop_before(at);
            assert!(loader.held <= MAX_HELD);
        }
    }

    /// Playing through it once keeps nothing, looping keeps a short one; a
    /// long one is fetched each time.
    #[test]
    fn a_short_file_that_loops_is_fetched_no_third_time() {
        for (len, kept) in [(5u64 << 20, true), (20 << 20, false)] {
            let (mut loader, _) = loader(bytes(len), true);
            let mut fetched = Vec::new();
            for _ in 0..4 {
                for at in (0..len).step_by(1 << 20) {
                    loader.read(at, 1 << 20).unwrap();
                    loader.drop_before(at + (1 << 20));
                }
                fetched.push(loader.fetched_bytes());
            }
            assert_eq!(fetched[0], len);
            assert_eq!(fetched[1], 2 * len);
            assert_eq!(fetched[3] == fetched[1], kept, "{fetched:?}");
        }
    }

    #[test]
    fn missing_bytes_at_end_return_short_read() {
        let data = vec![1u8; 10];
        let (mut loader, _) = loader(data.clone(), true);
        assert_eq!(loader.read(0, 100).unwrap(), data);
        assert!(loader.read(100, 10).unwrap().is_empty());
    }

    /// Sends its file piece by piece from behind a redirect, and breaks off.
    #[derive(Default)]
    struct Shaky {
        asked: Mutex<Vec<String>>,
        gate: (Mutex<bool>, Condvar),
    }

    impl Fetcher for Shaky {
        fn fetch(&self, _: &Request) -> Result<lumen_common::net::Response> {
            Err(Error::Other("only streams".to_owned()))
        }

        fn fetch_stream(&self, request: &Request, out: &mut dyn FetchStream) -> Result<()> {
            let range = request.headers.iter().find(|h| h.0 == "Range").unwrap();
            let start = range_start(Some(&range.1.replace('=', " "))).unwrap();
            let mut asked = self.asked.lock().unwrap();
            asked.push(format!("{} {start}", request.url.path()));
            let round = asked.len();
            drop(asked);
            let head = ResponseHead {
                url: request.url.join("/there").unwrap(),
                status: 206,
                headers: vec![(
                    "Content-Range".to_owned(),
                    format!("bytes {start}-99999/100000"),
                )],
                tainting: Tainting::Basic,
            };
            out.head(head);
            let data = bytes(100_000);
            out.chunk(&data[start as usize..start as usize + 1000]);
            if round > 1 {
                out.chunk(&data[start as usize + 1000..]);
                return Ok(());
            }
            let open = self.gate.0.lock().unwrap();
            drop(self.gate.1.wait_while(open, |open| !*open).unwrap());
            Err(Error::Timeout)
        }
    }

    /// What has arrived is there before the rest is; a broken connection goes
    /// on where it stopped, by the address the page gave.
    #[test]
    fn slow_and_broken_connections_go_on() {
        let server = Arc::new(Shaky::default());
        let mut loader = RangeLoader::new(request(), server.clone(), Arc::default(), || false);
        let data = bytes(100_000);
        assert_eq!(loader.read(0, 1000).unwrap(), data[..1000]);
        *server.gate.0.lock().unwrap() = true;
        server.gate.1.notify_all();
        assert_eq!(loader.read(500, 99_500).unwrap(), data[500..]);
        let asked = server.asked.lock().unwrap().clone();
        assert_eq!(
            asked,
            ["/out/progressive.mp4 0", "/out/progressive.mp4 1000"]
        );
    }
}
