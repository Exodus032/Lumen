#!/bin/bash
# cmpb.sh <filter> <runs> <turns> [exe...]: alternating, minimum of all.
E=C:/Users/lukab/brwoser-rebuild/target/agent-CssNew; H=C:/Users/lukab/brwoser-rebuild/target/sites/html
f=$1 r=$2 t=$3; shift 3; X=${*:-old new}
cd $E/tmp; for x in $X; do : > hb.$x.txt; done
for i in $(seq $t); do for x in $X; do $E/hb-$x.exe "$f" $r $H/github.L.html $H/bbc-news.L.html $H/wikipedia-rust.L.html $H/amazon.L.html >> hb.$x.txt 2>/dev/null; done; done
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
