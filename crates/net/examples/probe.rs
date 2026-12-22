//! Throwaway: fetch URLs with Lumen's network stack and print what came back.
use lumen_common::Url;
use lumen_common::net::{Client, Destination, Fetcher, Request};

fn main() {
    let f = lumen_net::NetFetcher::new();
    for arg in std::env::args().skip(1) {
        let url = Url::parse(&arg).unwrap();
        match f.fetch(&Request::get(url, Destination::Document)) {
            Ok(r) => {
                let body = String::from_utf8_lossy(&r.body);
                let title = body
                    .split_once("<title>")
                    .and_then(|(_, t)| t.split_once("</title>"))
                    .map(|(t, _)| t.to_owned());
                println!(
                    "{} {} len={} title={:?} textarea={} sorry={} form_actions={:?}",
                    r.status,
                    r.url,
                    r.body.len(),
                    title,
                    body.contains("<textarea"),
                    body.contains("/sorry/") || body.contains("unusual traffic"),
                    body.match_indices("action=\"")
                        .map(|(i, _)| &body[i..(i + 60).min(body.len())])
                        .take(4)
                        .collect::<Vec<_>>()
                );
                for (k, v) in &r.headers {
                    if k.eq_ignore_ascii_case("set-cookie") {
                        println!("  set-cookie: {}", &v[..v.len().min(140)]);
                    }
                }
                println!(
                    "  document.cookie: {}",
                    f.document_cookies(&Client::top(r.url.clone()))
                );
                if let Ok(p) = std::env::var("PROBE_SAVE") {
                    std::fs::write(p, &r.body).unwrap();
                }
            }
            Err(e) => println!("ERR {e}"),
        }
    }
}
