#!/bin/bash
# cnt.sh <page> <tasks...>: instructions by function, new build against old
# (exact and the same on a busy computer; slow, so take a small page).
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
E=${PERF_DIR:-$ROOT/target/perf}; mkdir -p "$E/tmp"
cd $E/tmp; p=$1; shift
for w in "$@"; do [ -f so.$p.$w.txt ] || { STEPS=xo.$p timeout 900 $E/hb-old.exe $w 1 $p >/dev/null; mv xo.$p.$w*.txt so.$p.$w.txt; }
STEPS=xn.$p timeout 900 $E/hb-new.exe $w 1 $p > /dev/null; mv xn.$p.$w*.txt sn.$p.$w.txt; echo "== $w"; python "$HERE/stepdif.py" $E/hb-old.exe so.$p.$w.txt $E/hb-new.exe sn.$p.$w.txt ${N:-14} | cut -c1-140; done
