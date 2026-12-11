#!/usr/bin/env bash
# Cross-compile a p2w program to an RP2350 (Cortex-M33) board image: the
# Raspberry Pi Pico 2 by default, or another RP2350 board by name:
#
#   P2W_BOARD=xiao-rp2350 tools/pico_build.sh
#
# Boards share device/boot.c (UART0 on GPIO0/GPIO1, the 12 MHz crystal) and
# the section layout (device/rp2350_sections.ld); each has its own memory map
# (device/<board>.ld; the Pico 2's is rp2350.ld).
#
# Proves the native backend targets the real board's CPU: it emits the same LLVM
# IR the host run-oracle uses, compiles it for `thumbv8m.main-none-eabi`, builds
# the p2w-rt runtime for the same target, and links them with the bare-metal glue
# (device/boot.c + device/rp2350.ld) into a complete Cortex-M33 ELF — then reports
# the flash footprint.
#
# This VERIFIES the toolchain path end to end (compile + link). Turning an ELF
# into a flashable .uf2 is a separate `picotool uf2 convert` step; see
# PICO_BACKEND.md for that and for what has been confirmed on a real board.
#
# Requires: clang + lld (LLVM) and the Rust target thumbv8m.main-none-eabi
# (`rustup target add thumbv8m.main-none-eabi`). Skips cleanly if absent, unless
# P2W_PICO_REQUIRED is set, as it is in CI: there a skip would be a silent pass.
set -u

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT" || exit 1
BOARD="${P2W_BOARD:-pico2}"
case "$BOARD" in
  pico2) LDS="device/rp2350.ld" ;;
  xiao-rp2350) LDS="device/xiao-rp2350.ld" ;;
  *) echo "FAIL: unknown board '$BOARD' (pico2, xiao-rp2350)"; exit 1 ;;
esac
OUT="$ROOT/target/pico/$BOARD"
mkdir -p "$OUT"
TARGET="thumbv8m.main-none-eabi"
CPU="-mcpu=cortex-m33 -mfloat-abi=soft"

skip() { echo "SKIP: $1"; [ -z "${P2W_PICO_REQUIRED:-}" ]; exit $?; }

if ! command -v clang >/dev/null 2>&1 || ! command -v ld.lld >/dev/null 2>&1; then
  skip "needs clang + ld.lld (LLVM)."; fi
if ! rustc --print target-list 2>/dev/null | grep -qx "$TARGET" \
   || ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  skip "Rust target $TARGET not installed (rustup target add $TARGET)."; fi

# Resolve the (possibly custom) cargo target directory.
TGTDIR=$(cargo metadata --no-deps --format-version 1 --manifest-path runtime/Cargo.toml 2>/dev/null \
  | grep -o '"target_directory":"[^"]*"' | head -1 | sed 's/.*"target_directory":"//;s/"$//')
[ -n "$TGTDIR" ] || TGTDIR="$ROOT/target"

echo "building p2w-rt for $TARGET…"
cargo rustc --manifest-path runtime/Cargo.toml --release --target "$TARGET" \
  --crate-type staticlib -- -C panic=abort >/dev/null 2>"$OUT/rt.err" || {
  echo "FAIL: runtime build"; cat "$OUT/rt.err"; exit 1; }
RT="$TGTDIR/$TARGET/release/libp2w_rt.a"
[ -f "$RT" ] || { echo "FAIL: runtime staticlib not found at $RT"; exit 1; }

echo "compiling bare-metal glue (device/boot.c)…"
clang --target="$TARGET" $CPU -ffreestanding -Os -c device/boot.c -o "$OUT/boot.o" \
  2>"$OUT/boot.err" || { echo "FAIL: boot.c"; cat "$OUT/boot.err"; exit 1; }

build() { # name  source
  local name="$1" src="$2"
  printf '%b' "$src" | cargo run -q --example emit_ll > "$OUT/$name.ll" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: IR emit"; cat "$OUT/$name.err"; return 1; }
  clang --target="$TARGET" $CPU -Wno-override-module -O2 -c "$OUT/$name.ll" -o "$OUT/$name.o" \
    2>"$OUT/$name.err" || { echo "FAIL [$name]: cross-compile"; cat "$OUT/$name.err"; return 1; }
  ld.lld -L device -T "$LDS" --gc-sections "$OUT/$name.o" "$OUT/boot.o" "$RT" \
    -o "$OUT/$name.elf" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: link"; cat "$OUT/$name.err"; return 1; }
  # --gc-sections drops the whole program if boot.c stops calling main, and the
  # link still succeeds, so a passing link alone proves nothing.
  llvm-nm "$OUT/$name.elf" 2>/dev/null | grep -q ' T main$' || {
    echo "FAIL [$name]: image has no main; boot.c isn't calling the program"; return 1; }
  # True flash image (code + initialised data), excluding the NOBITS arena.
  llvm-objcopy -O binary -j .vectors -j .ARM.exidx -j .text -j .data \
    "$OUT/$name.elf" "$OUT/$name.bin" 2>/dev/null
  local code; code=$(llvm-size "$OUT/$name.elf" 2>/dev/null | awk 'NR==2{print $1+$2}')
  local img; img=$(wc -c < "$OUT/$name.bin" 2>/dev/null)
  echo "OK [$name]: $BOARD Cortex-M33 ELF — ${code} B code+data, ${img} B flash image"
}

fails=0
build typed_mul   'def sq(n: int) -> int:\n    return n * n\nprint(sq(7))\n'       || fails=$((fails+1))
build loop_sum    'def s(n: int) -> int:\n    t: int = 0\n    i: int = 0\n    while i < n:\n        t = t + i\n        i = i + 1\n    return t\nprint(s(10))\n' || fails=$((fails+1))
build comp_packed 'xs: list[int] = [1, 2, 3]\nys: list[int] = [x * x for x in xs]\nprint(ys)\n' || fails=$((fails+1))
# input() and the temperature sensor: answers each line with the die temperature.
build board_demo  'print("ready")\nwhile True:\n    name: str = input("name? ")\n    t: float = read_temperature()\n    print(name + " " + str(t))\n' || fails=$((fails+1))
# import random needs p2w_host_seed from boot.c; waits for a line, then rolls.
build dice        'import random
while True:
    name: str = input("roll? ")
    print(random.randint(1, 1000000))
' || fails=$((fails+1))
# The robot module links against boot.c's stand-ins (docs/ROBOT.md).
build robot      'import robot\nrobot.set_motor(50, -50)\nprint(robot.distance(0))\nprint(robot.tilt() >= robot.Tilt.FLIPPED)\nprint(robot.tilt_state() == robot.Tilt.FLIPPED)\nrobot.stop()\n' || fails=$((fails+1))
# every() on the board: two timers, 100 ms and 250 ms, run by the scheduler.
build ticks      'from units import ms\ndef fast():\n    print("fast")\ndef slow():\n    print("slow")\nprint("start")\nevery(ms(100), fast)\nevery(ms(250), slow)\n' || fails=$((fails+1))
# Subscriptions: the scheduler classifies tilt every 10 ms; a change of state
# runs the on_tilt handlers.
build robot_events 'import robot\ndef tilt_changed():\n    if robot.tilt_state() == robot.Tilt.FLIPPED:\n        print("help!")\ndef tag_changed():\n    if robot.tag_state() == robot.Tag.TAGGED:\n        print("frozen")\ndef setup():\n    robot.on_tag(tag_changed)\nrobot.on_tilt(tilt_changed)\nsetup()\nprint("waiting")\n' || fails=$((fails+1))
# Trig on the board: odometry and the bearing to a target (libm sin/cos/atan2/hypot).
build heading    'from math import sin, cos, atan2, hypot, radians, degrees\nh = radians(90)\nprint(round(100 * cos(h), 6), round(100 * sin(h), 6))\nprint(round(degrees(atan2(300, 400)), 3), hypot(400, 300))\n' || fails=$((fails+1))
# Prints forever, so a serial port opened at any moment sees output.
build uart_count  'i: int = 0\nwhile True:\n    print(i)\n    i = i + 1\n' || fails=$((fails+1))

echo "---"
if [ "$fails" -eq 0 ]; then
  echo "all $BOARD cross-builds linked"
else
  echo "$fails build(s) FAILED"; exit 1
fi
