//! Progressive media loading: bounded `Range` requests through a shared
//! [`Fetcher`].
//!
//! The loader asks for 1 MiB byte ranges with [`CacheMode::NoStore`] (a
//! cached full `200` response would break the offsets), keeps at most
//! [`MAX_HELD`] bytes in memory, and drops chunks behind the read position on
//! request. A server that ignores `Range` and answers `200` hands over the
//! whole body instead (up to [`BODY_LIMIT`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use lumen_common::Error;
use lumen_common::Result;
use lumen_common::net::{CacheMode, Fetcher, Request, Tainting};

use crate::surface::SharedSurface;

/// Requested range size.
pub const CHUNK: u64 = 1 << 20;
/// A read-ahead request never goes further than this past the read offset.
pub const READ_AHEAD: u64 = 8 << 20;
/// Cached range bytes held at once.
pub const MAX_HELD: usize = 16 << 20;
/// Largest body accepted from a server that ignores `Range`.
pub const BODY_LIMIT: u64 = 32 << 20;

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

/// Bounded ranged reader over one media URL.
pub struct RangeLoader {
    request: Request,
    fetcher: Arc<dyn Fetcher>,
    /// Marked before unreadable (opaque) bytes are handed out.
    surface: Arc<SharedSurface>,
    /// Cached chunks keyed by their start offset.
    chunks: BTreeMap<u64, Arc<Vec<u8>>>,
    /// Set when the server answered `200` to a ranged request.
    whole: Option<Arc<Vec<u8>>>,
    total: Option<u64>,
    held: usize,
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
    ) -> RangeLoader {
        request.cache = CacheMode::NoStore;
        request
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case("range"));
        RangeLoader {
            request,
            fetcher,
            surface,
            chunks: BTreeMap::new(),
            whole: None,
            total: None,
            held: 0,
            fetched: 0,
            probed: (0, Vec::new()),
        }
    }

    /// Total resource size in bytes, once a response revealed it.
    pub fn total(&mut self) -> Result<Option<u64>> {
        if self.total.is_none() {
            // A one-byte probe is enough to learn the size from Content-Range.
            let _ = self.read(0, 1)?;
        }
        Ok(self.total)
    }

    /// Bytes actually transferred so far (tests/diagnostics).
    pub fn fetched_bytes(&self) -> u64 {
        self.fetched
    }

    /// Chunks currently held.
    pub fn held_bytes(&self) -> usize {
        self.held
    }

    /// Read `len` bytes at `offset`. Short only at end of resource.
    pub fn read(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(Vec::new());
        }
        if let Some(whole) = &self.whole {
            let start = offset as usize;
            let end = start.saturating_add(len).min(whole.len());
            if start >= whole.len() {
                return Ok(Vec::new());
            }
            return Ok(whole[start..end].to_vec());
        }
        let end = offset.saturating_add(len as u64);
        // Lengths stated in a file may be anything; what is there is not.
        let present = self
            .total
            .map_or(CHUNK, |total| total.saturating_sub(offset));
        let mut out = Vec::with_capacity(len.min(present as usize));
        let mut pos = offset;
        while pos < end {
            let chunk_start = pos / CHUNK * CHUNK;
            self.ensure_chunk(chunk_start)?;
            if let Some(whole) = &self.whole {
                let start = offset as usize;
                let end = start.saturating_add(len).min(whole.len());
                return Ok(if start < whole.len() {
                    whole[start..end].to_vec()
                } else {
                    Vec::new()
                });
            }
            let Some(chunk) = self.chunks.get(&chunk_start) else {
                break;
            };
            let off = (pos - chunk_start) as usize;
            if off >= chunk.len() {
                // A short chunk means end of resource.
                break;
            }
            let n = ((end - pos) as usize).min(chunk.len() - off);
            out.extend_from_slice(&chunk[off..off + n]);
            pos += n as u64;
            if self.total.is_some_and(|total| pos >= total) {
                break;
            }
        }
        Ok(out)
    }

    /// Fetch the chunk starting at `start` unless it is already cached.
    fn ensure_chunk(&mut self, start: u64) -> Result<()> {
        if self.chunks.contains_key(&start) {
            return Ok(());
        }
        if let Some(whole) = &self.whole {
            let _ = whole;
            return Ok(());
        }
        self.fetch_chunk(start)
    }

    fn fetch_chunk(&mut self, start: u64) -> Result<()> {
        let body = self.fetch_range(start, CHUNK)?;
        if !body.is_empty() {
            self.held += body.len();
            self.chunks.insert(start, Arc::new(body));
            // Seeking around leaves chunks on both sides of the position:
            // drop the farthest ones.
            while self.held > MAX_HELD {
                let first = self.chunks.first_key_value().map_or(start, |(&at, _)| at);
                let last = self.chunks.last_key_value().map_or(start, |(&at, _)| at);
                let farthest = if start - first >= last - start {
                    first
                } else {
                    last
                };
                match self.chunks.remove(&farthest) {
                    Some(chunk) => self.held = self.held.saturating_sub(chunk.len()),
                    None => break,
                }
            }
        }
        Ok(())
    }

    /// Request `len` bytes at `start`. Empty past the end of the resource
    /// and when the server sent the whole file instead (`self.whole`).
    fn fetch_range(&mut self, start: u64, len: u64) -> Result<Vec<u8>> {
        let mut request = self.request.clone();
        let end = start.saturating_add(len - 1);
        request
            .headers
            .push(("Range".to_owned(), format!("bytes={start}-{end}")));
        let response = self.fetcher.fetch(&request)?;
        if response.tainting == Tainting::Opaque {
            self.surface.set_opaque();
        }
        self.fetched += response.body.len() as u64;
        if response.status == 200 {
            if response.body.len() as u64 > BODY_LIMIT {
                return Err(Error::TooLarge);
            }
            self.total = Some(response.body.len() as u64);
            self.held = self
                .held
                .saturating_sub(self.chunks.values().map(|c| c.len()).sum::<usize>());
            self.chunks.clear();
            self.whole = Some(Arc::new(response.body));
            return Ok(Vec::new());
        }
        if response.status == 206 {
            if let Some(total) = parse_content_range(response.header("content-range")) {
                self.total = Some(total);
            }
            return Ok(response.body);
        }
        if response.status == 416 {
            if let Some(header) = response.header("content-range")
                && let Some(total) = header.rsplit('/').next().and_then(|t| t.parse().ok())
            {
                self.total = Some(total);
            }
            return Ok(Vec::new());
        }
        Err(Error::Network(format!(
            "media range request failed: HTTP {}",
            response.status
        )))
    }

    /// Fetch up to `ahead` bytes ahead of `offset` (clamped to
    /// [`READ_AHEAD`] and the held-byte budget).
    pub fn prefetch(&mut self, offset: u64, ahead: u64) -> Result<()> {
        if self.whole.is_some() {
            return Ok(());
        }
        let ahead = ahead.min(READ_AHEAD);
        let first = offset / CHUNK * CHUNK;
        let last = (offset.saturating_add(ahead)).div_ceil(CHUNK);
        for chunk in first / CHUNK..last {
            let start = chunk * CHUNK;
            if self.chunks.contains_key(&start) {
                continue;
            }
            if self.held + CHUNK as usize > MAX_HELD {
                break;
            }
            self.fetch_chunk(start)?;
            if self.whole.is_some() {
                break;
            }
        }
        Ok(())
    }

    /// Drop cached chunks that end at or before `offset` (behind playback).
    pub fn drop_before(&mut self, offset: u64) -> usize {
        let mut dropped = 0;
        while let Some((&start, chunk)) = self.chunks.iter().next() {
            if start + chunk.len() as u64 > offset {
                break;
            }
            let chunk = self.chunks.remove(&start).expect("present");
            self.held = self.held.saturating_sub(chunk.len());
            dropped += 1;
        }
        dropped
    }
}

impl ByteSource for RangeLoader {
    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.read(offset, len)
    }

    fn probe(&mut self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let end = offset.saturating_add(len as u64);
        let end = self.total.map_or(end, |total| end.min(total));
        if offset >= end {
            return Ok(Vec::new());
        }
        let cached = (offset / CHUNK..=(end - 1) / CHUNK)
            .all(|chunk| self.chunks.contains_key(&(chunk * CHUNK)));
        if self.whole.is_some() || cached {
            return self.read(offset, len);
        }
        let (at, bytes) = &self.probed;
        if *at > offset || at + (bytes.len() as u64) < end {
            let bytes = self.fetch_range(offset, end - offset)?;
            if self.whole.is_some() {
                return self.read(offset, len);
            }
            self.probed = (offset, bytes);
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
fn parse_content_range(value: Option<&str>) -> Option<u64> {
    let value = value?;
    value.rsplit('/').next()?.trim().parse().ok()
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
        let loader = RangeLoader::new(request(), fetcher.clone(), Arc::default());
        (loader, fetcher)
    }

    #[test]
    fn reads_one_mib_chunks_with_no_store() {
        let data: Vec<u8> = (0..(3 * CHUNK as usize + 100)).map(|i| i as u8).collect();
        let (mut loader, fetcher) = loader(data.clone(), true);
        let head = loader.read(0, 4).unwrap();
        assert_eq!(head, data[..4]);
        let calls = fetcher.log.lock().unwrap().calls.clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.as_deref(), Some("bytes=0-1048575"));
        assert_eq!(calls[0].1, CacheMode::NoStore);
        assert_eq!(loader.fetched_bytes(), CHUNK);

        // Crossing a chunk boundary fetches the next chunk only.
        let tail = loader.read(CHUNK - 2, 4).unwrap();
        assert_eq!(tail, data[CHUNK as usize - 2..CHUNK as usize + 2]);
        assert_eq!(fetcher.log.lock().unwrap().calls.len(), 2);
        assert_eq!(loader.held_bytes(), 2 * CHUNK as usize);
        assert_eq!(loader.total().unwrap(), Some(data.len() as u64));
    }

    #[test]
    fn prefetch_is_bounded_and_never_gets_ahead_too_far() {
        let data = vec![7u8; 40 * CHUNK as usize];
        let (mut loader, fetcher) = loader(data, true);
        loader.prefetch(0, 64 * 1024 * 1024).unwrap();
        assert!(loader.held_bytes() <= MAX_HELD);
        assert!(loader.fetched_bytes() <= READ_AHEAD + CHUNK);
        assert!(fetcher.log.lock().unwrap().calls.len() <= 9);
        // Dropping behind frees the budget and permits more read-ahead.
        loader.drop_before(8 * CHUNK);
        loader.prefetch(8 * CHUNK, READ_AHEAD).unwrap();
        assert!(loader.held_bytes() <= MAX_HELD);
    }

    #[test]
    fn two_hundred_fallback_reads_whole_body() {
        let data: Vec<u8> = (0..5000).map(|i| (i * 3) as u8).collect();
        let (mut loader, fetcher) = loader(data.clone(), false);
        assert_eq!(loader.read(1000, 10).unwrap(), data[1000..1010]);
        let calls = fetcher.log.lock().unwrap().calls.clone();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].0.is_some());
        assert_eq!(loader.total().unwrap(), Some(5000));
        assert_eq!(loader.read(4995, 100).unwrap(), data[4995..5000]);
    }

    #[test]
    fn body_limit_rejects_huge_two_hundred() {
        // A `200` response bigger than BODY_LIMIT is refused before storing.
        let data = vec![0u8; BODY_LIMIT as usize + 1];
        let (mut loader, _) = loader(data, false);
        assert_eq!(loader.read(0, 1).unwrap_err(), Error::TooLarge);
    }

    #[test]
    fn missing_chunk_at_end_returns_short_read() {
        let data = vec![1u8; 10];
        let (mut loader, _) = loader(data.clone(), true);
        assert_eq!(loader.read(0, 100).unwrap(), data);
        assert!(loader.read(100, 10).unwrap().is_empty());
    }
}
