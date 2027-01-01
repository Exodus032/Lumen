#!/usr/bin/env python3
"""What seeks take: in Lumen, in another build of it, in Chromium.

    python tests/media/seek.py --lumen target/release/lumen.exe FILM.mp4 … [--lumen OLD.exe] [--chrome] [--ways file,hls,mse] [--play] [--delay 20]

Median and longest of twenty seeks to random places, forward, backward and in
steps of a tenth of a second, in ms; then the position is dragged through the
film for two seconds: pictures shown on the way, and ms until the place where
it was let go. Each run is headless and silent, with a profile of its own.

Without a film it takes smoke/large.mp4, which has a keyframe twice a second:
what seeks cost shows in films with seconds between them. `hls` and `mse` need
a fragmented film (`ffmpeg -i IN -c copy -movflags
frag_keyframe+empty_moov+default_base_moof OUT`); others are played as files.
`--delay`: ms before the server answers. Numbers only compare between runs on
the same computer at the same time.
"""

import argparse
import asyncio
import json
import shutil
import struct
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from urllib.parse import quote

HERE = Path(__file__).resolve().parent
sys.path[:0] = [str(HERE), str(HERE.parent / "sites")]
import serve  # noqa: E402
import survey  # noqa: E402


def boxes(data, start=0, end=None):
    end = len(data) if end is None else end
    while start + 8 <= end:
        size, kind = struct.unpack_from(">I4s", data, start)
        header = 8
        if size == 1:
            size, header = struct.unpack_from(">Q", data, start + 8)[0], 16
        size = size or end - start
        yield kind, start, start + header, start + size
        start += max(size, 8)


def find(data, path, start=0, end=None):
    for kind, _, inside, after in boxes(data, start, end):
        if kind == path[0]:
            if len(path) == 1:
                yield inside, after
            else:
                yield from find(data, path[1:], inside, after)


def fragments(data):
    """Time and place of each fragment of the pictures, and the codec; None: not a fragmented film of one track."""
    u32 = lambda at: struct.unpack_from(">I", data, at)[0]
    tracks = list(find(data, [b"moov", b"trak"]))
    if len(tracks) != 1 or not any(kind == b"moof" for kind, *_ in boxes(data)):
        return None
    at = next(find(data, [b"mdia", b"mdhd"], *tracks[0]))[0]
    scale = u32(at + (20 if data[at] else 12))
    at = data.find(b"avcC", *tracks[0])
    codec = "avc1." + data[at + 5:at + 8].hex() if at > 0 else None
    out = []
    for kind, start, inside, after in boxes(data):
        if kind == b"moof":
            at = next(find(data, [b"traf", b"tfdt"], inside, after))[0]
            when = struct.unpack_from(">Q" if data[at] else ">I", data, at + 4)[0] / scale
            out.append([when, start, after])
        elif kind == b"mdat" and out:
            out[-1][2] = after
    return out, codec


def playlist(name, parts, length):
    lines = ["#EXTM3U", "#EXT-X-VERSION:7", "#EXT-X-PLAYLIST-TYPE:VOD", "#EXT-X-TARGETDURATION:30",
             f'#EXT-X-MAP:URI="{name}",BYTERANGE="{parts[0][1]}@0"']
    for (when, start, end), after in zip(parts, [p[0] for p in parts[1:]] + [length]):
        lines += [f"#EXTINF:{after - when:.5f},", f"#EXT-X-BYTERANGE:{end - start}@{start}", name]
    return "\n".join(lines + ["#EXT-X-ENDLIST", ""])


def server(root, delay):
    class Handler(serve.Handler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            if not self.path.startswith("/seek.html"):
                time.sleep(delay / 1000)
            super().do_GET()

    class Server(ThreadingHTTPServer):
        def handle_error(self, *_):  # (A request that was left in the middle.)
            if not isinstance(sys.exception(), OSError):
                super().handle_error(*_)

    Handler.root = str(root)
    http = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=http.serve_forever, daemon=True).start()
    return http


async def measure(exe, address):
    profile = Path(tempfile.mkdtemp(prefix="lumen-seek-"))
    browser = survey.Lumen(exe, profile) if exe else survey.Chrome(None, profile)
    try:
        await browser.open(address)
        end = time.time() + 240
        while (r := await browser.ev("JSON.stringify(window.R)"))["state"] != "done":
            if time.time() > end:
                return {"error": f"stuck: {r}"}
            await asyncio.sleep(0.5)
        return r
    finally:
        await browser.close()
        shutil.rmtree(profile, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("films", nargs="*", type=Path, default=[HERE / "smoke" / "large.mp4"])
    ap.add_argument("--lumen", action="append", type=Path, default=[])
    ap.add_argument("--chrome", action="store_true")
    ap.add_argument("--ways", default="file,hls,mse")
    ap.add_argument("--play", action="store_true")
    ap.add_argument("--delay", type=float, default=20)
    args = ap.parse_args()
    serve.MIME.setdefault(".m3u8", "application/vnd.apple.mpegurl")
    browsers = [exe.resolve() for exe in args.lumen] + [None] * args.chrome
    faults = 0
    with tempfile.TemporaryDirectory(prefix="lumen-seek-") as root:
        root = Path(root)
        shutil.copy(HERE / "seek.html", root)
        http = server(root, args.delay)
        for film in args.films:
            name = f"film{film.suffix}"
            shutil.copy(film, root / name)
            found = fragments(film.read_bytes())
            ways = {"file": name}
            if found:
                parts, codec = found
                # (How long the last part is nobody says: as long as the one before.)
                length = parts[-1][0] + (parts[-1][0] - parts[-2][0] if len(parts) > 1 else 1)
                (root / "film.m3u8").write_text(playlist(name, parts, length))
                ways["hls"] = "film.m3u8"
                if codec:
                    mime = f'video/mp4; codecs="{codec}"'
                    ways["mse"] = f"{name}&mse={quote(mime)}"
            for way in args.ways.split(","):
                if way not in ways:
                    continue
                address = f"http://127.0.0.1:{http.server_port}/seek.html?src={ways[way]}" + "&play=1" * args.play
                for exe in browsers:
                    r = asyncio.run(measure(exe, address))
                    faults += "error" in r
                    what = r.get("error") or "  ".join(f"{k} {a:g}/{b:g}" for k, (a, b) in r["out"].items())
                    print(f"{film.name:<20} {way:<5} {exe.stem if exe else 'chromium':<14} {what}", flush=True)
    return faults


if __name__ == "__main__":
    sys.exit(main())
