#!/bin/bash
# edits.sh <edits> <pages...>: random edits of saved pages with layout_bench of
# the new build: how many were patched, what they cost, and that each gave
# exactly the tree of a full layout ("wrong 0").
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
E=${PERF_DIR:-$ROOT/target/perf}; mkdir -p "$E/tmp"
H=${SITES:-$ROOT/target/sites/html}; n=$1; shift
for p in "$@"; do
  "$E/lb-new.exe" "$H/$p.L.html" 3 "$n" > "$E/tmp/lb.$p" 2>&1
  echo "$p $(grep -a '^fragments' "$E/tmp/lb.$p") | $(grep -a '^edits\|panicked' "$E/tmp/lb.$p")"
  grep -a MISMATCH "$E/tmp/lb.$p" | head -3 | cut -c1-250
done
