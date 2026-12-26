#!/bin/bash
# hb.sh <old|new>: build hot_bench of 98a4b3a / of the clone's working tree.
E=C:/Users/lukab/brwoser-rebuild/target/agent-CssNew; S=$E/hb-$1; mkdir -p $S
if [ $1 = old ]; then [ -f $S/Cargo.toml ] || git -C ${E}-src archive ${2:-98a4b3a} | tar -x -C $S; else rsync -a --delete --exclude .git --exclude target ${E}-src/ $S/; fi
cp $E/hot_bench.rs $S/crates/shell/examples/hot_bench.rs
export CARGO_TARGET_DIR=$E/hbt-$1 CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none
cd $S && python $E/../agent-tools/lc.py build --release -p lumen-shell --example hot_bench > $E/hb-$1.log 2>&1; echo "exit $?"; grep -E "^error" -A6 $E/hb-$1.log | head -30
cp $CARGO_TARGET_DIR/release/examples/hot_bench.exe $E/hb-$1.exe
if [ -n "$TALLYB" ]; then sed -i 's/#\[cfg(feature_tally)\]//' $S/crates/shell/examples/hot_bench.rs; python $E/../agent-tools/lc.py build --release -p lumen-shell --example hot_bench > $E/hbt.log 2>&1; cp $CARGO_TARGET_DIR/release/examples/hot_bench.exe $E/hbtally-$1.exe; fi
