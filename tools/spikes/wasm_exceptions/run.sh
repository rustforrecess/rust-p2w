#!/usr/bin/env bash
# The Wasm exceptions spike (docs/EXCEPTIONS.md, "The Wasm exceptions
# spike"). Assembles errors.wat and runs it under wasmtime (host/), then in
# each browser given as NAME=EXE (chrome, firefox, webkit).
#
#   bash tools/spikes/wasm_exceptions/run.sh "chrome=C:/Program Files/Google/Chrome/Application/chrome.exe"
#
# For a phone or tablet, run `node browsers.mjs ../../../target/spikes/wasm_exceptions`
# and open port 8123 of this machine on the device.
#
# Requires: wasm-tools, cargo; for browsers, Node 22+. The first build of
# wasmtime takes several minutes.
set -eu
cd "$(dirname "$0")"
OUT=../../../target/spikes/wasm_exceptions
mkdir -p "$OUT"
wasm-tools parse errors.wat -o "$OUT/errors.wasm"
wasm-tools validate --features all "$OUT/errors.wasm"
echo "--- wasmtime"
CARGO_BUILD_RUSTC_WRAPPER="" RUSTC_WRAPPER="" \
  cargo run -q --release --manifest-path host/Cargo.toml -- "$OUT/errors.wasm"
[ $# -eq 0 ] || node browsers.mjs "$OUT" "$@"
