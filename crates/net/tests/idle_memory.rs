//! What connections cost that wait in the pool for another request: pages
//! with adverts leave dozens of them behind.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread;

use lumen_common::Url;
use lumen_common::net::{CacheMode, Destination, Fetcher, Request};
use lumen_net::NetFetcher;

/// Bytes allocated in this process.
static HELD: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: every call is passed on to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HELD.fetch_add(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: the caller's promises, handed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: the same.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A server that keeps its connections; its address.
fn server() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            thread::spawn(move || {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while let Some(Ok(line)) = lines.next() {
                    if line.is_empty() {
                        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    }
                }
            });
        }
    });
    Url::parse(&url).unwrap()
}

#[test]
fn idle_connections_keep_no_buffers() {
    const COUNT: usize = 16;
    let fetcher = NetFetcher::new();
    let servers: Vec<Url> = (0..=COUNT).map(|_| server()).collect();
    let get = |url: &Url| {
        let mut request = Request::get(url.clone(), Destination::Document);
        request.cache = CacheMode::NoStore;
        let response = fetcher.fetch(&request).unwrap();
        assert_eq!(response.body, b"ok");
    };
    // (What the first request ever makes.)
    get(&servers[COUNT]);
    let before = HELD.load(Ordering::Relaxed);
    servers[..COUNT].iter().for_each(get);
    let each = (HELD.load(Ordering::Relaxed) - before) / COUNT as isize;
    assert!(each < 64 << 10, "{each} bytes per connection");
    // They still work.
    servers.iter().for_each(get);
}
