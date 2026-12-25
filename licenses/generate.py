"""Collects the licences of the third-party parts of Lumen.

    python licenses/generate.py            write the files below
    python licenses/generate.py --check    only say whether they are current

Offline: the crates' own files come from the cargo registry and `third_party/`,
what they lack and what is no crate from `parts.toml` and `texts/`.

Writes
  licenses/licenses.z          zlib; built into the browser (about:credits)
  licenses/packages.txt        every package of Cargo.lock and its use
  THIRD-PARTY-LICENSES.txt     the same as licenses.z for people

A licence that is not on the PERMISSIVE list stops the run unless parts.toml
accepts it for that part. Needs Python 3.11 or later and nothing else.
"""

import json
import os
import re
import subprocess
import sys
import tomllib
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
TARGETS = ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc")
PERMISSIVE = {
    "0BSD", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-2-Clause", "BSD-3-Clause",
    "CC0-1.0", "CDLA-Permissive-2.0", "ISC", "MIT", "Unicode-3.0", "Unlicense", "Zlib",
}
# Standard texts, by the file in texts/standard that holds them.
TITLES = {
    "0BSD": "BSD Zero Clause License", "Apache-2.0": "Apache License 2.0",
    "BSD-2-Clause": "BSD 2-Clause License", "BSD-3-Clause": "BSD 3-Clause License",
    "CC0-1.0": "Creative Commons Zero 1.0",
    "CDLA-Permissive-2.0": "Community Data License Agreement, Permissive 2.0",
    "ISC": "ISC License", "MIT": "MIT License", "MPL-2.0": "Mozilla Public License 2.0",
    "Unicode-3.0": "Unicode License V3", "Unlicense": "The Unlicense", "Zlib": "zlib License",
}
# Names for texts that hold more or other words than the standard one, by their phrases.
KNOWN = [
    (["apache license version 2 0 january 2004"], "Apache-2.0"),
    (["mozilla public license version 2 0"], "MPL-2.0"),
    (["unicode license v3"], "Unicode-3.0"),
    (["redistribution and use in source and binary forms", "neither the name"], "BSD-3-Clause"),
    (["redistribution and use in source and binary forms"], "BSD-2-Clause"),
    (["permission is hereby granted free of charge"], "MIT"),
    (["permission to use copy modify and or distribute this software for any purpose"], "ISC"),
]
LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|copyright|notices?|unlicen[cs]e)([-._].*)?$", re.I)
CODE = {".rs", ".c", ".h", ".s", ".asm", ".py", ".js", ".json", ".toml", ".hbs"}
# Folders of a crate that are not compiled into anything.
UNUSED_DIRS = {"tests", "test", "benches", "examples", "fuzz", "docs", "target", ".git", ".github"}
NOTICE = re.compile(r"(copyright\s*(\(c\)|©|&copy;|by\b|[12]\d{3}|\w)|^(\(c\)|©))", re.I)
PROSE = re.compile(
    r"copyright (notice|holder|owner|law|licen[cs]e|and|or|statement|interest|file|ownership|act|in|to|treaty)\b"
    r"|see the copyright|copyright (\[|\{|<)|^\(c\) (you|under|any|all|the|to|for|in|a) ", re.I)


def fail(message):
    sys.exit(f"licenses: {message}")


def cargo(*args):
    done = subprocess.run(["cargo", *args, "--offline", "--locked"], cwd=ROOT, capture_output=True)
    if done.returncode:
        fail(done.stderr.decode(errors="replace"))
    return done.stdout.decode("utf-8")


def tree(edges):
    """(name, version) of the packages of the browser on Windows."""
    found = set()
    for target in TARGETS:
        out = cargo("tree", "-p", "lumen-shell", "-e", edges, "--target", target,
                    "--prefix", "none", "--no-dedupe", "-f", "{p}")
        for line in filter(None, map(str.strip, out.splitlines())):
            name, version = line.split()[:2]
            found.add((name, version.removeprefix("v")))
    return found


def read(path):
    text = path.read_bytes().decode("utf-8", errors="replace").replace("\r\n", "\n")
    return "\n".join(line.rstrip() for line in text.expandtabs(8).split("\n")).strip("\n") + "\n"


def words(text):
    """What two copies of a text have in common: letters and digits."""
    return re.sub(r"[^0-9a-z]+", " ", text.lower()).strip()


def clean(line):
    """A copyright line without the comment around it."""
    line = re.sub(r"\s+", " ", line.strip().strip("/*#;!|-= ").strip()).replace("&copy;", "©")
    return re.sub(r"[. ]+See the( COPYRIGHT)?$", "", line)


def notices(text):
    """The copyright lines of a text."""
    out = []
    for line in text.split("\n"):
        line = clean(line)
        if len(line) < 200 and NOTICE.match(line) and not PROSE.search(line):
            if re.search(r"[12]\d{3}|\(c\)|©|\bby\b|developers|authors|foundation|contributors", line, re.I):
                out.append(line)
    return out


class Texts:
    """The licence texts, each kept once."""

    def __init__(self):
        self.standard = {}
        for path in sorted((HERE / "texts" / "standard").glob("*.txt")):
            self.standard[path.stem] = (words(read(path)), read(path))
        self.texts = []  # (title, text)
        self.index = {}

    def add(self, title, text):
        key = words(text)
        if key not in self.index:
            self.index[key] = len(self.texts)
            self.texts.append((title, text))
        return self.index[key]

    def use(self, name):
        if name not in self.standard:
            fail(f"no text for {name}")
        return self.add(TITLES[name], self.standard[name][1])

    def file(self, part, name, text):
        """The texts a licence file consists of, and its copyright lines."""
        whole = words(text)
        for key, (body, _) in self.standard.items():
            at = whole.find(body)
            if at < 0:
                continue
            # Nothing but a title, copyright lines and Apache's appendix may
            # stand around the standard text.
            before, after = whole[:at], whole[at + len(body):].strip()
            if key == "Apache-2.0":
                after = re.sub(r"^(end of terms and conditions)?\s*(appendix how to apply.{0,1700}? limitations under the license)?$", "", after)
            lines = notices(text)
            for line in lines:
                before = before.replace(words(line), " ", 1)
            before = re.sub(
                r"\b(the|mit|bsd|isc|zlib|0bsd|apache|unicode|mozilla|public|v3|license|licence|version|2 clause|3 clause"
                r"|zero clause|new|simplified|clause|all|rights|reserved|2|0|3|terms|as|follows|copyright|and|permission|notice)\b", " ", before)
            if not before.split() and not after:
                return [self.use(key)], lines
        known = next((TITLES[key] for marks, key in KNOWN if whole and all(m in whole for m in marks)), None)
        if len(whole) > 2500 and known not in (TITLES["Apache-2.0"], TITLES["MPL-2.0"]):
            known = None  # several licences in one file
        title = f"{known}, copy of {part}" if known else f"{part}: {name}"
        return [self.add(title, text)], notices(text)


def spdx(part, expression, accepted):
    """Stops for a licence nobody accepted; returns the ones to give."""
    expression = expression.replace("/", " OR ")
    def ok(name):
        return name in PERMISSIVE or name in accepted
    for group in re.split(r"\s+AND\s+", expression):
        if not any(ok(name.strip()) for name in re.split(r"\s+OR\s+", group.strip("() "))):
            fail(f"{part}: '{expression}' is not a licence Lumen may ship without a decision "
                 "(see [accept] in licenses/parts.toml)")
    return expression


def crate_files(folder):
    """The licence files and the first lines' copyrights of a crate."""
    files, lines = [], []
    for at, dirs, names in os.walk(folder):
        dirs[:] = sorted(d for d in dirs if d not in UNUSED_DIRS)
        for name in sorted(names):
            path = Path(at, name)
            if path.suffix.lower() in CODE:
                if path.suffix != ".json" and path.suffix != ".toml":
                    with path.open(encoding="utf-8", errors="replace") as f:
                        lines += notices("".join(line for line, _ in zip(f, range(40))))
            elif LICENSE_FILE.match(name):
                files.append(path)
    return files, lines


def unique(lines):
    seen, out = set(), []
    for line in lines:
        key = words(re.sub(r"all rights reserved", "", line, flags=re.I))
        if key not in seen:
            seen.add(key)
            out.append(line)
    return out


def collect():
    config = tomllib.loads((HERE / "parts.toml").read_text("utf-8"))
    meta = json.loads(cargo("metadata", "--format-version", "1"))
    packages = {(p["name"], p["version"]): p for p in meta["packages"]}
    lock = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))["package"]
    used, linked = tree("normal,build"), tree("normal,no-proc-macro")

    texts, parts, table = Texts(), [], []
    for entry in sorted(lock, key=lambda p: (p["name"], p["version"])):
        key = (entry["name"], entry["version"])
        package = packages.get(key)
        if package and package["id"] in meta["workspace_members"]:
            continue
        use = "linked" if key in linked else "build" if key in used else "unused"
        table.append(f"{key[0]} {key[1]} {use}")
        if use == "unused":
            continue
        if not package["license"]:
            fail(f"{key[0]} {key[1]} names no licence")
        extra = config["crate"].get(key[0], {})
        expression = spdx(key[0], package["license"], config["accept"].get(key[0], []))
        folder = Path(package["manifest_path"]).parent
        files, lines = crate_files(folder)
        numbers, own = [], []
        for path in files:
            name = path.relative_to(folder).as_posix()
            if name in extra.get("skip", []):
                continue
            text = read(path)
            if len(text) < 80:  # "MIT OR Apache-2.0"
                continue
            found, copyright = texts.file(key[0], name, text)
            numbers += found
            own += copyright
        for name in extra.get("texts", []):
            found, copyright = texts.file(key[0], "licence", read(HERE / "texts" / name))
            numbers += found
            own += copyright
        if not numbers:
            fail(f"{key[0]} {key[1]} ({expression}) has no licence file: add its text to licenses/texts "
                 f"and to [crate.{key[0]}] in licenses/parts.toml")
        # A crate that ships one text of several licences it is under.
        for name in extra.get("standard", []):
            numbers.append(texts.use(name))
        lines = unique(own if extra.get("files_only") else own + lines)
        if not lines:
            lines = [f"By {re.sub(r' *<[^>]*>', '', a)}" for a in package["authors"]]
        home = package["repository"] or package["homepage"] or ""
        parts.append({
            "name": key[0], "version": key[1], "license": expression, "use": use,
            "url": home if home.startswith("https://") else f"https://crates.io/crates/{key[0]}",
            "source": f"https://crates.io/crates/{key[0]}/{key[1]}",
            "note": extra.get("note", ""), "copyright": lines, "texts": sorted(set(numbers)),
        })
    stale = [n for n in config["crate"] if n not in {p["name"] for p in parts}]
    if stale:
        fail(f"parts.toml describes crates that are not used: {', '.join(stale)}")

    for part in config["part"]:
        expression = spdx(part["name"], part["license"], part.get("accept", []))
        for path in part.get("files", []):
            if not any(ROOT.glob(path)):
                fail(f"{part['name']}: {path} is gone, remove the part or correct parts.toml")
        numbers, lines = [], list(part.get("copyright", []))
        for name in part.get("texts", []):
            found, copyright = texts.file(part["name"], "licence", read(HERE / "texts" / name))
            numbers += found
            lines += copyright
        numbers += [texts.use(name) for name in part.get("standard", [])]
        for pattern in part.get("notices", []):
            for path in sorted(ROOT.glob(pattern)):
                lines += notices("\n".join(read(path).split("\n")[:40]))
        if not numbers or not lines:
            fail(f"{part['name']} needs a text and a copyright line")
        parts.append({
            "name": part["name"], "version": part.get("version", ""), "license": expression,
            "use": "linked", "url": part["url"], "source": part.get("source", ""),
            "note": part.get("note", ""), "copyright": unique(lines), "texts": sorted(set(numbers)),
        })
    silent = [f"{p['name']} {p['version']}" for p in parts if not p["copyright"]]
    if silent:
        print("no copyright line in the files of:", ", ".join(silent))
    parts.sort(key=lambda p: (p["use"] != "linked", p["name"].lower(), p["version"]))
    order = []
    for part in parts:
        order += [n for n in part["texts"] if n not in order]
    renumber = {old: new for new, old in enumerate(order)}
    for part in parts:
        part["texts"] = sorted(renumber[n] for n in part["texts"])
    return parts, [texts.texts[n] for n in order], table


def resource(parts, texts):
    """The lines `credits.rs` reads: a letter, a tab, fields between tabs."""
    out = []
    for p in parts:
        letter = "P" if p["use"] == "linked" else "B"
        out.append("\t".join([letter, p["name"], p["version"], p["license"], p["url"]]))
        if p["note"]:
            out.append("N\t" + p["note"])
        out += ["C\t" + line for line in p["copyright"]]
        out.append("T\t" + " ".join(map(str, p["texts"])))
    for title, text in texts:
        out.append("X\t" + title)
        out += ["\t" + line for line in text.rstrip("\n").split("\n")]
    return "\n".join(out) + "\n"


def document(parts, texts):
    rule = "=" * 78
    out = [
        "Third-party software in Lumen", "",
        "Lumen itself is licensed under MIT OR Apache-2.0 (LICENSE-MIT, LICENSE-APACHE).",
        "It contains the parts below. The number after each names its licence text,",
        "which follows the list. In Lumen, about:credits shows the same.",
        "Made by licenses/generate.py; do not edit.",
    ]
    for use, title in (("linked", "Parts of the browser"), ("build", "Used to build the browser")):
        out += ["", rule, title, rule]
        for p in (p for p in parts if p["use"] == use):
            out += ["", f"{p['name']} {p['version']}".rstrip(), f"  {p['license']}", f"  {p['url']}"]
            if p["note"]:
                out.append(f"  {p['note']}")
            out += [f"  {line}" for line in p["copyright"]]
            out.append("  Texts: " + ", ".join(f"[{n + 1}] {texts[n][0]}" for n in p["texts"]))
    out += ["", rule, "Licence texts", rule]
    for n, (title, text) in enumerate(texts):
        out += ["", "-" * 78, f"[{n + 1}] {title}", "-" * 78, "", text.rstrip("\n")]
    return "\n".join(out) + "\n"


def main():
    check = sys.argv[1:] == ["--check"]
    if sys.argv[1:] and not check:
        fail(__doc__)
    parts, texts, table = collect()
    plain = resource(parts, texts).encode()
    packed = HERE / "licenses.z"
    current = packed.exists() and zlib.decompress(packed.read_bytes()) == plain
    files = {
        HERE / "packages.txt": "\n".join(table) + "\n",
        ROOT / "THIRD-PARTY-LICENSES.txt": document(parts, texts),
    }
    old = [p for p, text in files.items() if not p.exists() or read_exact(p) != text]
    if check:
        if old or not current:
            fail("out of date, run: python licenses/generate.py")
    else:
        for path in old:
            path.write_text(files[path], encoding="utf-8", newline="\n")
        if not current:  # (Other zlib versions pack the same text differently.)
            packed.write_bytes(zlib.compress(plain, 9))
    print(f"{sum(p['use'] == 'linked' for p in parts)} parts, {sum(p['use'] == 'build' for p in parts)} "
          f"build tools, {len(texts)} texts, {len(plain)} bytes, {packed.stat().st_size} packed")


def read_exact(path):
    return path.read_bytes().decode("utf-8").replace("\r\n", "\n")


if __name__ == "__main__":
    main()
