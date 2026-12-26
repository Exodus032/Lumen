#!/bin/bash
# cmpb.sh <filter> <runs> <turns> [old new...]: the builds of hb.sh in turn,
# the smallest of all runs side by side. PAGES: saved pages for the tasks that
# need one (SITES: where they are, target/sites/html).
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
E=${PERF_DIR:-$ROOT/target/perf}; mkdir -p "$E/tmp"
H=${SITES:-$ROOT/target/sites/html}
f=$1 r=$2 t=$3; shift 3; X=${*:-old new}
cd $E/tmp; for x in $X; do : > hb.$x.txt; done
for i in $(seq $t); do for x in $X; do $E/hb-$x.exe "$f" $r ${PAGES:-$H/github.L.html $H/bbc-news.L.html $H/wikipedia-rust.L.html} >> hb.$x.txt 2>/dev/null; done; done
python - $X <<'P'
import sys,re
D={}
for x in sys.argv[1:]:
    d=D[x]={}
    for l in open(f'hb.{x}.txt'):
        if l.startswith('sizes'): d['~']=l.strip(); continue
        m=re.match(r'(.*?)\s+([\d.]+) Mc',l)
        if m: d[m[1]]=min(d.get(m[1],1e9),float(m[2]))
X=sys.argv[1:]
for k in D[X[0]]:
    if k=='~': [print(x,D[x][k]) for x in X]; continue
    b=D[X[0]][k]; print(f'{k:36}',' '.join(f"{D[x].get(k,0):9.2f} {100*(D[x].get(k,0)/b-1):+6.1f}%" for x in X))
P
