#!/bin/bash
# cnt.sh <page> <tasks...>: instructions of the current build against the old one.
E=C:/Users/lukab/brwoser-rebuild/target/agent-CssNew; cd $E/tmp; p=$1; shift
for w in "$@"; do [ -f so.$p.$w.txt ] || { STEPS=xo.$p timeout 900 $E/hb-old.exe $w 1 $p >/dev/null; mv xo.$p.$w*.txt so.$p.$w.txt; }
STEPS=xn.$p timeout 900 $E/hb-new.exe $w 1 $p > /dev/null; mv xn.$p.$w*.txt sn.$p.$w.txt; echo "== $w"; python $E/stepdif.py $E/hb-old.exe so.$p.$w.txt $E/hb-new.exe sn.$p.$w.txt ${N:-14} | cut -c1-140; done
