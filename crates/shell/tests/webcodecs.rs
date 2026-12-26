//! WebCodecs in the real pipeline with the real codecs. The expected values
//! are Chromium 159's for the same script.
#![cfg(windows)]

mod support;

use std::sync::Arc;

use lumen_common::fakes::MapFetcher;
use support::Page;

/// `say` an error, encode `n` pictures of a canvas: a white square on a colour
/// that gets redder, and decode with a log of what happens.
const TOOLS: &str = "
const say = e => e.name + ': ' + e.message, tick = ms => new Promise(r => setTimeout(r, ms));
const picture = i => {
  const c = new OffscreenCanvas(160, 96), x = c.getContext('2d');
  x.fillStyle = `rgb(${i * 20},100,200)`; x.fillRect(0, 0, 160, 96);
  x.fillStyle = 'white'; x.fillRect(i * 8, 20, 30, 30);
  return new VideoFrame(c, { timestamp: i * 40000, duration: 40000 });
};
const encode = async (config, n) => {
  const chunks = []; let meta;
  const e = new VideoEncoder({ output: (c, m) => { chunks.push(c); meta ??= m.decoderConfig; }, error: x => { throw x; } });
  e.configure({ width: 160, height: 96, ...config });
  for (let i = 0; i < n; i++) { const f = picture(i); e.encode(f, { keyFrame: i === 6 }); f.close(); }
  await e.flush(); e.close();
  return { chunks, meta };
};
const logged = async f => {
  const log = [], d = new VideoDecoder({ output: v => { log.push('o' + v.timestamp); v.close(); }, error: e => log.push('E ' + say(e)) });
  d.ondequeue = () => log.push('dq');
  try { await f(d, log); } catch (e) { log.push('throw ' + say(e)); }
  await tick(60);
  log.push(d.state);
  return log.join(' | ');
};
";

fn page() -> Page {
    let web = MapFetcher::new().with("https://v.test/", "text/html", "<!doctype html><p>codecs");
    let media = Arc::new(lumen_media::MediaEngine::new());
    Page::watch(Arc::new(web), media, "https://v.test/")
}

fn run(page: &Page, body: &str) -> String {
    page.run(&format!("{TOOLS}\n{body}"))
}

#[test]
fn encoded_pictures_come_back() {
    let page = page();
    // The square of the last picture and the colour beside it.
    for (codec, format) in [("vp8", "I420"), ("avc1.42001f", "NV12")] {
        let seen = run(
            &page,
            &format!(
                "const {{ chunks, meta }} = await encode({{ codec: '{codec}' }}, 5), frames = [];
                 const d = new VideoDecoder({{ output: f => frames.push(f), error: e => {{ throw e; }} }});
                 d.configure(meta); for (const c of chunks) d.decode(c); await d.flush();
                 const c = new OffscreenCanvas(160, 96), x = c.getContext('2d'); x.drawImage(frames[4], 0, 0);
                 const near = (at, want) => [...x.getImageData(...at, 1, 1).data].every((v, i) => Math.abs(v - want[i]) < 12);
                 return [frames.length, frames[4].format, frames[4].timestamp, frames[4].duration, near([47, 35], [255, 255, 255, 255]), near([130, 80], [80, 100, 200, 255])].join();"
            ),
        );
        assert_eq!(
            seen,
            format!("5,{format},160000,40000,true,true"),
            "{codec}"
        );
    }
}

#[test]
fn events_and_errors_come_in_the_order_of_chromium() {
    let page = page();
    let key = "Failed to execute 'decode' on 'VideoDecoder': A key frame is required after configure() or flush().";
    for (script, expected) in [
        (
            "d.configure(vp8); d.decode(P[0]); const a = d.flush().then(() => log.push('f1')); d.decode(P[6]); await d.flush(); log.push('f2');",
            "dq | o0 | f1 | dq | o240000 | f2 | configured",
        ),
        (
            "d.configure(vp8); d.decode(P[0]); d.flush().catch(e => log.push('F ' + say(e))); d.reset(); log.push(d.state, 'q' + d.decodeQueueSize);",
            "unconfigured | q0 | F AbortError: Aborted due to reset() | dq | unconfigured",
        ),
        (
            "d.configure(vp8); d.decode(P[0]); d.flush().catch(e => log.push('F ' + say(e))); d.close(); log.push(d.state);",
            "closed | F AbortError: Aborted due to close() | dq | closed",
        ),
        (
            "d.configure(vp8); d.decode(P[0]); d.decode(P[1]); d.configure(vp8); d.decode(P[6]); await d.flush(); log.push('fl');",
            "dq | o0 | dq | o40000 | dq | o240000 | fl | configured",
        ),
        (
            "d.configure({ codec: 'bogus' });",
            "E NotSupportedError: Unknown or ambiguous codec name. | dq | closed",
        ),
        (
            "d.configure({ codec: 'theora' }); log.push(d.state);",
            "configured | E OperationError: Unsupported configuration. Check isConfigSupported() and separately verify the description (if required) prior to calling configure(). | dq | closed",
        ),
        (
            "d.configure(vp8); d.decode(P[1]);",
            &format!("throw DataError: {key} | configured"),
        ),
        (
            "d.decode(P[0]);",
            "throw InvalidStateError: Failed to execute 'decode' on 'VideoDecoder': Cannot call 'decode' on an unconfigured codec. | unconfigured",
        ),
    ] {
        let body = format!(
            "globalThis.P ??= (await encode({{ codec: 'vp8' }}, 7)).chunks; const P = globalThis.P, vp8 = {{ codec: 'vp8' }};
             return logged(async (d, log) => {{ {script} }});"
        );
        assert_eq!(run(&page, &body), expected, "{script}");
    }
}

#[test]
fn frames_hold_what_script_gave_them() {
    let page = page();
    let seen = run(
        &page,
        "const out = [], tryit = f => { try { out.push(f()); } catch (e) { out.push(say(e)); } };
         const f = new VideoFrame(new Uint8Array(24).map((_, i) => i), { format: 'I420', codedWidth: 4, codedHeight: 4, timestamp: 3 });
         const big = new Uint8Array(54), layout = await f.copyTo(big, { layout: [{ offset: 0, stride: 8 }, { offset: 40, stride: 2 }, { offset: 50, stride: 2 }] });
         out.push(JSON.stringify(layout), big.slice(0, 12).join(), big.slice(40, 44).join());
         const half = new VideoFrame(f, { visibleRect: { x: 0, y: 0, width: 2, height: 2 }, displayWidth: 8, displayHeight: 8, timestamp: 9 });
         out.push([half.codedWidth, half.visibleRect.width, half.displayWidth, half.timestamp, half.format, JSON.stringify(half.colorSpace)].join(' '));
         tryit(() => f.allocationSize({ rect: { x: 1, y: 0, width: 2, height: 2 } }));
         tryit(() => f.allocationSize({ format: 'NV12' }));
         const moved = structuredClone(f, { transfer: [f] });
         out.push([f.format, f.codedWidth, f.timestamp, moved.format, moved.allocationSize()].join(' '));
         tryit(() => new VideoFrame(f));
         const b = await createImageBitmap(half); out.push(b.width + 'x' + b.height);
         return out.join('\\n');",
    );
    let expected = [
        r#"[{"offset":0,"stride":8},{"offset":40,"stride":2},{"offset":50,"stride":2}]"#,
        "0,1,2,3,0,0,0,0,4,5,6,7",
        "16,17,18,19",
        r#"4 2 8 9 I420 {"fullRange":false,"matrix":"bt709","primaries":"bt709","transfer":"bt709"}"#,
        "TypeError: Failed to execute 'allocationSize' on 'VideoFrame': Invalid rect. x is not sample-aligned in plane 1.",
        "NotSupportedError: Failed to execute 'allocationSize' on 'VideoFrame': copyTo() doesn't support explicit copy to non-RGB formats. Remove format parameter to use VideoFrame's pixel format.",
        " 0 3 I420 24",
        "InvalidStateError: Failed to construct 'VideoFrame': The VideoFrame has been closed",
        "8x8",
    ];
    assert_eq!(
        seen.replace("\\n", "\n").replace("\\\"", "\""),
        expected.join("\n")
    );
}

#[test]
fn a_worker_decodes_and_sends_frames() {
    let page = page();
    let seen = run(
        &page,
        "const { chunks, meta } = await encode({ codec: 'vp8' }, 3);
         const source = `onmessage = async ({ data }) => {
           const d = new VideoDecoder({ output: f => postMessage(f, [f]), error: e => postMessage(String(e)) });
           d.configure(data.meta); for (const c of data.chunks) d.decode(c); await d.flush();
           postMessage([typeof MediaStreamTrackProcessor, typeof ImageDecoder].join());
         }`;
         const w = new Worker(URL.createObjectURL(new Blob([source]))), got = [];
         const done = new Promise((r, no) => { w.onerror = e => no(e.message); w.onmessage = ({ data }) => { got.push(data instanceof VideoFrame ? data.timestamp + ' ' + data.format : data); if (typeof data === 'string') r(); }; });
         w.postMessage({ chunks, meta }); await done; w.terminate();
         return got.join(' | ');",
    );
    assert_eq!(
        seen,
        "0 I420 | 40000 I420 | 80000 I420 | undefined,function"
    );
}

#[test]
fn sound_is_encoded_and_decoded() {
    let page = page();
    for codec in ["opus", "mp4a.40.2"] {
        let seen = run(
            &page,
            &format!(
                "const chunks = []; let meta;
                 const e = new AudioEncoder({{ output: (c, m) => {{ chunks.push(c); meta ??= m.decoderConfig; }}, error: x => {{ throw x; }} }});
                 e.configure({{ codec: '{codec}', sampleRate: 48000, numberOfChannels: 2, bitrate: 128000 }});
                 const tone = new Float32Array(96000).map((_, i) => Math.sin((i >> 1) * 440 * 2 * Math.PI / 48000) * .5);
                 for (let i = 0; i < 48000; i += 4800) {{ const a = new AudioData({{ format: 'f32', sampleRate: 48000, numberOfFrames: 4800, numberOfChannels: 2, timestamp: i / .048, data: tone.subarray(i * 2, i * 2 + 9600) }}); e.encode(a); a.close(); }}
                 await e.flush();
                 const pcm = [], d = new AudioDecoder({{ output: a => {{ const p = new Float32Array(a.numberOfFrames); a.copyTo(p, {{ planeIndex: 0, format: 'f32-planar' }}); pcm.push(...p); }}, error: x => {{ throw x; }} }});
                 d.configure(meta); for (const c of chunks) d.decode(c); await d.flush();
                 let rises = 0; for (let i = 1; i < pcm.length; i++) rises += pcm[i - 1] < 0 && pcm[i] >= 0;
                 return [chunks.every(c => c.type === 'key'), Math.abs(rises - 440) < 25, Math.abs(Math.max(...pcm) - .5) < .1].join();"
            ),
        );
        assert_eq!(seen, "true,true,true", "{codec}");
    }
}

#[test]
fn images_and_tracks_give_frames() {
    let page = page();
    // Two frames of one pixel, 100 and 200 ms.
    let seen = run(
        &page,
        "const gif = Uint8Array.from(atob('R0lGODlhAQABAPAAAP8AAAAA/yH/C05FVFNDQVBFMi4wAwECAAAh+QQACgAAACwAAAAAAQABAAACAkQBACH5BAAUAAAALAAAAAABAAEAAAICTAEAOw=='), c => c.charCodeAt(0));
         const d = new ImageDecoder({ data: gif, type: 'image/gif' }); await d.tracks.ready;
         const t = d.tracks.selectedTrack, { image } = await d.decode({ frameIndex: 1 });
         const far = await d.decode({ frameIndex: 5 }).catch(say);
         return [t.frameCount, t.animated, t.repetitionCount, image.format, image.timestamp, image.duration, far].join();",
    );
    assert_eq!(
        seen,
        "2,true,2,BGRX,100000,200000,RangeError: The frame index provided (5) is outside the range [0, 2)."
    );
    let seen = run(
        &page,
        "const g = new MediaStreamTrackGenerator({ kind: 'video' }), p = new MediaStreamTrackProcessor({ track: g });
         const r = p.readable.getReader(), w = g.writable.getWriter(), next = r.read(), f = picture(2);
         await tick(20); await w.write(f);
         const { value, done } = await next, at = value.timestamp === f.timestamp, c = new OffscreenCanvas(160, 96), x = c.getContext('2d');
         x.drawImage(value, 0, 0); const px = x.getImageData(30, 30, 1, 1).data; value.close();
         await w.close(); const end = await r.read();
         return [g.kind, f.format, done, at, value.codedWidth, px[0] > 240 && px[1] > 240, end.done].join();",
    );
    assert_eq!(seen, "video,,false,true,0,true,true");
}

/// A codec nobody holds any more still reports that its configuration does
/// not work.
#[test]
fn a_dropped_codec_reports_its_error() {
    let seen = run(
        &page(),
        "const seen = codec => new Promise(r => new VideoDecoder({ output() {}, error: e => r(e.name) }).configure({ codec }));
         return [await seen('theora'), await seen('bogus')].join();",
    );
    assert_eq!(seen, "OperationError,NotSupportedError");
}
