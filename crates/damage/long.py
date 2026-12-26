"""Long runs of the damaged-input checks, one check at a time on one thread.

    python crates/damage/long.py OUT [--from N] [--count N] [--seconds N]
                                     [--only TEXT] [--part K/N] [--crates NAME...]
                                     [--cargo COMMAND]

Reads the inputs FROM up to FROM+COUNT with every reader, at most SECONDS per
reader. OUT gets `progress.json` (start again with the same OUT to go on where
it stopped), `findings.txt` and a folder per crate with the inputs behind them; `table.txt`
is the result. CARGO_TARGET_DIR says where to build, as usual.
Several at a time: each with an OUT of its own and `--part 1/3`, `2/3`, `3/3`,
which divide the readers."""
import argparse
import json
import os
import re
import shutil
import subprocess
import time

CRATES = "common css html import layout media net page paint rtc script text".split()
LINE = re.compile(r"(\w+): (\d+) inputs in ([\d.]+) s, slowest (\d+) ms, most memory (\d+) KiB, (\d+) findings")
# Inputs between two notes of the progress.
STEP = 10_000

p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument("out")
p.add_argument("--from", dest="first", type=int, default=0)
p.add_argument("--count", type=int, default=100_000)
p.add_argument("--seconds", type=int, default=600)
p.add_argument("--only", default="")
p.add_argument("--part", default="1/1")
p.add_argument("--crates", nargs="+", default=CRATES)
p.add_argument("--cargo", default="cargo")
args = p.parse_args()

repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
out = os.path.abspath(args.out)
os.makedirs(out, exist_ok=True)
progress = os.path.join(out, "progress.json")
idle = getattr(subprocess, "IDLE_PRIORITY_CLASS", 0)
# The readers as fast as in the browser, with their own checks still on.
env = dict(os.environ, CARGO_PROFILE_DEV_OPT_LEVEL="2")


def build():
    """The test programs that have checks."""
    command = args.cargo.split() + ["test", "--no-run", "--lib", "--test", "damaged", "--message-format", "json"]
    for crate in args.crates:
        command += ["-p", f"lumen-{crate}"]
    built = subprocess.run(command, cwd=repo, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    if built.returncode:
        raise SystemExit("the build failed")
    found = []
    for line in built.stdout.splitlines():
        if not line.startswith("{"):
            continue
        note = json.loads(line)
        if note.get("reason") == "compiler-artifact" and note.get("executable") and note["profile"]["test"]:
            crate = os.path.dirname(note["manifest_path"])
            found.append((note["executable"], crate))
    return found


def checks(program, crate):
    listed = subprocess.run([program, "long::", "--ignored", "--list"], cwd=crate, stdout=subprocess.PIPE, text=True)
    names = [line.removesuffix(": test") for line in listed.stdout.splitlines() if line.endswith(": test")]
    return [n for n in names if args.only in n]


state = {}
if os.path.exists(progress):
    with open(progress, encoding="utf-8") as f:
        state = json.load(f)


def save():
    with open(progress + ".new", "w", encoding="utf-8") as f:
        json.dump(state, f, indent=1)
    os.replace(progress + ".new", progress)


def note(text):
    with open(os.path.join(out, "findings.txt"), "a", encoding="utf-8") as f:
        f.write(text + "\n\n")


def run(key, program, crate, check):
    s = state.setdefault(key, {"done": 0, "seconds": 0.0, "ms": 0, "kib": 0, "findings": 0, "ended": 0})
    # (Two crates have a check called `pages`.)
    folder = os.path.join(out, os.path.basename(crate))
    while s["done"] < args.count and s["seconds"] < args.seconds:
        first, count = args.first + s["done"], min(STEP, args.count - s["done"])
        left = max(1, int(args.seconds - s["seconds"]))
        own = dict(env, LUMEN_DAMAGE_FROM=str(first), LUMEN_DAMAGE_COUNT=str(count),
                   LUMEN_DAMAGE_SECONDS=str(left), LUMEN_DAMAGE_OUT=folder)
        began = time.time()
        r = subprocess.run([program, check, "--exact", "--ignored", "--nocapture", "--test-threads", "1"],
                           cwd=crate, env=own, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           text=True, encoding="utf-8", errors="replace", creationflags=idle)
        line = LINE.search(r.stdout)
        name = check.rsplit("::", 1)[1]
        if line:
            s["done"] += int(line[2])
            s["seconds"] += float(line[3])
            s["ms"], s["kib"] = max(s["ms"], int(line[4])), max(s["kib"], int(line[5]))
            s["findings"] += int(line[6])
        else:
            # The program itself ended: the input is what it read last.
            s["done"] += count
            s["seconds"] += time.time() - began
            s["ended"] += 1
            last = os.path.join(folder, f"{name}.now")
            if os.path.exists(last):
                shutil.copy(last, os.path.join(folder, f"{name}-ended-{first}.bin"))
        if r.returncode:
            note(f"=== {key}, inputs from {first}\n{r.stdout[-6000:]}")
        if "The rest was not run." in r.stdout:
            # An input without an end: go on after its batch.
            s["done"] += 256
            save()
            continue
        save()
        if line and int(line[2]) < count:
            # Out of time, or too many findings to go on.
            break
    print(f"{key}: {s}", flush=True)


part, parts = map(int, args.part.split("/"))
readers = sorted((os.path.basename(crate), check, program, crate)
                 for program, crate in build() for check in checks(program, crate))
for name, check, program, crate in readers[part - 1::parts]:
    run(f"{name} {check.rsplit('::', 1)[1]}", program, crate, check)

with open(os.path.join(out, "table.txt"), "w", encoding="utf-8") as f:
    f.write("reader | inputs | seconds | slowest ms | most KiB | findings | program ended\n")
    for key, s in state.items():
        f.write(f"{key} | {s['done']} | {s['seconds']:.0f} | {s['ms']} | {s['kib']} | {s['findings']} | {s['ended']}\n")
