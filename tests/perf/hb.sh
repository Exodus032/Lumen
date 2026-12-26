#!/bin/bash
# hb.sh <old|new> [revision]: builds hot_bench and layout_bench of a revision
# (`old`) or of the working tree (`new`) to $PERF_DIR/{hb,lb}-<old|new>.exe.
# PERF_DIR: where builds and results go (target/perf). CARGO: the command.
HERE=$(cd "$(dirname "$0")" && pwd); ROOT=$(cd "$HERE/../.." && pwd)
E=${PERF_DIR:-$ROOT/target/perf}; mkdir -p "$E/tmp"
S=$E/src-$1; mkdir -p "$S"
if [ "$1" = old ]; then
  rm -rf "$S"; mkdir -p "$S"; git -C "$ROOT" archive "${2:?which revision}" | tar -x -C "$S"
else rsync -a --delete --exclude .git --exclude target "$ROOT/" "$S/"; fi
cp "$HERE/hot_bench.rs" "$S/crates/shell/examples/"
export CARGO_TARGET_DIR=$E/build-$1 CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
export CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_RELEASE_STRIP=none
cd "$S" && ${CARGO:-cargo} build --release -p lumen-shell --example hot_bench --example layout_bench > "$E/hb-$1.log" 2>&1
echo "exit $?"; grep -E "^error" -A6 "$E/hb-$1.log" | head -30
cp "$CARGO_TARGET_DIR/release/examples/hot_bench.exe" "$E/hb-$1.exe"
cp "$CARGO_TARGET_DIR/release/examples/layout_bench.exe" "$E/lb-$1.exe"
