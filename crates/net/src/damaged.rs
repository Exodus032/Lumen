//! The readers of everything servers send over damaged input.

use std::borrow::Cow;
use std::io::Read;
use std::time::{Instant, SystemTime};

use lumen_common::Url;
use lumen_common::fetch::SiteContext;
use lumen_common::net::{Client, Destination, Request, Response, Tainting};
use lumen_damage::{Check, Meter};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
};

use crate::cookie::Jar;
use crate::h2::{self, Frame};
use crate::{
    alt_svc, cache, content_decoder, disk, h3, hpack, huffman, known_coding, local, quic, socket,
};

#[global_allocator]
static METER: Meter = Meter;

fn fields() -> Vec<(String, String)> {
    [
        (":status", "200"),
        ("content-type", "text/html; charset=utf-8"),
        ("cache-control", "max-age=300"),
        ("x-odd", "\u{1}~~~{}"),
        ("set-cookie", "a=b; Path=/"),
        ("x-odd", "\u{1}~~~{}"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .to_vec()
}

const CACHE_KEY: &str = "l https://a.com https://a.com https://b.com/x";

fn cache_entry() -> cache::Entry {
    cache::Entry {
        response: Response {
            url: Url::parse("https://b.com/x").unwrap(),
            status: 200,
            headers: fields()[1..3].to_vec(),
            body: b"some of the page".to_vec(),
            tainting: Tainting::Basic,
        },
        vary: vec![("accept".into(), Some([7; 16])), ("cookie".into(), None)],
        fresh_until: 1_800_000_000_000,
    }
}

fn header_block() -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = hpack::Encoder::new(4096);
    encoder.set_max_size(100);
    encoder.set_max_size(300);
    let fields = fields();
    encoder.encode(fields.iter().map(|(n, v)| (&**n, &**v)), &mut out);
    out
}

/// A connection's worth of HTTP/2 frames.
fn h2_frames() -> Vec<u8> {
    let mut out = Vec::new();
    h2::write_settings(&mut out, &[(1, 4096), (4, 65_535)]);
    h2::write_settings_ack(&mut out);
    let block = header_block();
    h2::write_frame_header(&mut out, block.len() + 7, 1, 0x2C, 1);
    out.extend([1, 0, 0, 0, 0, 15]);
    out.extend(&block);
    out.push(0);
    h2::write_data(&mut out, 1, b"some of the page", true);
    h2::write_window_update(&mut out, 0, 1000);
    h2::write_rst_stream(&mut out, 3, 8);
    h2::write_ping(&mut out, false, [7; 8]);
    h2::write_frame_header(&mut out, 3, 9, 4, 1);
    out.extend(&block[..3]);
    h2::write_goaway(&mut out, 1, 0);
    out
}

fn read_h2(mut bytes: &[u8]) {
    let mut decoder = hpack::Decoder::new(65_536);
    while let Ok(Some((frame, used))) = h2::parse_frame(bytes, 16_384) {
        bytes = &bytes[used..];
        if let Frame::Headers { block, .. } | Frame::Continuation { block, .. } = frame
            && let Ok((fields, _)) = decoder.decode(block, 1 << 18)
        {
            let size: usize = fields.iter().map(|(n, v)| n.len() + v.len()).sum();
            assert!(size <= 1 << 18);
        }
    }
}

/// Instructions of a QPACK encoder: capacity, two inserts, a duplicate.
const INSERTS: &[u8] = b"\x3F\xE1\x1F\xC1\x03abc\x43x-a\x05value\x00\x81\x01z";

fn read_qpack(bytes: &[u8]) {
    let mut decoder = h3::QpackDecoder::new(65_536);
    let mut good = INSERTS.to_vec();
    assert_eq!(decoder.feed_encoder(&mut good), Ok(()));
    let _ = decoder.decode(bytes);
    let mut stream = Vec::new();
    for piece in bytes.chunks(7) {
        stream.extend_from_slice(piece);
        if decoder.feed_encoder(&mut stream).is_err() {
            break;
        }
        let _ = decoder.decode(piece);
    }
}

/// One packet of HTTP/3: acknowledgement, streams with HTTP/3 frames, and
/// the small frames.
fn packet() -> Vec<u8> {
    let mut stream = Vec::new();
    h3::write_frame(1, &h3::encode_field_section(&fields()), &mut stream);
    h3::write_frame(0, b"some of the page", &mut stream);
    let mut out = Vec::new();
    for frame in [
        quic::Frame::Ack(quic::AckFrame {
            largest: 0,
            delay: 3,
            ranges: vec![(0, 0)],
        }),
        quic::Frame::MaxData(1 << 20),
        quic::Frame::MaxStreamData { id: 0, max: 9 },
        quic::Frame::Stream {
            id: 3,
            offset: 0,
            data: [&[0][..], &[4, 2, 1, 5]].concat(),
            fin: false,
        },
        quic::Frame::Stream {
            id: 7,
            offset: 0,
            data: [&[2][..], INSERTS].concat(),
            fin: false,
        },
        quic::Frame::Stream {
            id: 0,
            offset: 4,
            data: stream[4..].to_vec(),
            fin: true,
        },
        quic::Frame::Stream {
            id: 0,
            offset: 0,
            data: stream[..6].to_vec(),
            fin: false,
        },
        quic::Frame::PathChallenge([1; 8]),
        quic::Frame::HandshakeDone,
    ] {
        frame.encode(&mut out);
    }
    out
}

fn gzipped(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::GzBuilder::new()
        .filename("page")
        .write(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).expect("memory");
    encoder.finish().expect("memory")
}

fn zlib(data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data).expect("memory");
    encoder.finish().expect("memory")
}

const PAGE: &str = "<p>some of the page, and some of the page again: page, page, some page</p>";
/// [`PAGE`] three times, by the reference encoders.
const BROTLI: &[u8] = include_bytes!("testdata/page.br");
const ZSTD: &[u8] = include_bytes!("testdata/page.zst");

fn decode(coding: &str, bytes: &[u8]) {
    let coding = known_coding(coding).expect("known");
    let mut buffer = vec![0; 32 << 10];
    let mut reader = content_decoder(coding, bytes);
    let mut total = 0;
    // (As much as a page may have in the browser is more than a test needs.)
    while let Ok(n @ 1..) = reader.read(&mut buffer) {
        total += n;
        if total > 8 << 20 {
            break;
        }
    }
}

/// Answers every request with the same bytes.
#[derive(Clone, Debug)]
struct Canned(Vec<u8>);

impl Connector for Canned {
    type Out = CannedTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _chained: Option<()>,
    ) -> Result<Option<CannedTransport>, ureq::Error> {
        Ok(Some(CannedTransport {
            buffers: LazyBuffers::new(
                details.config.input_buffer_size(),
                details.config.output_buffer_size(),
            ),
            answer: self.0.clone(),
            at: 0,
        }))
    }
}

#[derive(Debug)]
struct CannedTransport {
    buffers: LazyBuffers,
    answer: Vec<u8>,
    at: usize,
}

impl Transport for CannedTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, _: usize, _: NextTimeout) -> Result<(), ureq::Error> {
        Ok(())
    }

    fn await_input(&mut self, _: NextTimeout) -> Result<bool, ureq::Error> {
        let input = self.buffers.input_append_buf();
        let rest = &self.answer[self.at..];
        let n = rest.len().min(input.len()).min(100);
        input[..n].copy_from_slice(&rest[..n]);
        self.buffers.input_appended(n);
        self.at += n;
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        false
    }
}

const ANSWER: &str = "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\
Transfer-Encoding: chunked\r\nSet-Cookie: a=b\r\nX: \t y \r\n\r\n5;ext=1\r\nhello\r\n1a\r\nabcdefghijklmnopqrstuvwxyz\r\n0\r\nT: 1\r\n\r\n";
const PLAIN_ANSWER: &str =
    "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world";

fn read_h1(bytes: &[u8]) -> Option<Vec<u8>> {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        Canned(bytes.to_vec()),
        ureq::unversioned::resolver::DefaultResolver::default(),
    );
    let mut answer = agent.get("http://127.0.0.1/").call().ok()?;
    let mut body = Vec::new();
    let reader = answer.body_mut().with_config().limit(1 << 20).reader();
    { reader }.read_to_end(&mut body).ok()?;
    Some(body)
}

const COOKIES: &[&str] = &[
    "__Host-id=a3fWa; Expires=Wed, 21 Oct 2099 07:28:00 GMT; Max-Age=3600; Secure; HttpOnly; Path=/; SameSite=Lax",
    "k=v; Domain=.a.example.com; Path=/x; Expires=Wednesday, 09-Nov-99 23:12:40 GMT",
];

fn read_headers(text: &str) {
    let url = Url::parse("https://www.a.example.com/x/y").expect("a URL");
    let mut jar = Jar::default();
    jar.set(text, &url, SiteContext::Strict);
    jar.set_from_script(text, &url, SiteContext::Strict);
    let shown = jar.header(&url, SiteContext::Strict, true);
    assert!(!shown.contains(['\r', '\n', '\0']));
    let mut services = alt_svc::AltSvcCache::default();
    services.learn("a", &url, [("alt-svc", text)], Instant::now());
    cache::parse_http_date(text);
    for name in ["cache-control", "expires", "age", "date", "last-modified"] {
        let response = Response {
            url: url.clone(),
            status: 200,
            headers: vec![
                (name.to_owned(), text.to_owned()),
                (
                    "date".to_owned(),
                    "Sun, 06 Nov 1994 08:49:37 GMT".to_owned(),
                ),
            ],
            body: Vec::new(),
            tainting: Tainting::Basic,
        };
        cache::HttpCache::default().store("k", Cow::Owned(response), &[], SystemTime::now());
    }
}

#[test]
fn the_samples_are_read() {
    let mut frames = 0;
    let bytes = h2_frames();
    let mut rest = &bytes[..];
    while let Ok(Some((_, used))) = h2::parse_frame(rest, 16_384) {
        rest = &rest[used..];
        frames += 1;
    }
    assert_eq!((frames, rest.len()), (9, 0));
    let mut decoder = hpack::Decoder::new(65_536);
    assert_eq!(
        decoder.decode(&header_block(), 1 << 18).expect("a block").0,
        fields()
    );
    assert_eq!(read_h1(ANSWER.as_bytes()).expect("a body").len(), 31);
    assert_eq!(
        read_h1(PLAIN_ANSWER.as_bytes()).expect("a body"),
        b"hello world"
    );
    let page = PAGE.repeat(3);
    for (coding, bytes) in [
        ("gzip", &gzipped(page.as_bytes())[..]),
        ("deflate", &zlib(page.as_bytes())),
        ("br", BROTLI),
        ("zstd", ZSTD),
    ] {
        let mut out = String::new();
        let mut reader = content_decoder(coding, bytes);
        reader.read_to_string(&mut out).expect(coding);
        assert_eq!(out, page, "{coding}");
    }
}

lumen_damage::checks! {
    h1 => Check::texts(&[ANSWER, PLAIN_ANSWER])
        .words(&["\r\n", "HTTP/1.1 ", "Content-Length: ", "Transfer-Encoding: chunked\r\n", "ffffffffffffffff", ": ", "0\r\n\r\n", "\n"])
        .memory(8)
        .longest(60_000)
        .quick(1500)
        .run(|bytes| { read_h1(bytes); });
    h2 => Check::new([h2_frames()]).memory(4).quick(5000).run(read_h2);
    hpack => Check::new([header_block()]).memory(4).quick(5000).run(|bytes| {
        let mut decoder = hpack::Decoder::new(65_536);
        for _ in 0..3 {
            if decoder.decode(bytes, 1 << 18).is_err() {
                break;
            }
        }
    });
    huffman => Check::new([{
            let mut out = Vec::new();
            huffman::encode(b"www.example.com \x01~", &mut out);
            out
        }])
        .quick(5000)
        .run(|bytes| { huffman::decode(bytes); });
    qpack => Check::new([
            h3::encode_field_section(&fields()),
            INSERTS.to_vec(),
            // Required count 3, base 2; dynamic and post-base entries.
            vec![4, 0x80, 0x80, 0x81, 0x10, 0x40, 1, b'x', 0, 1, b'y', 0xD9],
        ])
        .memory(4)
        .quick(5000)
        .run(read_qpack);
    quic_frames => Check::new([packet()]).memory(24).quick(300).run(quic::read_frames);
    quic_parameters => Check::new([vec![
            1, 2, 0x67, 0x10, 4, 4, 0x80, 1, 0, 0, 6, 1, 9, 7, 1, 9, 8, 1, 9, 9, 1, 9, 0x0B, 1, 25,
            0x0F, 2, 1, 2, 0, 2, 3, 4,
        ]])
        .quick(300)
        .run(quic::read_parameters);
    quic_datagrams => Check::new([[
            &[0xC0, 0, 0, 0, 1, 8, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 2, 0, 0x41, 0x00][..],
            &[7; 256],
        ].concat()])
        .quick(300)
        .run(quic::read_datagram);
    gzip => Check::new([gzipped(PAGE.repeat(3).as_bytes())])
        .memory(4)
        .quick(3000)
        .run(|bytes| decode("gzip", bytes));
    deflate => Check::new([zlib(PAGE.repeat(3).as_bytes())])
        .memory(4)
        .quick(3000)
        .run(|bytes| decode("deflate", bytes));
    brotli => Check::new([BROTLI.to_vec()])
        .memory(40)
        .quick(2000)
        .run(|bytes| decode("br", bytes));
    zstd => Check::new([ZSTD.to_vec()])
        .memory(40)
        .quick(2000)
        .run(|bytes| decode("zstd", bytes));
    websocket => Check::new([
            // Text, a message in two parts around a ping, 16-bit length, close.
            [&b"\x81\x02hi\x01\x02ab\x89\x01p\x80\x01c\x82\x7E\x00\x80"[..], &[9; 128], b"\x88\x04\x03\xE8ok"].concat(),
        ])
        // (A message may be 16 MiB; its frame says so before it comes.)
        .memory(24)
        .quick(5000)
        .run(socket::read_messages);
    event_stream => Check::texts(&["\u{FEFF}id: 1\r\nevent: a\rdata: x\ndata:y\n\nretry: 100\n: c\n\ndata\n\n"])
        .words(&["data:", "\r\n", "\r", "\n\n", "id:", "retry:9999999999999999999", "event:"])
        .memory(8)
        .quick(5000)
        .run(socket::read_events);
    http_cache => Check::new([disk::sample(CACHE_KEY, &cache_entry())])
        .memory(4)
        .quick(5000)
        .run(|bytes| {
            // Whatever is taken is what was written, up to unused bytes.
            if let Some(entry) = disk::read_sample(bytes, CACHE_KEY, cache_entry().fresh_until) {
                assert_eq!(entry, cache_entry());
            }
        });
    http_cache_index => Check::new([disk::sample_index()])
        .memory(4)
        .quick(5000)
        .run(|bytes| {
            let written = disk::sample_index();
            for record in disk::read_index(bytes) {
                assert!(written.chunks(record.len()).any(|r| r == record));
            }
        });
    headers => Check::texts(COOKIES)
        .words(&["Max-Age=", "Expires=", "; ", "Domain=", "Path=/", "SameSite=None", "h3=\":443\"; ma=", "max-age=", "GMT", "-", "[::1]:"])
        .memory(4)
        .quick(3000)
        .run_text(read_headers);
    data_urls => Check::texts(&["data:text/plain;charset=utf-8;base64,aGVsbG8%3D", "data:,a%20b"])
        .words(&[";base64", "%", "%0", ",", "=", "==", "/", "data:"])
        .memory(4)
        .quick(5000)
        .run_text(|text| {
            if let Ok(url) = Url::parse(&format!("data:{text}")) {
                let client = Client::top(url.clone());
                let request = Request::from_client(url, Destination::Other, &client);
                let _ = local::fetch_data(&request);
            }
        });
    urls => Check::texts(&["https://user:p%40ss@www.ex\u{e4}mple.com:8080/a/../b;c?d=e&f#g", "http://[1080::8:800:200C:417A]/", "file:///C:/x/..", "blob:https://a/1"])
        .words(&["..", "%2e", "@", ":", "\\", "xn--", "0x7f.1", "[", "::", "?", "#", "javascript:"])
        .memory(4)
        .quick(5000)
        .run_text(|text| {
            if let Ok(url) = Url::parse(text) {
                let _ = url.join(text);
                lumen_common::site::site_key(&url.origin());
            }
        });
}
