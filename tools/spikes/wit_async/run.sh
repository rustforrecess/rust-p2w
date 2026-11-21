#!/usr/bin/env bash
# The wit-bindgen async spike (HOST_INTERFACE.md, "The wit-bindgen async
# spike"). Generates C bindings for wit/spike.wit, builds two components the
# way tools/componentize.sh does (clang -nostdlib, wasm-tools component new),
# and runs every export under wasmtime 50 (host/) and jco (jco/).
#
#   bash tools/spikes/wit_async/run.sh
#
# Requires: wit-bindgen (cargo install wit-bindgen-cli), clang+wasm-ld,
# wasm-tools, cargo; for the jco half, npx and Node 24+ (JSPI).
# Build output goes to target/spikes/wit_async/.
set -u
cd "$(dirname "$0")" || exit 1
HERE=$(pwd)
OUT=../../../target/spikes/wit_async
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

for t in wit-bindgen clang wasm-tools cargo; do
  command -v "$t" >/dev/null 2>&1 || { echo "SKIP: $t not found"; exit 0; }
done

rm -rf "$OUT/gen-async" "$OUT/gen-sync"
wit-bindgen c wit --out-dir "$OUT/gen-async" >/dev/null || exit 1
wit-bindgen c wit --sync import:p2w:spike/net#get --out-dir "$OUT/gen-sync" >/dev/null || exit 1

for v in sync async; do
  clang --target=wasm32 -nostdlib -Iinc -I"$OUT" -O2 -Wl,--no-entry \
    "guest_$v.c" "$OUT/gen-$v/hub.c" "$OUT/gen-$v/hub_component_type.o" libc_stub.c \
    -o "$OUT/core_$v.wasm" || { echo "FAIL: clang ($v)"; exit 1; }
  wasm-tools component new "$OUT/core_$v.wasm" -o "$OUT/comp_$v.wasm" || exit 1
  wasm-tools validate --features all "$OUT/comp_$v.wasm" || exit 1
done
echo "built: $OUT/comp_sync.wasm $OUT/comp_async.wasm"

echo "--- wasmtime 50 ---"
CARGO_BUILD_RUSTC_WRAPPER="" RUSTC_WRAPPER="" \
  cargo run -q --release --manifest-path host/Cargo.toml -- \
  "$OUT/comp_sync.wasm" "$OUT/comp_async.wasm" 2>&1 | grep -v '^ *[0-9]*: *0x' | grep -v '^$'

command -v npx >/dev/null 2>&1 || { echo "SKIP jco: npx not found"; exit 0; }
echo "--- jco (Node 24) ---"
mkdir -p "$OUT/jco"
cp jco/net.js jco/run.mjs jco/package.json "$OUT/jco/"
cd "$OUT/jco" || exit 1
for v in sync async; do
  npx --yes @bytecodealliance/jco transpile "../comp_$v.wasm" -o "out_$v" --name "hub_$v" \
    --map 'p2w:spike/net=../net.js' -q || { echo "FAIL: jco transpile ($v)"; exit 1; }
done
# One fresh instance per export: a trap leaves a jco instance unusable.
for e in run runBlocking; do npx --yes -p node@24 node run.mjs sync "$e"; done
for e in run runAsync runBlocking; do npx --yes -p node@24 node run.mjs async "$e"; done
