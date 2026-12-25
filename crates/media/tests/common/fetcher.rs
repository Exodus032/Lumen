//! A server with one file.

use std::sync::Mutex;

use lumen_common::net::{Fetcher, Request, Response};

pub struct FixtureFetcher {
    pub data: Vec<u8>,
    pub calls: Mutex<usize>,
}

impl Fetcher for FixtureFetcher {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        *self.calls.lock().unwrap() += 1;
        let total = self.data.len();
        let range = request
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .and_then(|(_, value)| value.strip_prefix("bytes="))
            .and_then(|value| value.split_once('-'));
        if let Some((start, end)) = range {
            let start: usize = start.parse().unwrap_or(0);
            let end: usize = end.parse().unwrap_or(total.saturating_sub(1));
            let end = end.min(total.saturating_sub(1));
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
            headers: Vec::new(),
            body: self.data.clone(),
            tainting: lumen_common::net::Tainting::Basic,
        })
    }
}
