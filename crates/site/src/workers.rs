//! Service workers live in the process of their site. Documents are the
//! browser's to fetch: it asks the worker they belong to first, wherever the
//! page that wants them runs.

use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use lumen_common::net::{FetchTiming, Fetcher, Request, Response, ResponseHead, Tainting};
use lumen_common::permissions::NotificationAction;
use lumen_common::{Error, Result, Url};

use crate::fetch::Bytes;
use crate::guard::Site;
use crate::sites::Sites;

/// As long as a worker has for a request in one process.
const PATIENCE: Duration = Duration::from_secs(60);

/// What a worker says to a request for a document.
#[derive(Debug)]
pub enum Served {
    /// The network's.
    Passes,
    Answer(ResponseHead, Bytes),
    Fails(Error),
}

/// What a worker wants from the browser.
#[derive(Debug)]
pub enum Wish {
    Notification(NotificationAction),
    /// `clients.openWindow()`: the request's number and the address.
    Open(u32, Url),
    /// `client.focus()`: the engine of its tab.
    Focus(u64),
}

/// The network for documents.
pub(crate) struct Door {
    pub inner: Arc<dyn Fetcher>,
    pub sites: Weak<Sites>,
}

impl Door {
    fn worker(&self, request: &Request) -> Option<Result<Response>> {
        if !request.destination.is_navigation() || request.sandboxed {
            return None;
        }
        let process = self.sites.upgrade()?.with_workers(&request.url)?;
        let (answer, served) = channel();
        let _asked = process.serve(request, answer)?;
        let until = Instant::now() + PATIENCE;
        let served = loop {
            match served.recv_timeout(Duration::from_millis(200)) {
                Ok(served) => break served,
                Err(RecvTimeoutError::Timeout) if Instant::now() < until && !process.is_over() => {}
                Err(_) => return None,
            }
        };
        match served {
            Served::Passes => None,
            Served::Fails(error) => Some(Err(error)),
            Served::Answer(head, body) => Some(Ok(Response {
                // (It speaks for this address and no other.)
                url: request.url.clone(),
                status: head.status,
                headers: head.headers,
                body: body.0,
                tainting: Tainting::Basic,
            })),
        }
    }
}

impl Fetcher for Door {
    fn fetch(&self, request: &Request) -> Result<Response> {
        match self.worker(request) {
            Some(response) => response,
            None => self.inner.fetch(request),
        }
    }

    fn timing(&self, request: &Request) -> Option<FetchTiming> {
        self.inner.timing(request)
    }
}

/// Whether one is listed for the origin of `url`.
pub fn listed(list: &Path, url: &Url) -> bool {
    let origin = url.origin().ascii_serialization();
    let all = std::fs::read_to_string(list).unwrap_or_default();
    all.lines()
        .any(|line| line.split('\t').next() == Some(origin.as_str()))
}

impl Sites {
    /// The process whose workers may have something to say about `url`.
    fn with_workers(&self, url: &Url) -> Option<Arc<crate::process::Process>> {
        let site = Site::of(url).filter(|site| matches!(site, Site::Web(_)))?;
        let list = self.stores().and_then(|stores| stores.workers.as_ref());
        match list {
            Some(list) => listed(list, url)
                .then(|| self.process(&site).ok())
                .flatten(),
            // (Workers of this session only: they are where they started.)
            None => self.of(&site).filter(|process| !process.is_over()),
        }
    }
}
