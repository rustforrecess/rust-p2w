#!/usr/bin/env bash
# Build a p2w program for the ESP32-S3 (Seeed XIAO ESP32S3), and optionally
# flash it and open its console:
#
#   tools/esp32s3_build.sh program.py            # build target/esp32s3/<name>.bin
#   tools/esp32s3_build.sh program.py --flash    # ...then flash over USB and monitor
#
# The program's LLVM IR (the same the host run-oracle checks) is compiled by
# Espressif's clang for Xtensa, its `main` renamed to `p2w_program_main`, and
# linked by the board crate (device/esp32s3: esp-hal + the p2w runtime), whose
# entry point starts the chip, runs the program, then the every() scheduler.
# The console is the XIAO's own USB-C port (the chip's USB serial device).
#
# Needs Espressif's toolchain, with its full LLVM for clang:
#   cargo install espup espflash --locked
#   espup install --targets esp32s3 --extended-llvm
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 1
SRC="${1:-}"
[ -n "$SRC" ] && [ -f "$SRC" ] || { echo "usage: tools/esp32s3_build.sh program.py [--flash]"; exit 2; }
NAME="$(basename "$SRC" .py)"
OUT="$ROOT/target/esp32s3"
mkdir -p "$OUT"

ESP="$HOME/.rustup/toolchains/esp"
EC="$ESP/xtensa-esp32-elf-clang/esp-clang/bin"
if [ ! -x "$EC/clang.exe" ] && [ ! -x "$EC/clang" ]; then
  echo "SKIP: Espressif's clang not found in $EC"
  echo "      (espup install --targets esp32s3 --extended-llvm)"; exit 0; fi
command -v espflash >/dev/null 2>&1 || { echo "SKIP: espflash not installed (cargo install espflash --locked)"; exit 0; }
export RUSTC_WRAPPER='' CARGO_BUILD_RUSTC_WRAPPER=''

echo "compiling $SRC for the ESP32-S3…"
cargo run -q --example emit_ll < "$SRC" > "$OUT/$NAME.ll" 2>"$OUT/$NAME.err" || {
  echo "FAIL: compile"; cat "$OUT/$NAME.err"; exit 1; }
"$EC/clang" --target=xtensa-esp-elf -mcpu=esp32s3 -Wno-override-module -O2 \
  -c "$OUT/$NAME.ll" -o "$OUT/$NAME.raw.o" 2>"$OUT/$NAME.err" || {
  echo "FAIL: Xtensa compile"; cat "$OUT/$NAME.err"; exit 1; }
# The board crate's esp-hal entry point is the image's `main`.
"$EC/llvm-objcopy" --redefine-sym main=p2w_program_main "$OUT/$NAME.raw.o" "$OUT/$NAME.o"

echo "linking with the board layer (device/esp32s3)…"
( cd device/esp32s3 && PATH="$EC:$ESP/xtensa-esp-elf/bin:$PATH" \
    P2W_PROGRAM_OBJ="$OUT/$NAME.o" cargo build --release ) >"$OUT/$NAME.err" 2>&1 || {
  echo "FAIL: link"; grep -E "error|undefined" "$OUT/$NAME.err" | head -20; exit 1; }
TGTDIR=$(cd device/esp32s3 && cargo metadata --no-deps --format-version 1 2>/dev/null \
  | grep -o '"target_directory":"[^"]*"' | head -1 | sed 's/.*"target_directory":"//;s/"$//')
ELF="$TGTDIR/xtensa-esp32s3-none-elf/release/p2w-esp32s3"
cp "$ELF" "$OUT/$NAME.elf"
espflash save-image --chip esp32s3 "$OUT/$NAME.elf" "$OUT/$NAME.bin" >/dev/null 2>"$OUT/$NAME.err" || {
  echo "FAIL: image"; cat "$OUT/$NAME.err"; exit 1; }
echo "OK [$NAME]: $(wc -c < "$OUT/$NAME.bin") B flash image -> target/esp32s3/$NAME.bin"

if [ "${2:-}" = "--flash" ]; then
  espflash flash --chip esp32s3 --monitor "$OUT/$NAME.elf"
fi
