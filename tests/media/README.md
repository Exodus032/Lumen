# Media tests

All of them run headless and silent, with a profile of their own. They need a
release build of Lumen.

- `smoke.py --lumen EXE [--sites]`: what must play before a release, in a
  minute; the exit code counts the faults.
- `seek.py --lumen EXE [--lumen OLD] [--chrome] FILM.mp4 …`: what seeks in a film
  take, as a file, as HLS and through a `SourceBuffer`, and what shows while the
  position is dragged. Take a 1080p60 film with seconds between its keyframes.
- `serve.py` with `mse.html`, `mse-player.html`, `progressive.html`, `webm.html`,
  `audio.html`, `audio-element.html` and `eme.html`: pages to try by hand;
  `make-media.ps1` makes their films.
