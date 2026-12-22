#!/usr/bin/env bash
# Host run-oracle for the native (Pico) backend.
#
# Compiles each Python case to LLVM IR, runs it through the REAL LLVM toolchain
# (clang), links it against the actual p2w-rt runtime, executes it on this host,
# and diffs the output against the expected string. This works because our value
# model is i32 *offsets* into a static arena (not machine pointers), so the
# emitted IR + runtime are host-portable — no board or QEMU needed.
#
# Requires: clang (LLVM) + cargo + git-bash. Skips cleanly if clang is absent.
# Usage: tools/native_run.sh   (run from the rust-p2w crate root)
#
# P2W_UNWIND=1 makes every function check for an error and pass it on
# (src/unwind.rs); every case must behave just the same. P2W_INJECT=1 also runs
# each program again and again inside one `try`, making a different call fail
# each time: whatever fails, nothing may be leaked or released twice.
# ONLY='global|print' runs just the cases whose names match.
set -u
cd "$(dirname "$0")/.." || exit 1

if ! command -v clang >/dev/null 2>&1; then
  echo "SKIP: clang not found — the native run-oracle needs the LLVM toolchain."
  exit 0
fi
export RUSTC_WRAPPER=''

OUT=target/nativerun
mkdir -p "$OUT"

echo "building runtime staticlib (panic=abort)…"
cargo rustc --manifest-path runtime/Cargo.toml --release \
  --crate-type staticlib -- -C panic=abort >/dev/null 2>&1 || {
  echo "FAIL: runtime staticlib build"; exit 1; }
LIB=$(cargo metadata --manifest-path runtime/Cargo.toml --format-version 1 --no-deps \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/release/p2w_rt.lib
[ -f "$LIB" ] || LIB=$(dirname "$LIB")/libp2w_rt.a # its name on Linux and macOS
[ -f "$LIB" ] || { echo "FAIL: staticlib not found at $LIB"; exit 1; }

# The emitter, built once and run directly: one build for the whole run, so
# every case uses the same compiler (a per-case `cargo run` costs ~3 s of
# cargo and would pick up any source edited mid-run).
echo "building the emitter…"
cargo build -q --example emit_ll >/dev/null 2>&1 || {
  echo "FAIL: emitter build"; exit 1; }
EMIT=$(cargo metadata --format-version 1 --no-deps \
  | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/examples/emit_ll
[ -f "$EMIT" ] || [ -f "$EMIT.exe" ] || { echo "FAIL: emitter not found at $EMIT"; exit 1; }

# Cases run JOBS at a time (each writes only $OUT/<its name>.*); their
# reports are printed in the order the cases are listed, after all finish.
JOBS=${JOBS:-6}

# Byte sink for p2w_print + a leak readout: at process exit, print the live
# heap-object count to stderr so the harness can gate on RC correctness.
#
# Also the file-capability host shim (open/read/readline/write/close): the
# runtime crate is one compilation unit, so ANY program that pulls in
# p2w_print (i.e. every program) also pulls in p2w_open/p2w_method0/1's
# undefined externs for these 5 symbols — they must be defined here even
# for cases that never call open(), or every native case fails to link.
cat > "$OUT/putc.c" <<'EOF'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
extern int p2w_live(void);
extern int p2w_allocs(void);
extern int p2w_str(const char *ptr, int len);
/* Module globals outlive main (a board's callbacks still read them), so the
 * program's own dispose releases them before the leak count is taken. */
extern void p2w_dispose(void);
static long printed = 0, safe_at = -1;
static int quiet = 0;
#ifdef INJECT
#include <signal.h>
extern int main(void);
extern void p2w_try_enter(void);
extern void p2w_error_clear(void);
static long asked = 0, fail_at = 0;
_Bool p2w_test_fails(void) { return ++asked == fail_at; }
static void crashed(int sig) {
  fprintf(stderr, "INJECT_BAD: crashed (signal %d) when call %ld failed\n", sig, fail_at);
  _Exit(72);
}
/* The program has run once. Run it again for each call it made, failing that
 * one. At most 300 of them, spread evenly, so a long loop doesn't take all day. */
static void inject(void) {
  long calls = asked, step = calls / 300 + 1, bad = 0, tried = 0;
  quiet = 1;
  signal(SIGSEGV, crashed);
  signal(SIGILL, crashed);
  for (long n = 1; n <= calls; n += step, tried++) {
    int before = p2w_live();
    asked = 0;
    fail_at = n;
    main();
    p2w_error_clear();
    p2w_dispose();
    if (p2w_live() != before && bad++ < 3)
      fprintf(stderr, "INJECT_BAD: %+d objects when call %ld failed\n", p2w_live() - before, n);
  }
  fprintf(stderr, "INJECT_TRIED=%ld\n", tried);
}
#endif
static void report(void) {
#ifdef INJECT
  p2w_error_clear();
#endif
  p2w_dispose();
  fprintf(stderr, "P2W_LIVE=%d\n", p2w_live());
#ifdef INJECT
  if (safe_at < 0) inject();
#endif
  fprintf(stderr, "P2W_ALLOCS=%d\n", p2w_allocs());
}
void p2w_putc(unsigned char c) { if (quiet) return; putchar(c); printed++; }
/* A program that stopped on an error: exit 70, or 71 if its message began
 * before it was made safe. */
void p2w_host_make_safe(void) { if (safe_at < 0) safe_at = printed; }
void p2w_host_stopped(void) { exit(safe_at >= 0 && safe_at < printed ? 70 : 71); }
int p2w_host_seed(void) { return 42; }
extern int p2w_float(double);
int p2w_host_read_temperature(void) { return p2w_float(21.0); }
/* every(): recorded nowhere; a test run ends when main returns. */
void p2w_host_every(int ms, int id) { (void)ms; (void)id; }
/* robot: the stand-ins from src/hostmod.rs (a lockstep test checks these). */
void p2w_robot_set_motor(int left, int right) { (void)left; (void)right; }
void p2w_robot_stop(void) { }
int p2w_robot__distance_mm(int sensor) { (void)sensor; return 2000; }
int p2w_robot_read_line(int sensor) { (void)sensor; return 0; }
double p2w_robot__tilt_deg(void) { return 0.0; }
int p2w_robot__tilt_code(void) { return 0; }
int p2w_robot__tag_code(void) { return 0; }
void p2w_robot_on_tilt(int handler) { (void)handler; }
void p2w_robot_on_tag(int handler) { (void)handler; }
int p2w_getc(void) { return getchar(); }

#define MAX_FILES 16
static FILE *open_files[MAX_FILES];
static int n_open_files = 0;

/* name/mode/text cross as real (ptr, len) pairs sized for this host's
 * pointer width — never via p2w_str_ptr/p2w_str_len (those truncate to
 * i32 and are for the wasm32 component target only). */
int p2w_host_file_open(const char *name_ptr, int name_len, const char *mode_ptr, int mode_len) {
  char cname[1024];
  char cmode[16];
  if (name_len >= (int)sizeof(cname) || mode_len >= (int)sizeof(cmode)) return -1;
  memcpy(cname, name_ptr, (size_t)name_len);
  cname[name_len] = 0;
  memcpy(cmode, mode_ptr, (size_t)mode_len);
  cmode[mode_len] = 0;
  FILE *f = fopen(cname, cmode);
  if (!f) return -1;
  if (n_open_files >= MAX_FILES) { fclose(f); return -1; }
  open_files[n_open_files] = f;
  return n_open_files++;
}
int p2w_host_file_readline(int handle) {
  if (handle < 0 || handle >= n_open_files || !open_files[handle]) return p2w_str("", 0);
  char line[4096];
  if (!fgets(line, sizeof(line), open_files[handle])) return p2w_str("", 0);
  return p2w_str(line, (int)strlen(line));
}
int p2w_host_file_read(int handle) {
  if (handle < 0 || handle >= n_open_files || !open_files[handle]) return p2w_str("", 0);
  static char buf[65536];
  size_t n = fread(buf, 1, sizeof(buf), open_files[handle]);
  return p2w_str(buf, (int)n);
}
void p2w_host_file_write(int handle, const char *text_ptr, int text_len) {
  if (handle < 0 || handle >= n_open_files || !open_files[handle]) return;
  fwrite(text_ptr, 1, (size_t)text_len, open_files[handle]);
}
void p2w_host_file_close(int handle) {
  if (handle < 0 || handle >= n_open_files || !open_files[handle]) return;
  fclose(open_files[handle]);
  open_files[handle] = NULL;
}
__attribute__((constructor)) static void init(void) {
#ifdef INJECT
  p2w_try_enter(); /* the whole program is inside one `try` */
#endif
  atexit(report);
}
EOF

# The same shim, flushing every character: for programs that end in an error
# (run_case_trap), whose output must survive the halt.
sed 's/putchar(c); printed++;/putchar(c); fflush(stdout); printed++;/' \
  "$OUT/putc.c" > "$OUT/putc_flush.c"
grep -q 'putchar(c); fflush(stdout); printed++; }' "$OUT/putc_flush.c" || { echo "FAIL: couldn't make the flushing shim"; exit 1; }
for shim in putc putc_flush; do
  clang ${P2W_INJECT:+-DINJECT} -c "$OUT/$shim.c" -o "$OUT/$shim.o" 2>"$OUT/$shim.err" || {
    echo "FAIL: compiling $shim.c"; cat "$OUT/$shim.err"; exit 1; }
done

# What making each call fail found, for the case `name` (see P2W_INJECT above).
_injected() {
  [ -n "${P2W_INJECT:-}" ] || return 0
  if grep -q INJECT_BAD "$1" || ! grep -q INJECT_TRIED "$1"; then
    echo "FAIL [$name]: $(grep INJECT_BAD "$1" | tr -d '\r' | head -3 | tr '\n' ';')"
    grep -q INJECT_TRIED "$1" || echo "  ...and did not finish trying"
    return 1
  fi
}

# A case: name | source | expected-stdout.  Use \n in source for newlines.
_run_case() {
  local name="$1" src="$2" want="$3"
  printf '%b' "$src" | "$EMIT" > "$OUT/$name.ll" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: emit"; cat "$OUT/$name.err"; return 1; }
  clang -Wno-override-module "$OUT/$name.ll" "$OUT/putc.o" "$LIB" -o "$OUT/$name.exe" \
    2>"$OUT/$name.err" || { echo "FAIL [$name]: build"; cat "$OUT/$name.err"; return 1; }
  # strip CR: the Windows CRT writes \n as \r\n in text mode. Cap each run: a
  # hang is a bug, not a pass.
  local got; got=$(timeout $LIMIT "$OUT/$name.exe" 2>"$OUT/$name.live" | tr -d '\r')
  if [ $? -eq 124 ]; then
    echo "FAIL [$name]: timed out (likely a runtime trap / use-after-free)"
    return 1
  fi
  local live; live=$(sed -n 's/.*P2W_LIVE=\(-\?[0-9]*\).*/\1/p' "$OUT/$name.live")
  : "${live:=?}"
  if [ "$got" != "$(printf '%b' "$want")" ]; then
    echo "FAIL [$name]: got [$got] want [$(printf '%b' "$want")]  live=$live"
    return 1
  fi
  if [ "$GATE_LEAKS" = "1" ] && [ "$live" != "0" ]; then
    echo "LEAK [$name]: output ok but live=$live (expected 0)"
    return 1
  fi
  _injected "$OUT/$name.live" || return 1
  echo "PASS [$name]  live=$live"
  return 0
}

# Like run_case, for a program that ends in an error: it must print exactly
# this, the message included, and stop through the host's hooks, made safe
# before the message began (exit 70). It links the flushing shim, so a crash
# can't lose what was printed. There is nothing to read on stdin. No leak
# check: a stopped program frees nothing.
_run_case_trap() {
  local name="$1" src="$2" want="$3"
  printf '%b' "$src" | "$EMIT" > "$OUT/$name.ll" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: emit"; cat "$OUT/$name.err"; return 1; }
  clang -Wno-override-module "$OUT/$name.ll" "$OUT/putc_flush.o" "$LIB" -o "$OUT/$name.exe" \
    2>"$OUT/$name.err" || { echo "FAIL [$name]: build"; cat "$OUT/$name.err"; return 1; }
  timeout $LIMIT "$OUT/$name.exe" < /dev/null > "$OUT/$name.out" 2>"$OUT/$name.live"
  local code=$?
  if [ -n "${P2W_INJECT:-}" ] && [ "$code" != 70 ]; then
    # The error came out of the program instead of stopping it.
    local live; live=$(sed -n 's/.*P2W_LIVE=\(-\?[0-9]*\).*/\1/p' "$OUT/$name.live")
    [ "${live:-?}" = 0 ] || { echo "LEAK [$name]: its own error left live=${live:-?}"; return 1; }
    _injected "$OUT/$name.live" || return 1
    echo "PASS [$name]  its error came out"
    return 0
  fi
  local got; got=$(tr -d '\r' < "$OUT/$name.out")
  case "$code" in
    70) ;;
    71) echo "FAIL [$name]: the message began before the program was made safe"; return 1 ;;
    124) echo "FAIL [$name]: timed out instead of stopping on the error"; return 1 ;;
    *) echo "FAIL [$name]: exited ($code) instead of stopping on the error"; return 1 ;;
  esac
  if [ "$got" != "$(printf '%b' "$want")" ]; then
    echo "FAIL [$name]: got [$got] want [$(printf '%b' "$want")]"; return 1
  fi
  echo "PASS [$name]  stopped on the error"
  return 0
}

# Like run_case, but cd's into $OUT before running the exe, so a relative
# open("name") resolves against $OUT — where fixture files for the file-
# capability cases below are staged — rather than the crate root.
_run_case_file() {
  local name="$1" src="$2" want="$3"
  printf '%b' "$src" | "$EMIT" > "$OUT/$name.ll" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: emit"; cat "$OUT/$name.err"; return 1; }
  clang -Wno-override-module "$OUT/$name.ll" "$OUT/putc.o" "$LIB" -o "$OUT/$name.exe" \
    2>"$OUT/$name.err" || { echo "FAIL [$name]: build"; cat "$OUT/$name.err"; return 1; }
  local got; got=$(cd "$OUT" && timeout 10 "./$name.exe" 2>"$name.live" | tr -d '\r')
  if [ $? -eq 124 ]; then
    echo "FAIL [$name]: timed out (likely a runtime trap)"; return 1
  fi
  local live; live=$(sed -n 's/.*P2W_LIVE=\(-\?[0-9]*\).*/\1/p' "$OUT/$name.live")
  : "${live:=?}"
  if [ "$got" != "$(printf '%b' "$want")" ]; then
    echo "FAIL [$name]: got [$got] want [$(printf '%b' "$want")]  live=$live"; return 1
  fi
  if [ "$GATE_LEAKS" = "1" ] && [ "$live" != "0" ]; then
    echo "LEAK [$name]: output ok but live=$live (expected 0)"; return 1
  fi
  echo "PASS [$name]  live=$live"
  return 0
}

# Like run_case, but with a 4th argument piped to the program's stdin
# (for input() cases; p2w_getc reads it via getchar).
_run_case_in() {
  local name="$1" src="$2" want="$3" give="$4"
  printf '%b' "$src" | "$EMIT" > "$OUT/$name.ll" 2>"$OUT/$name.err" || {
    echo "FAIL [$name]: emit"; cat "$OUT/$name.err"; return 1; }
  clang -Wno-override-module "$OUT/$name.ll" "$OUT/putc.o" "$LIB" -o "$OUT/$name.exe" \
    2>"$OUT/$name.err" || { echo "FAIL [$name]: build"; cat "$OUT/$name.err"; return 1; }
  local got; got=$(printf '%b' "$give" | timeout 10 "$OUT/$name.exe" 2>"$OUT/$name.live" | tr -d '\r')
  if [ $? -eq 124 ]; then
    echo "FAIL [$name]: timed out (likely a runtime trap)"; return 1
  fi
  local live; live=$(sed -n 's/.*P2W_LIVE=\(-\?[0-9]*\).*/\1/p' "$OUT/$name.live")
  : "${live:=?}"
  if [ "$got" != "$(printf '%b' "$want")" ]; then
    echo "FAIL [$name]: got [$got] want [$(printf '%b' "$want")]  live=$live"; return 1
  fi
  if [ "$GATE_LEAKS" = "1" ] && [ "$live" != "0" ]; then
    echo "LEAK [$name]: output ok but live=$live (expected 0)"; return 1
  fi
  echo "PASS [$name]  live=$live"
  return 0
}

# The emitter RC pass is in, so leaks are regressions: gate on live==0 by
# default. Set GATE_LEAKS=0 to only check output (e.g. when diagnosing).
GATE_LEAKS=${GATE_LEAKS:-1}
LIMIT=10 # seconds for one case
[ -z "${P2W_INJECT:-}" ] || LIMIT=90
fails=0

# Launch a case in the background, at most JOBS at once. Its report goes to
# $OUT/<name>.result and its exit status to $OUT/<name>.status; `finish`
# prints them in launch order. Names are file names, so a repeated name is
# a failure of its own rather than two cases writing the same files.
rm -f "$OUT"/*.result "$OUT"/*.status
ORDER=()
declare -A SEEN
launch() {
  local name="$2"
  # An empty pattern is an error in bash, which would skip every case.
  [[ "$name" =~ ${ONLY:-.} ]] || return 0
  if [ -n "${SEEN[$name]:-}" ]; then
    echo "FAIL [$name]: two cases share this name" > "$OUT/$name.dup"
    ORDER+=("$name.dup")
    return 0
  fi
  SEEN[$name]=1
  ORDER+=("$name")
  while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do wait -n; done
  ( "$@" > "$OUT/$name.result" 2>&1; echo $? > "$OUT/$name.status" ) &
}
run_case() { launch _run_case "$@"; }
run_case_trap() { launch _run_case_trap "$@"; }
run_case_file() { launch _run_case_file "$@"; }
run_case_in() { launch _run_case_in "$@"; }
finish() {
  wait
  local n
  for n in "${ORDER[@]}"; do
    case "$n" in
      *.dup) cat "$OUT/$n"; fails=$((fails+1)); continue ;;
    esac
    cat "$OUT/$n.result"
    [ "$(cat "$OUT/$n.status" 2>/dev/null)" = "0" ] || fails=$((fails+1))
  done
}
run_case ints      'print(6 * 7)\nprint(10 - 3)\n'                              '42\n7'        || fails=$((fails+1))
run_case floats    'print(7 / 2)\nprint(2 ** 10)\nprint(1.5 + 2)\n'            '3.5\n1024\n3.5' || fails=$((fails+1))
run_case nativearith 'print(2 + 3 * 4)\nprint((10 - 3) * 2)\nprint(1 - 5)\n'    '14\n14\n-4'    || fails=$((fails+1))
run_case floatmath 'print(1.5 * 2.0)\nprint(7 / 2)\nprint(1 + 2.5)\nprint(10.0 - 3)\n' '3.0\n3.5\n3.5\n7.0' || fails=$((fails+1))
run_case floatcmp  'print(1.5 < 2.0)\nprint(2.5 > 3.0)\nprint(3.0 == 3.0)\n'     'True\nFalse\nTrue' || fails=$((fails+1))
# Module globals read from functions (docs/COMPILER_FRONTIER.md, task 8).
run_case globals_read    'n = 5\ndef f():\n    return n * 2\nprint(f())\n' '10' || fails=$((fails+1))
run_case globals_list    'count = [0]\ndef tick():\n    count[0] = count[0] + 5\n    print(count[0])\ntick()\ntick()\n' '5\n10' || fails=$((fails+1))
run_case globals_shadow  'x = 1\ndef f():\n    x = 2\n    return x\nprint(f())\nprint(x)\n' '2\n1' || fails=$((fails+1))
run_case globals_rebind  'x = 1\ndef f():\n    return x\nx = 3\nprint(f())\n' '3' || fails=$((fails+1))
run_case globals_int     'speed: int = 40\ndef go() -> int:\n    return speed + 1\nprint(go())\n' '41' || fails=$((fails+1))
run_case globals_float   'g: float = 9.5\ndef f():\n    return g / 2\nprint(f())\n' '4.75' || fails=$((fails+1))
run_case globals_str     'name = "bot"\ndef hi():\n    print("hi " + name)\nhi()\n' 'hi bot' || fails=$((fails+1))
run_case globals_method  'limit = 3\nclass R:\n    def ok(self, v):\n        return v < limit\nr = R()\nprint(r.ok(2))\nprint(r.ok(5))\n' 'True\nFalse' || fails=$((fails+1))
run_case globals_loopvar 'for i in range(3):\n    y = i\ndef f():\n    return i\nprint(f())\n' '2' || fails=$((fails+1))
# Rewriting a global list in place would show `f` a half-written one.
run_case globals_list_rebuilt 'xs = [1, 2]\ndef f():\n    return xs[0]\nxs = [5, f()]\nprint(xs)\n' '[5, 1]' || fails=$((fails+1))
# The `return` comes before the line that first sets `y`, which is set by then.
run_case return_from_a_loop 'def f():\n    for n in range(3):\n        if n == 2:\n            return n\n        y = "a" * (n + 5)\n        print(y)\n    return 0\nprint(f())\n' 'aaaaa\naaaaaa\n2' || fails=$((fails+1))
# `pass` was unsupported on native: an empty if-branch, a placeholder def.
run_case global_counter   'score = 0\ndef hit():\n    global score\n    score = score + 1\nhit()\nhit()\nprint(score)\n' '2' || fails=$((fails+1))
run_case global_created   'def setup():\n    global name\n    name = "robot"\nsetup()\nprint(name)\n' 'robot' || fails=$((fails+1))
run_case global_retype    'x = 1\ndef f():\n    global x\n    x = "now a string"\nf()\nprint(x)\n' 'now a string' || fails=$((fails+1))
run_case global_loopvar   'total = 0\ndef add_all():\n    global total, i\n    for i in range(4):\n        total += i\nadd_all()\nprint(total, i)\n' '6 3' || fails=$((fails+1))
run_case global_method    'best = 0\nclass Bot:\n    def score(self, n):\n        global best\n        if n > best:\n            best = n\nb = Bot()\nb.score(3)\nb.score(1)\nprint(best)\n' '3' || fails=$((fails+1))
run_case global_nested    'x = 5\ndef outer():\n    x = 1\n    def inner():\n        global x\n        x = x + 10\n    inner()\n    return x\nprint(outer(), x)\n' '1 15' || fails=$((fails+1))
run_case global_unpack    'a = 0\nb = 0\ndef swap():\n    global a, b\n    a, b = 1, 2\nswap()\nprint(a, b)\n' '1 2' || fails=$((fails+1))
run_case global_toplevel  'global q\nq = 3\nprint(q)\n' '3' || fails=$((fails+1))
# robot.py over the host's stand-ins: units, Tilt (an AngleEnum) and Tag;
# the expected text is CPython's, with stdlib/ on its path.
run_case robot_stand_ins 'import robot\nrobot.set_motor(50, -50)\nprint(robot.distance(0))\nprint(robot.read_line(1))\nprint(robot.tilt())\nprint(robot.tilt() >= robot.Tilt.FLIPPED)\nprint(robot.Tilt.FLIPPED)\nprint(robot.tilt_state() == robot.Tilt.LEVEL)\nprint(robot.tag_state())\nprint(robot.tag_state() == robot.Tag.FREE)\nrobot.stop()\n' '2000.0 mm\nFalse\n0.0 degrees\nFalse\nTilt.FLIPPED\nTrue\nTag.FREE\nTrue' || fails=$((fails+1))
# A unit meeting a plain number or another kind of unit where the checker
# can't see it (an unannotated parameter): units.py raises a TypeError that
# says what's missing, the same text as CPython (docs/UNITS.md, step 4).
run_case_trap unit_plus_number 'from units import inches, degrees, mm, seconds\ndef show_add(x, y):\n    print(x + y)\ndef show_lt(x, y):\n    print(x < y)\ndef times(x, y):\n    return x * y\nshow_add(inches(3), 4)\n' "\nTypeError: a distance can only be added to, taken from or compared with another distance: say which unit a plain number is, like mm(12)" || fails=$((fails+1))
run_case_trap unit_vs_angle 'from units import inches, degrees, mm, seconds\ndef show_add(x, y):\n    print(x + y)\ndef show_lt(x, y):\n    print(x < y)\ndef times(x, y):\n    return x * y\nshow_lt(degrees(3), inches(4))\n' "\nTypeError: an angle can only be added to, taken from or compared with another angle: say which unit a plain number is, like degrees(30)" || fails=$((fails+1))
run_case_trap unit_duration_number 'from units import inches, degrees, mm, seconds\ndef show_add(x, y):\n    print(x + y)\ndef show_lt(x, y):\n    print(x < y)\ndef times(x, y):\n    return x * y\nshow_add(seconds(1), 4)\n' "\nTypeError: a duration can only be added to, taken from or compared with another duration: say which unit a plain number is, like ms(500)" || fails=$((fails+1))
run_case_trap unit_times_unit 'from units import inches, degrees, mm, seconds\ndef show_add(x, y):\n    print(x + y)\ndef show_lt(x, y):\n    print(x < y)\ndef times(x, y):\n    return x * y\nprint(times(inches(2), inches(3)))\n' "\nTypeError: a distance times a distance is an area, which isn't a unit here yet: multiply by a plain number, like x * 2" || fails=$((fails+1))
run_case unit_fine 'from units import inches, degrees, mm, seconds\ndef show_add(x, y):\n    print(x + y)\ndef show_lt(x, y):\n    print(x < y)\ndef times(x, y):\n    return x * y\nprint(inches(12) + mm(10), inches(2) * 3, mm(5) < inches(1), degrees(30) == degrees(30))\n' '12.393700787401574 inches 6.0 inches True True' || fails=$((fails+1))
# Contracts (docs/CONTRACTS.md): the front end rewrote them into checks, so
# the board stops with CPython's AssertionError and message.
run_case_trap contract_requires 'from contracts import requires, invariant\n\n\ndef half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n\n\nprint(half(8))\nprint(half(-3))\n' "4\n\nAssertionError: \`half\` needs n >= 0, but was called with n = -3 (line 5)." || fails=$((fails+1))
run_case_trap contract_ensures 'from contracts import ensures\n\n\n@ensures(lambda n, result: result * 2 == n)\ndef half(n: int) -> int:\n    return n // 2\n\n\nprint(half(8))\nprint(half(9))\n' "4\n\nAssertionError: \`half\` promised result * 2 == n, but returned 4 for n = 9 (line 4)." || fails=$((fails+1))
run_case_trap contract_invariant 'from contracts import requires, invariant\n\n\ndef walk(n: int) -> int:\n    s = 10\n    for k in range(n):\n        invariant(s > 0)\n        s = s - k\n    return s\n\n\nprint(walk(9))\n' "\nAssertionError: the loop on line 6 should keep s > 0, but s = 0 (line 7)." || fails=$((fails+1))
run_case_trap contract_decreases_stuck 'from contracts import decreases\n\n\ndef spin(n: int) -> int:\n    turns = 0\n    while turns < n:\n        decreases(n - turns)\n        if turns == 2:\n            turns = turns - 1\n        turns = turns + 1\n    return turns\n\n\nprint(spin(2))\nprint(spin(5))\n' "2\n\nAssertionError: the loop on line 6 should make n - turns smaller each time round, but it went from 3 to 3 (line 7)." || fails=$((fails+1))
run_case_trap contract_decreases_below 'from contracts import decreases\n\n\ndef back(n: int) -> int:\n    while n != 0:\n        decreases(n)\n        n = n - 2\n    return n\n\n\nprint(back(4))\nprint(back(3))\n' "0\n\nAssertionError: the loop on line 5 should keep n at 0 or more, but it is -1 (line 6)." || fails=$((fails+1))
run_case contract_decreases 'from contracts import invariant, decreases\n\n\ndef grid(rows: int, cols: int) -> int:\n    cells = 0\n    r = 0\n    while True:\n        c = 0\n        while c < cols:\n            decreases(cols - c)\n            cells = cells + 1\n            c = c + 1\n        r = r + 1\n        if r >= rows:\n            break\n    for k in range(rows):\n        for j in range(cols):\n            invariant(cells > 0)\n            decreases(cols - j)\n            cells = cells + 1\n    return cells\n\n\nprint(grid(3, 2), grid(2, 4))\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nprint(m)\n' '12 16\n0' || fails=$((fails+1))
run_case robot_subscriptions 'import robot\ndef tilt_changed():\n    if robot.tilt_state() == robot.Tilt.FLIPPED:\n        print("help!")\ndef tag_changed():\n    if robot.tag_state() == robot.Tag.TAGGED:\n        print("frozen")\ndef setup():\n    robot.on_tag(tag_changed)\nrobot.on_tilt(tilt_changed)\nsetup()\nprint("waiting")\n' 'waiting' || fails=$((fails+1))
run_case pass_stmt       'x = 1\nif x > 0:\n    pass\ndef later():\n    pass\nlater()\nfor i in range(2):\n    pass\nprint(x)\n' '1' || fails=$((fails+1))
# `is None` / `is not None`: once printed the UN-negated value for `is not`.
# The cause was p2w_bool being passed an i1 that the runtime reads as a full
# i32, so leftover register bits decided the result; `box_bool` in
# src/llvm.rs now widens to i32 first. Kept as a regression case.
run_case isnone    'x = None\ny = 5\nprint(x is None)\nprint(x is not None)\nprint(y is None)\nprint(y is not None)\nprint("hi" is None)\nprint(None is None)\n' 'True\nFalse\nFalse\nTrue\nFalse\nTrue' || fails=$((fails+1))
run_case floatparam 'def dbl(x: float) -> float:\n    return x * 2.0\nprint(dbl(2.5))\n' '5.0'   || fails=$((fails+1))
run_case floatlocal 'total: float = 0.0\ntotal = total + 1.5\ntotal = total + 2.5\nprint(total)\n' '4.0' || fails=$((fails+1))
run_case floatintarg 'def half(x: float) -> float:\n    return x / 2.0\nprint(half(7))\n' '3.5'   || fails=$((fails+1))
run_case truediv   'print(4 / 2)\nprint(2 ** -1)\n'                            '2.0\n0.5'     || fails=$((fails+1))
run_case loop      'total = 0\nfor i in range(5):\n    total = total + i\nprint(total)\n' '10' || fails=$((fails+1))
run_case func      'def f(n):\n    return n * n\nprint(f(9))\n'                 '81'          || fails=$((fails+1))
# --- typed int params: raw slots, native body arithmetic, coercions ---
run_case typedsq   'def sq(n: int) -> int:\n    return n * n\nprint(sq(7))\n'   '49'          || fails=$((fails+1))
run_case typedfact 'def fact(n: int) -> int:\n    if n < 2:\n        return 1\n    return n * fact(n - 1)\nprint(fact(5))\n' '120' || fails=$((fails+1))
run_case typedboxarg 'def sq(n: int) -> int:\n    return n * n\nx = 6\nprint(sq(x))\n' '36'      || fails=$((fails+1))
run_case typedreassign 'def bump(n: int) -> int:\n    n = n + 1\n    return n\nprint(bump(41))\n' '42' || fails=$((fails+1))
run_case typedcmp  'def clamp(n: int) -> int:\n    if n < 0:\n        return 0\n    return n\nprint(clamp(-3))\nprint(clamp(5))\n' '0\n5' || fails=$((fails+1))
run_case annlocal  'x: int = 3 * 4\nprint(x + 1)\n'                              '13'          || fails=$((fails+1))
run_case whileloop 'def sum_to(n: int) -> int:\n    total: int = 0\n    i: int = 0\n    while i < n:\n        total = total + i\n        i = i + 1\n    return total\nprint(sum_to(5))\n' '10' || fails=$((fails+1))
run_case forsum    'def fsum(n: int) -> int:\n    total: int = 0\n    for i in range(n):\n        total = total + i\n    return total\nprint(fsum(5))\n' '10' || fails=$((fails+1))
run_case fordown   'for i in range(3, 0, -1):\n    print(i)\n'                   '3\n2\n1'      || fails=$((fails+1))
run_case lists     'xs = [1, 2, 3]\nxs.append(4)\nprint(xs)\nprint(len(xs))\n' '[1, 2, 3, 4]\n4' || fails=$((fails+1))
run_case strcat    'print("py" + "thon")\n'                                    'python'      || fails=$((fails+1))
run_case str_builtin 'print(str(42))\nprint(str([1, 2, 3]))\nprint(str(3.5))\n' '42\n[1, 2, 3]\n3.5' || fails=$((fails+1))
run_case fstring   'name = "world"\nn = 3\nprint(f"hi {name}, n={n}")\n'        'hi world, n=3' || fails=$((fails+1))
run_case fstring_expr 'x = 5\nprint(f"x*2 = {x * 2}")\n'                        'x*2 = 10'    || fails=$((fails+1))
run_case fstring_typed 'def sq(n: int) -> int:\n    return n * n\nprint(f"sq(4)={sq(4)}")\n' 'sq(4)=16' || fails=$((fails+1))
run_case slice_list 'xs = [1, 2, 3, 4, 5]\nprint(xs[1:4])\nprint(xs[:2])\nprint(xs[3:])\n' '[2, 3, 4]\n[1, 2]\n[4, 5]' || fails=$((fails+1))
run_case slice_str 's = "hello"\nprint(s[1:4])\nprint(s[::-1])\n'               'ell\nolleh'    || fails=$((fails+1))
run_case slice_step 'xs = [0, 1, 2, 3, 4, 5]\nprint(xs[::2])\nprint(xs[::-1])\n' '[0, 2, 4]\n[5, 4, 3, 2, 1, 0]' || fails=$((fails+1))
run_case slice_neg 'xs = [1, 2, 3, 4]\nprint(xs[-2:])\nprint(xs[:-1])\n'         '[3, 4]\n[1, 2, 3]' || fails=$((fails+1))
# --- RC stress: reassignment, nesting, dicts, early return, short-circuit, etc.
run_case reassign  'xs = [1, 2]\nxs = [3, 4, 5]\nprint(len(xs))\n'              '3'           || fails=$((fails+1))
run_case strreassign 's = "ab"\ns = s + "c"\nprint(s)\n'                        'abc'         || fails=$((fails+1))
run_case foreachstr 'for w in ["a", "b", "c"]:\n    print(w)\n'                 'a\nb\nc'      || fails=$((fails+1))
run_case nested    'xs = [[1], [2, 3]]\nprint(len(xs))\n'                       '2'           || fails=$((fails+1))
run_case dict      'd = {"a": 1, "b": 2}\nprint(d["a"])\nprint(len(d))\n'       '1\n2'        || fails=$((fails+1))
run_case dictupd   'd = {"a": 1}\nd["a"] = 2\nd["b"] = 3\nprint(d["a"])\nprint(d["b"])\n' '2\n3' || fails=$((fails+1))
run_case retlist   'def mk():\n    return [1, 2, 3]\nys = mk()\nprint(ys)\n'    '[1, 2, 3]'   || fails=$((fails+1))
run_case passheap  'def first(xs):\n    return xs[0]\nprint(first([9, 8, 7]))\n' '9'          || fails=$((fails+1))
run_case earlyret  'def find():\n    for i in range(10):\n        if i == 3:\n            return i\n    return -1\nprint(find())\n' '3' || fails=$((fails+1))
run_case earlyretheap 'def f(xs):\n    for x in xs:\n        return x\n    return "?"\nprint(f(["z", "y"]))\n' 'z' || fails=$((fails+1))
run_case shortcirc 'print("" or "x")\nprint("a" and "b")\n'                     'x\nb'        || fails=$((fails+1))
run_case concatloop 's = ""\nfor i in range(3):\n    s = s + "x"\nprint(s)\n'    'xxx'         || fails=$((fails+1))
run_case poptest   'xs = [1, 2, 3]\nv = xs.pop()\nprint(v)\nprint(len(xs))\n'    '3\n2'        || fails=$((fails+1))
run_case strlist   'names = ["amy", "bob"]\nnames.append("cy")\nfor n in names:\n    print(n)\n' 'amy\nbob\ncy' || fails=$((fails+1))
# --- borrowed params: a named heap value read by a helper must survive the call
run_case borrowarg 'def total(xs):\n    s = 0\n    for x in xs:\n        s = s + x\n    return s\nys = [1, 2, 3, 4]\nprint(total(ys))\nprint(len(ys))\n' '10\n4' || fails=$((fails+1))
run_case borrowtwice 'def total(xs):\n    s = 0\n    for x in xs:\n        s = s + x\n    return s\nys = [2, 3]\nprint(total(ys))\nprint(total(ys))\n' '5\n5' || fails=$((fails+1))
run_case escarg    'def echo(xs):\n    return xs\nzs = echo([5, 6])\nprint(zs)\n' '[5, 6]' || fails=$((fails+1))
run_case borrowstr 'def shout(s):\n    print(s)\nname = "hi"\nshout(name)\nprint(name)\n' 'hi\nhi' || fails=$((fails+1))

# --- loop re-entry: packed-array walks must reset their hidden index -------
# The index counter was zero-initialized in the function PROLOGUE, so any
# packed foreach/comprehension re-entered from an enclosing loop resumed at its
# previous end value and walked nothing: b = [x+1 for x in a] inside `while`
# built [] on iteration 2 and b[3] raised IndexError on correct code. Every
# prior reuse/fbip case was straight-line, so the suite could not see it.
run_case loop_comp_reentry 'a: list[int] = [1, 2, 3, 4]\nr = 0\nwhile r < 3:\n    b = [x + 1 for x in a]\n    print(b[3])\n    r = r + 1\n' '5\n5\n5' || fails=$((fails+1))
run_case loop_comp_src_inside 'r = 0\nlast = 0\nwhile r < 3:\n    a: list[int] = [1, 2, 3, 4]\n    b = [x + 1 for x in a]\n    last = b[3]\n    r = r + 1\nprint(last)\n' '5' || fails=$((fails+1))
run_case loop_foreach_packed 'a: list[int] = [7, 8]\nr = 0\nwhile r < 2:\n    for x in a:\n        print(x)\n    r = r + 1\n' '7\n8\n7\n8' || fails=$((fails+1))
run_case nested_for_packed 'a: list[int] = [1, 2]\nfor i in range(2):\n    for x in a:\n        print(x)\n' '1\n2\n1\n2' || fails=$((fails+1))
# `for x in xs` reads the length at every step (CPython's list iterator):
# appending inside the body adds iterations. The packed loop once read it
# once before the loop and stopped after 3.
run_case foreach_packed_grows 'xs: list[int] = [1, 2, 3]\nn: int = 0\nfor x in xs:\n    n = n + 1\n    if n < 6:\n        xs.append(x)\nprint(n, xs)\n' '8 [1, 2, 3, 1, 2, 3, 1, 2]' || fails=$((fails+1))
run_case foreach_boxed_grows 'xs = [1, 2, 3]\nn = 0\nfor x in xs:\n    n = n + 1\n    if n < 6:\n        xs.append(x)\nprint(n, xs)\n' '8 [1, 2, 3, 1, 2, 3, 1, 2]' || fails=$((fails+1))
# A list[int] / list[float] reached through another name, or a plain list
# passed where one is declared. The packed array becomes an ordinary list
# in place when generic code reaches it (runtime `demote`), and the packed
# accessors accept an ordinary list. These used to stop with "expected an
# array", "does not support item assignment" or "method not supported".
run_case packed_param_boxed_arg 'def total(xs: list[int]) -> int:\n    t: int = 0\n    for x in xs:\n        t = t + x\n    return t\ndef bump(xs: list[int]) -> None:\n    xs[0] = xs[0] + 100\n    xs.append(7)\nys = [1, 2, 3]\nprint(total(ys), ys[-1])\nbump(ys)\nprint(ys)\n' '6 3\n[101, 2, 3, 7]' || fails=$((fails+1))
run_case packed_float_param_boxed_arg 'def ftotal(xs: list[float]) -> float:\n    t: float = 0.0\n    for i in range(len(xs)):\n        t = t + xs[i]\n    return t\nprint(ftotal([1.5, 2.5]))\n' '4.0' || fails=$((fails+1))
run_case packed_alias_setitem 'def first(xs: list[int]) -> int:\n    return xs[0]\nzs: list[int] = [4, 5, 6]\nws = zs\nws[0] = 40\nprint(zs, first(zs), zs[-1])\n' '[40, 5, 6] 40 6' || fails=$((fails+1))
run_case packed_pop 'zs: list[int] = [4, 5, 6]\nzs.pop()\nprint(zs, zs.pop(0), zs)\nfs: list[float] = [1.5, 2.5]\nprint(fs.pop(), fs)\n' '[5] 4 [5]\n2.5 [1.5]' || fails=$((fails+1))
run_case packed_alias_methods 'zs: list[int] = [5, 3, 8, 3]\nws = zs\nws.append(1)\nws.extend([9])\nprint(zs, ws.count(3), ws.index(8), 8 in ws)\nws.sort()\nprint(zs)\nws.reverse()\nprint(zs[0], zs[-1])\n' '[5, 3, 8, 3, 1, 9] 2 2 True\n[1, 3, 3, 5, 8, 9]\n9 1' || fails=$((fails+1))
run_case packed_alias_generic 'zs: list[int] = [5, 3, 8]\nws = zs\nprint(ws == [5, 3, 8], ws + [0], ws * 2, ws[1:], sum(ws), min(ws), max(ws), sorted(ws))\nfor i, w in enumerate(ws):\n    print(i, w)\n' 'True [5, 3, 8, 0] [5, 3, 8, 5, 3, 8] [3, 8] 16 3 8 [3, 5, 8]\n0 5\n1 3\n2 8' || fails=$((fails+1))
run_case packed_float_alias 'fs: list[float] = [1.5, 0.5]\ngs = fs\ngs.append(2.5)\ngs[0] = 4.0\nprint(fs, sum(gs), sorted(gs), gs.pop(), fs[-1])\n' '[4.0, 0.5] 7.0 [0.5, 2.5, 4.0] 2.5 0.5' || fails=$((fails+1))
run_case packed_truthy "zs: list[int] = []\nprint(bool(zs))\nif zs:\n    print('yes')\nelse:\n    print('no')\nzs.append(1)\nif zs:\n    print('now yes')\n" 'False\nno\nnow yes' || fails=$((fails+1))
# An alias put a str in a list[int]; the declared name reads it. CPython
# prints 'a'; native code needs an int, so it stops and says why.
run_case_trap packed_element_wrong_kind 'zs: list[int] = [1]\nws = zs\nws.append("a")\nprint(zs[0])\nprint(zs[1])\n' "1\n\nTypeError: this list was declared list[int], but the item read here is a 'str'" || fails=$((fails+1))
# `xs += ys` extends the list xs names, so every other name for it sees
# the change (CPython's list.__iadd__); `xs = xs + ys` builds a new list.
# `+=` used to be `xs = xs + ys` and left aliases and callers unchanged.
run_case iadd_alias 'zs = [5, 3]\nws = zs\nws += [1]\nprint(zs, ws)\n' '[5, 3, 1] [5, 3, 1]' || fails=$((fails+1))
run_case iadd_param 'def add(xs):\n    xs += [1]\nzs = [5, 3]\nadd(zs)\nprint(zs)\n' '[5, 3, 1]' || fails=$((fails+1))
run_case iadd_self_double 'xs = [1, 2]\nys = xs\nxs += xs\nprint(xs, ys)\n' '[1, 2, 1, 2] [1, 2, 1, 2]' || fails=$((fails+1))
run_case iadd_plus_copies 'zs = [5, 3]\nws = zs\nws = ws + [1]\nprint(zs, ws)\n' '[5, 3] [5, 3, 1]' || fails=$((fails+1))
run_case iadd_index_target 'grid = [[1], [2]]\nrow = grid[0]\ngrid[0] += [9]\nprint(grid, row)\n' '[[1, 9], [2]] [1, 9]' || fails=$((fails+1))
run_case iadd_attr_target 'class Bag:\n    def __init__(self):\n        self.items = []\nb = Bag()\nkept = b.items\nb.items += [4]\nb.items += [5]\nprint(b.items, kept)\n' '[4, 5] [4, 5]' || fails=$((fails+1))
run_case iadd_packed_alias 'zs: list[int] = [5, 3]\nws = zs\nws += [1]\nzs += [2]\nprint(zs, ws, zs[2])\n' '[5, 3, 1, 2] [5, 3, 1, 2] 1' || fails=$((fails+1))
run_case iadd_packed_float 'fs: list[float] = [1.5]\ngs = fs\nfs += [2.5]\nprint(fs, gs, fs[-1])\n' '[1.5, 2.5] [1.5, 2.5] 2.5' || fails=$((fails+1))
run_case iadd_str_unchanged "s = 'ab'\nt = s\ns += 'c'\nprint(s, t)\n" "abc ab" || fails=$((fails+1))
# `*=` on a list and `|=` `&=` `^=` `-=` on a set change THAT object, so
# every other name for it sees the change; on numbers they stay plain.
run_case inplace_list_mul 'xs = [1, 2]\nys = xs\nxs *= 2\nprint(xs, ys)\n' '[1, 2, 1, 2] [1, 2, 1, 2]' || fails=$((fails+1))
run_case inplace_set_or 's = {1}\nt = s\ns |= {2}\nprint(sorted(s), sorted(t))\n' '[1, 2] [1, 2]' || fails=$((fails+1))
run_case inplace_set_and 's = {1, 2}\nt = s\ns &= {2}\nprint(sorted(s), sorted(t))\n' '[2] [2]' || fails=$((fails+1))
run_case inplace_set_xor 's = {1, 2}\nt = s\ns ^= {2, 3}\nprint(sorted(s), sorted(t))\n' '[1, 3] [1, 3]' || fails=$((fails+1))
run_case inplace_set_sub 's = {1, 2}\nt = s\ns -= {2}\nprint(sorted(s), sorted(t))\n' '[1] [1]' || fails=$((fails+1))
run_case inplace_set_param 'def visit(seen, x):\n    seen |= {x}\n    seen -= {0}\nseen = {0}\nvisit(seen, 3)\nvisit(seen, 5)\nprint(sorted(seen))\n' '[3, 5]' || fails=$((fails+1))
run_case inplace_int_ops 'n = 6\nm = n\nn *= 2\nn |= 1\nn &= 13\nn ^= 4\nn -= 1\nprint(n, m)\n' '8 6' || fails=$((fails+1))
run_case inplace_typed_nums 'n: int = 6\nn *= 3\nn -= 1\nn |= 64\nn &= 127\nn ^= 2\nf: float = 1.5\nf *= 2.0\nf -= 0.5\nprint(n, f)\n' '83 2.5' || fails=$((fails+1))
# `pop` has its own wording in CPython: "pop from empty list" (checked
# before the index, so `[].pop(5)` says it too), "pop index out of range",
# and a KeyError for a set. All three used to say "list index out of range".
run_case_trap pop_empty 'xs: list[int] = []\nprint(1)\nxs.pop()\n' "1\n\nIndexError: pop from empty list" || fails=$((fails+1))
run_case_trap pop_empty_index 'xs: list[int] = []\nxs.pop(0)\n' "\nIndexError: pop from empty list" || fails=$((fails+1))
run_case_trap pop_empty_far 'xs: list[str] = []\nxs.pop(-7)\n' "\nIndexError: pop from empty list" || fails=$((fails+1))
run_case_trap pop_range_hi 'xs = [1, 2, 3]\nprint(xs.pop(2))\nxs.pop(2)\n' "3\n\nIndexError: pop index out of range" || fails=$((fails+1))
run_case_trap pop_range_lo 'xs = [1, 2, 3]\nprint(xs.pop(-3))\nxs.pop(-3)\n' "1\n\nIndexError: pop index out of range" || fails=$((fails+1))
run_case_trap pop_float_list 'xs = [1.5]\nprint(xs.pop())\nxs.pop()\n' "1.5\n\nIndexError: pop from empty list" || fails=$((fails+1))
run_case_trap set_pop_empty 's: set[int] = set()\nprint(1)\ns.pop()\n' "1\n\nKeyError: 'pop from an empty set'" || fails=$((fails+1))
run_case pop_ok 'xs = [4, 5, 6, 7]\nprint(xs.pop(), xs.pop(0), xs.pop(-1), xs)\n' '7 4 6 [5]' || fails=$((fails+1))
run_case set_pop_ok 's = {3, 1, 2}\nn = len(s)\ns.pop()\nprint(n, len(s))\n' '3 2' || fails=$((fails+1))
# list.clear() and list.remove(x), and dict | and |= (Python 3.9's dict
# union), on every backend, in place where CPython is. An empty set
# prints as set(), never {} (an empty dict).
run_case clear_alias 'xs = [1, 2, 3]\nys = xs\nxs.clear()\nprint(xs, ys, len(ys))\n' "[] [] 0" || fails=$((fails+1))
run_case clear_float 'fs: list[float] = [1.5, 2.5]\nfs.clear()\nprint(fs, len(fs))\n' "[] 0" || fails=$((fails+1))
run_case clear_param 'def empty(xs):\n    xs.clear()\nzs = [4, 5]\nempty(zs)\nprint(zs)\n' "[]" || fails=$((fails+1))
run_case clear_strs 'ws = ["a", "b"]\nws.clear()\nws.append("c")\nprint(ws)\n' "['c']" || fails=$((fails+1))
run_case clear_then_append 'xs: list[int] = [1, 2]\nxs.clear()\nxs.append(5)\nprint(xs)\n' "[5]" || fails=$((fails+1))
run_case dict_ior 'd = {"a": 1}\ne = d\nd |= {"b": 2, "a": 9}\nprint(d, e)\n' "{'a': 9, 'b': 2} {'a': 9, 'b': 2}" || fails=$((fails+1))
run_case dict_ior_param 'def add(d):\n    d |= {"z": 0}\nm = {"y": 1}\nadd(m)\nprint(m)\n' "{'y': 1, 'z': 0}" || fails=$((fails+1))
run_case dict_or 'd = {"a": 1}\ne = d | {"b": 2}\nprint(d, e)\n' "{'a': 1} {'a': 1, 'b': 2}" || fails=$((fails+1))
run_case empty_set_repr 'print(set())\ns = {1}\ns.discard(1)\nprint(s)\nt: set[int] = set()\nprint(t, len(t))\n' "set()\nset()\nset() 0" || fails=$((fails+1))
run_case remove_eq_int_float 'xs = [1, 2]\nxs.remove(2.0)\nprint(xs)\n' "[1]" || fails=$((fails+1))
run_case remove_first 'xs = [3, 1, 3, 2]\nxs.remove(3)\nprint(xs)\n' "[1, 3, 2]" || fails=$((fails+1))
run_case remove_float 'fs: list[float] = [1.5, 2.5]\nfs.remove(1.5)\nprint(fs)\n' "[2.5]" || fails=$((fails+1))
run_case_trap remove_missing 'xs = [1]\nprint("a")\nxs.remove(5)\n' "a\n\nValueError: list.remove(x): x not in list" || fails=$((fails+1))
run_case remove_returns_none 'xs = [1, 2]\nprint(xs.remove(1))\n' "None" || fails=$((fails+1))
run_case remove_strs 'ws = ["a", "b", "c"]\nws.remove("b")\nprint(ws)\n' "['a', 'c']" || fails=$((fails+1))
run_case remove_typed 'xs: list[int] = [5, 6, 7]\nys = xs\nxs.remove(6)\nprint(xs, ys)\n' "[5, 7] [5, 7]" || fails=$((fails+1))
run_case set_clear 's = {1, 2}\nt = s\ns.clear()\nprint(s, t, len(t))\n' "set() set() 0" || fails=$((fails+1))
# A `+` chain of three or more operands is one flat node (ExprKind::Chain):
# the same values as the nested form, left to right, through every path
# (typed ints and floats, strings, lists, __add__, inside calls and ifs).
run_case chain_dunder 'class V:\n    def __init__(self, n):\n        self.n = n\n    def __add__(self, o):\n        return V(self.n + o.n)\nprint((V(1) + V(2) + V(3) + V(4)).n)\n' "10" || fails=$((fails+1))
run_case chain_floats 'x: float = 0.1\nprint(x + x + x + x)\n' "0.4" || fails=$((fails+1))
run_case chain_fstring_and_plus 'n = 4\nprint(f"n={n}" + " and " + f"{n * 2}" + ".")\n' "n=4 and 8." || fails=$((fails+1))
run_case chain_in_call 'def f(s):\n    return s + "!"\nprint(f("a" + "b" + "c") + "d" + "e")\n' "abc!de" || fails=$((fails+1))
run_case chain_in_condition 'a = 1\nif a + a + a == 3:\n    print("three")\n' "three" || fails=$((fails+1))
run_case chain_ints_typed 'n: int = 3\ntotal: int = n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n + n\nprint(total)\n' "900" || fails=$((fails+1))
run_case chain_lists 'a = [1]\nb = [2]\nprint(a + b + a + b)\n' "[1, 2, 1, 2]" || fails=$((fails+1))
run_case chain_mixed_num 'i = 1\nf = 2.5\nprint(i + i + f + i)\n' "5.5" || fails=$((fails+1))
run_case chain_parens 'a = "x"\nb = "y"\nprint((a + b) + a + (b + a + b))\n' "xyxyxy" || fails=$((fails+1))
run_case chain_string_then_mul 's = "ab"\nprint(s + s * 2 + s)\n' "abababab" || fails=$((fails+1))
run_case chain_strings_long 'i = 7\ns = "a" + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i) + str(i)\nprint(len(s), s[:12])\n' "401 a77777777777" || fails=$((fails+1))
# Text `+` chains: non-ASCII text (UTF-8 on the board, UTF-16 in the
# browser), f-strings, str methods, empty parts, repr/format/str(None).
run_case text_chain_empty_parts 'print("" + "" + str("") + "" + "x" + "")\n' "x" || fails=$((fails+1))
run_case text_chain_fstrings 'a = 2\nb = 3\nprint(f"{a}" + " + " + f"{b}" + " = " + f"{a + b}")\n' "2 + 3 = 5" || fails=$((fails+1))
run_case text_chain_in_loop 'out = ""\nfor i in range(3):\n    out = out + "[" + str(i) + "]"\nprint(out)\n' "[0][1][2]" || fails=$((fails+1))
run_case text_chain_methods_literal 'print("Hi " + "bob".upper() + "!" + " x".strip())\n' "Hi BOB!x" || fails=$((fails+1))
run_case text_chain_methods_variable 'name = "bob"\nprint("Hi " + name.upper() + "!" + str(len(name)))\n' "Hi BOB!3" || fails=$((fails+1))
run_case text_chain_repr_format 'print(repr("q") + format(3.14159, ".2f") + str(None) + repr(7))\n' "'q'3.14None7" || fails=$((fails+1))
run_case text_chain_unicode 'n = 3\ns = "é" + str(n) + "ü" + "日本" + ""\nprint(s, len(s))\n' "é3ü日本 5" || fails=$((fails+1))
# A program's own function shadows a builtin of the same name, on the
# board as in the browser (the board used to call the builtin anyway).
run_case builtins_unshadowed 'print(str(5), len([1, 2]), abs(-3), sum([1, 2]), min(3, 4), isinstance(1, int))\n' "5 2 3 3 3 True" || fails=$((fails+1))
run_case shadow_abs 'def abs(x):\n    return x * 10\nprint(abs(-3))\n' "-30" || fails=$((fails+1))
run_case shadow_isinstance 'def isinstance(a, b):\n    return "nope"\nprint(isinstance(1, 2))\n' "nope" || fails=$((fails+1))
run_case shadow_len 'def len(x):\n    return 42\nprint(len([1, 2]))\n' "42" || fails=$((fails+1))
run_case shadow_min 'def min(a, b):\n    return a * b\nprint(min(3, 4))\n' "12" || fails=$((fails+1))
run_case shadow_str 'def str(x):\n    return "<" + repr(x) + ">"\nprint(str(5), str("a"))\n' "<5> <'a'>" || fails=$((fails+1))
run_case shadow_sum 'def sum(xs):\n    return "mine"\nprint(sum([1, 2]))\n' "mine" || fails=$((fails+1))
# Overflow past 32-bit whole numbers names its error, in the message
# table's words (the board's inline copy dropped "OverflowError:").
run_case_trap int_overflow_message 'a: int = 2147483647\nprint(1)\nprint(a + 1)\n' "1\n\nOverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)" || fails=$((fails+1))
run_case loop_comp_float 'd: list[float] = [1.5, 2.5]\nr = 0\nwhile r < 2:\n    e = [v * 2.0 for v in d]\n    print(e[1])\n    r = r + 1\n' '5.0\n5.0' || fails=$((fails+1))

# --- FBIP drop-reuse: in-place map over a unique array; copy when aliased ---
run_case fbip_unique 'data: list[int] = [1, 2, 3]\ndata = [x * x for x in data]\nprint(data)\n' '[1, 4, 9]' || fails=$((fails+1))
run_case fbip_alias 'data: list[int] = [1, 2, 3]\nalias = data\ndata = [x * x for x in data]\nprint(data)\nprint(alias)\n' '[1, 4, 9]\n[1, 2, 3]' || fails=$((fails+1))
run_case fbip_float 'd: list[float] = [1.0, 2.0, 3.0]\nd = [v * 2.0 for v in d]\nprint(d)\n' '[2.0, 4.0, 6.0]' || fails=$((fails+1))
# --- list comprehensions ---
run_case comp_dyn  'xs: list[int] = [1, 2, 3]\nys = [x * x for x in xs]\nprint(ys)\n' '[1, 4, 9]' || fails=$((fails+1))
run_case comp_packed 'xs: list[int] = [1, 2, 3, 4]\nsq: list[int] = [x * x for x in xs]\nprint(sq)\nprint(len(sq))\n' '[1, 4, 9, 16]\n4' || fails=$((fails+1))
run_case comp_filter 'nums: list[int] = [1, 2, 3, 4, 5, 6]\nevens: list[int] = [n for n in nums if n % 2 == 0]\nprint(evens)\n' '[2, 4, 6]' || fails=$((fails+1))
run_case comp_range 'squares: list[int] = [i * i for i in range(5)]\nprint(squares)\n' '[0, 1, 4, 9, 16]' || fails=$((fails+1))
# Chained comprehensions — a reuse target (each stage's input dies at last use).
# Correctness locked here; the alloc win is tracked in tools/reuse_bench.sh.
run_case comp_chain 'a: list[int] = [1, 2, 3]\nb = [x + 1 for x in a]\nc = [y * 2 for y in b]\nprint(c)\n' '[4, 6, 8]' || fails=$((fails+1))
# Set comprehensions (native): deduped + canonically (sorted) displayed.
run_case setcomp   's = {x % 3 for x in range(10)}\nprint(len(s))\nprint(s)\n' '3\n{0, 1, 2}' || fails=$((fails+1))
run_case setcompf  'evens = {x for x in range(10) if x % 2 == 0}\nprint(evens)\n' '{0, 2, 4, 6, 8}' || fails=$((fails+1))
# Conditional expression (ternary) — only the taken branch runs (the untaken
# side here would divide by zero).
run_case ternary   'x = 5\nprint("big" if x > 3 else "small")\nprint("A" if x >= 9 else "B" if x >= 4 else "C")\n' 'big\nB' || fails=$((fails+1))
run_case ternlazy  'x = 0\nprint(-1 if x == 0 else 7 // x)\n' '-1' || fails=$((fails+1))
run_case terncomp  'xs: list[int] = [1, -2, 3]\nsigns = ["+" if v > 0 else "-" for v in xs]\nprint(signs)\n' "['+', '-', '+']" || fails=$((fails+1))
# Scientific-notation float literals — an exponent makes it a float (1e16), incl. E/+/-.
run_case scilit  'print(1e16)\nprint(1.5e-3)\nprint(6.02e23)\nprint(2E+8)\nx = 1.5e3\nprint(x + 1.0)\n' '1e+16\n0.0015\n6.02e+23\n200000000.0\n1501.0' || fails=$((fails+1))
# Float display — CPython-exact repr (shortest round-trip + sci notation), via ryu.
run_case floatrepr  'print(1.5)\nprint(3.0)\nprint(1234567.891)\nprint(0.0001)\nprint(0.00001)\nprint(10000000000000000.0)\nprint(1000000000000000.0)\nprint(9999999.9999999)\nprint([0.1, 2.0, 0.25])\n' '1.5\n3.0\n1234567.891\n0.0001\n1e-05\n1e+16\n1000000000000000.0\n9999999.9999999\n[0.1, 2.0, 0.25]' || fails=$((fails+1))
# Nested functions — lifted to module level (non-capturing); recursion still works (live==0).
run_case nesteddef  'def outer(x):\n    def dbl(n):\n        return n * 2\n    return dbl(x) + 1\ndef a():\n    def b():\n        return 7\n    return b()\nprint(outer(20))\nprint(a())\n' '41\n7' || fails=$((fails+1))
# Closures — captures become leading params (lambda lifting); a captured list is
# shared, so mutation through it shows. All values match CPython (live==0).
run_case closures  'def c1():\n    x = 5\n    def inner():\n        return x + 1\n    return inner()\ndef c2(n):\n    def dbl():\n        return n * 2\n    return dbl()\ndef c3():\n    xs = []\n    def add(v):\n        xs.append(v)\n    add(1)\n    add(2)\n    return len(xs)\ndef c4():\n    x = 3\n    def a():\n        return b() * 10\n    def b():\n        return x\n    return a()\ndef c5():\n    base = 10\n    def fact(n):\n        if n <= 1:\n            return base\n        return n * fact(n - 1)\n    return fact(4)\nprint(c1())\nprint(c2(21))\nprint(c3())\nprint(c4())\nprint(c5())\n' '6\n42\n2\n30\n240' || fails=$((fails+1))
# Chained assignment — every name owns a reference (live==0 proves no leak/over-free).
run_case chainassign 'x = y = z = 5\nprint(x + y + z)\na = b = [1, 2]\na.append(3)\nprint(b)\n' '15\n[1, 2, 3]' || fails=$((fails+1))
# del — item removal (list by index, dict by key); the removed value is freed (live==0).
run_case delitem   'xs = [1, 2, 3, 4]\ndel xs[1]\nprint(xs)\nd = {"a": 1, "b": 2}\ndel d["a"]\nprint(len(d))\nprint(d["b"])\n' '[1, 3, 4]\n1\n2' || fails=$((fails+1))
# starred unpack — the temp + the fresh star list are all released (live==0).
run_case starunpack  'a, *rest = [1, 2, 3, 4]\nprint(a)\nprint(rest)\n*init, last = [1, 2, 3]\nprint(init)\nprint(last)\nx, *mid, y = [1, 2, 3, 4, 5]\nprint(mid)\n' '1\n[2, 3, 4]\n[1, 2]\n3\n[2, 3, 4]' || fails=$((fails+1))
# numeric builtins on native — abs/round/sum/min/max (all borrow; winners owned; live==0).
run_case numbuiltins  'print(abs(-5))\nprint(abs(-3.5))\nprint(round(3.7))\nprint(round(2.5))\nprint(round(3.14159, 2))\nprint(sum([1, 2, 3]))\nprint(sum([1.5, 2.5]))\nprint(min([3, 1, 2]))\nprint(max([3, 1, 2]))\nprint(min(4, 2, 8))\nprint(max("apple", "pear"))\n' '5\n3.5\n4\n2\n3.14\n6\n4.0\n1\n3\n2\npear' || fails=$((fails+1))
# range-as-value / enumerate / zip on native — materialize to lists (live==0).
run_case rangeenumzip  'print(list(range(4)))\nprint(list(range(2, 8, 2)))\nprint(sorted(range(5), reverse=True))\nfor i, x in enumerate(["a", "b"]):\n    print(i, x)\nfor a, b in zip([1, 2, 3], [10, 20]):\n    print(a, b)\nprint(list(zip([1, 2], [3, 4])))\n' '[0, 1, 2, 3]\n[2, 4, 6]\n[4, 3, 2, 1, 0]\n0 a\n1 b\n1 10\n2 20\n[(1, 3), (2, 4)]' || fails=$((fails+1))
# native sorted (+reverse=), bool(), float() — all borrow; results owned (live==0).
# float("0.123456789012345") needs core's correctly-rounded dec2flt (a hand-rolled
# mantissa*10^k reader lands an ULP off and would print ...503).
run_case sortbool  'print(sorted([3, 1, 2]))\nprint(sorted([3, 1, 2], reverse=True))\nprint(sorted("cabd"))\nprint(bool(0))\nprint(bool([1]))\nprint(bool(""))\nprint(float("1.5"))\nprint(float(3))\nprint(float("-2.25"))\nprint(float("0.123456789012345"))\n' "[1, 2, 3]\n[3, 2, 1]\n['a', 'b', 'c', 'd']\nFalse\nTrue\nFalse\n1.5\n3.0\n-2.25\n0.123456789012345" || fails=$((fails+1))
# multi-arg print — space-separated, one trailing newline; each arg borrowed (live==0).
run_case printmulti  'print(1, 2, 3)\nprint("x", 5, True)\nprint("a", [1, 2])\nprint()\nprint("done")\n' '1 2 3\nx 5 True\na [1, 2]\n\ndone' || fails=$((fails+1))
# reversed(seq) — desugars to the reverse slice; the temp copy is freed (live==0).
run_case reversed_seq  'for x in reversed([1, 2, 3]):\n    print(x)\nfor c in reversed("abc"):\n    print(c)\n' '3\n2\n1\nc\nb\na' || fails=$((fails+1))
# sequence repetition — str and list, both orders; the fresh copies are freed (live==0).
run_case seqrepeat  'print("=" * 5)\nprint(3 * "ab")\nprint("x" * 0)\nprint([0] * 3)\nprint(2 * [1, 2])\n' '=====\nababab\n\n[0, 0, 0]\n[1, 2, 1, 2]' || fails=$((fails+1))
# list()/tuple()/dict() constructors — materialize an iterable; all copies freed (live==0).
# (list(range(n)) needs range-as-value, a separate native gap — covered on wasm.)
run_case constructors  'print(list("abc"))\nprint(tuple([1, 2, 3]))\nxs = list([9, 8])\nxs.append(7)\nprint(xs)\nprint(list())\nd = dict()\nd["a"] = 1\nprint(d)\n' "['a', 'b', 'c']\n(1, 2, 3)\n[9, 8, 7]\n[]\n{'a': 1}" || fails=$((fails+1))
# --- precise-drop adversaries: early release must not corrupt live data -----
# inner's SLOT dies after stmt 1 (its last mention) but the OBJECT survives via
# outer's container refs; junk's allocation must not clobber it (rc must be 2).
run_case drop_alias 'inner = [1]\nouter = [inner, inner]\njunk = [9, 9, 9]\nprint(outer[0])\nprint(outer[1])\nprint(len(junk))\n' '[1]\n[1]\n3' || fails=$((fails+1))
# s is freed right after t is built; u likely REUSES s's cell (first-fit) — t
# must still hold its own copied bytes.
run_case drop_reusecell 's = "abc"\nt = s + "def"\nu = "XXXX"\nprint(t)\nprint(u)\n' 'abcdef\nXXXX' || fails=$((fails+1))
# Same shape inside a FUNCTION body (the emit_function precise-drop path).
run_case drop_infunc 'def f(xs):\n    a = [1, 2, 3]\n    n = len(a)\n    b = [9, 9]\n    return n + len(b) + len(xs)\nprint(f([5]))\n' '6' || fails=$((fails+1))
# --- general drop-reuse (step 3): b = [f(x) for x in a] with a dying ---------
# Unique source -> b is built IN a's buffer (zero alloc); output identical.
run_case reuse_chain 'a: list[int] = [1, 2, 3]\nb = [x + 1 for x in a]\nprint(b)\n' '[2, 3, 4]' || fails=$((fails+1))
# Aliased source -> the runtime unique() guard forces the copy path; the alias
# must keep the ORIGINAL values.
run_case reuse_alias 'a: list[int] = [1, 2, 3]\nkeep = a\nb = [x + 1 for x in a]\nprint(b)\nprint(keep)\n' '[2, 3, 4]\n[1, 2, 3]' || fails=$((fails+1))
# Source still read later -> no reuse token; a must be intact afterwards.
run_case reuse_srclive 'a: list[int] = [1, 2, 3]\nb = [x + 1 for x in a]\nprint(a)\nprint(b)\n' '[1, 2, 3]\n[2, 3, 4]' || fails=$((fails+1))
# Float buffers reuse too.
run_case reuse_float 'd: list[float] = [1.0, 2.0]\ne = [v * 2.0 for v in d]\nprint(e)\n' '[2.0, 4.0]' || fails=$((fails+1))
# A BORROWED param's buffer must never be stolen even when it dies in the
# callee and rc==1 (that count is the CALLER's slot): ys must survive the call.
run_case reuse_borrowed 'def dbl(xs: list[int]) -> int:\n    b = [x * 2 for x in xs]\n    return b[0]\nys: list[int] = [3, 4]\nprint(dbl(ys))\nprint(ys)\n' '6\n[3, 4]' || fails=$((fails+1))
# --- assign-site literal reuse: xs = [lit...] overwrites the dead old xs -----
run_case reuse_lit 'xs = [1, 2]\nxs = [3, 4]\nprint(xs)\n' '[3, 4]' || fails=$((fails+1))
# Aliased -> the runtime guard forces a fresh build; the alias keeps old values.
run_case reuse_lit_alias 'xs = [1, 2]\nkeep = xs\nxs = [3, 4]\nprint(xs)\nprint(keep)\n' '[3, 4]\n[1, 2]' || fails=$((fails+1))
# Length mismatch -> copy path.
run_case reuse_lit_len 'xs = [1, 2]\nxs = [3, 4, 5]\nprint(xs)\n' '[3, 4, 5]' || fails=$((fails+1))
# Elements reading the container must NOT reuse (swap, not smear).
run_case reuse_lit_self 'xs = [1, 2]\nxs = [xs[1], xs[0]]\nprint(xs)\n' '[2, 1]' || fails=$((fails+1))
# A Boxed slot holding a STRING: the tag guard must refuse (never setindex a str).
run_case reuse_lit_str 's = "ab"\ns = [1, 2]\nprint(s)\n' '[1, 2]' || fails=$((fails+1))
# Packed (annotated) slots reuse too.
run_case reuse_lit_packed 'ys: list[int] = [1, 2]\nys = [3, 4]\nprint(ys)\n' '[3, 4]' || fails=$((fails+1))
# Overwriting boxed elements with a different type: each replaced element is
# released by the runtime; the new values are strings.
run_case reuse_lit_types 'xs = [1, 2]\nxs = ["a", "b"]\nprint(xs[0])\nprint(xs[1])\n' 'a\nb' || fails=$((fails+1))
# --- append/extend drop-reuse: x = x + e consumes the old x ------------------
# Aliased receiver -> copy path; the alias keeps the original.
run_case concat_alias 's = "ab"\nt = s\ns = s + "c"\nprint(s)\nprint(t)\n' 'abc\nab' || fails=$((fails+1))
# Self-append (same pointer both sides at rc 1) must copy, not smear.
run_case concat_self 's = "ab"\ns = s + s\nprint(s)\n' 'abab' || fails=$((fails+1))
# A long grow loop crosses several slack boundaries; indexing catches corruption.
run_case concat_grow 's = ""\nfor i in range(20):\n    s = s + "xy"\nprint(len(s))\nprint(s[0])\nprint(s[39])\n' '40\nx\ny' || fails=$((fails+1))
# Lists extend in place when unique; aliased lists copy.
run_case concat_list 'xs = [1, 2]\nxs = xs + [3]\nprint(xs)\n' '[1, 2, 3]' || fails=$((fails+1))
run_case concat_listalias 'xs = [1]\nys = xs\nxs = xs + [2]\nprint(xs)\nprint(ys)\n' '[1, 2]\n[1]' || fails=$((fails+1))
# Boxed dynamic ints hit the numeric fallback (inline release is a no-op).
run_case concat_boxint 'x = 5\ny = x\nx = x + 1\nprint(x)\nprint(y)\n' '6\n5' || fails=$((fails+1))
run_case comp_float 'data: list[float] = [x / 2 for x in range(4)]\nprint(data)\n' '[0.0, 0.5, 1.0, 1.5]' || fails=$((fails+1))
run_case dictcomp  'd = {x: x * x for x in range(4)}\nprint(d[2])\nprint(len(d))\n' '4\n4' || fails=$((fails+1))
run_case dictcomp_filter 'd = {n: n + 1 for n in range(6) if n % 2 == 0}\nprint(len(d))\nprint(d[4])\n' '3\n5' || fails=$((fails+1))
run_case dictcomp_str 'names = ["amy", "bo"]\nd = {n: len(n) for n in names}\nprint(d["amy"])\nprint(d["bo"])\n' '3\n2' || fails=$((fails+1))
run_case comp_typed_return 'def squares(n: int) -> list[int]:\n    return [i * i for i in range(n)]\nys: list[int] = squares(4)\nprint(ys)\nprint(len(ys))\n' '[0, 1, 4, 9]\n4' || fails=$((fails+1))
run_case comp_nested 'pairs: list[int] = [x * 10 + y for x in range(2) for y in range(3)]\nprint(pairs)\n' '[0, 1, 2, 10, 11, 12]' || fails=$((fails+1))
run_case comp_nested_filter 'd: list[int] = [x + y for x in range(3) for y in range(3) if x < y]\nprint(d)\n' '[1, 2, 3]' || fails=$((fails+1))
# --- packed int arrays (list[int]) ---
run_case iarray    'xs: list[int] = [10, 20, 30]\nprint(xs)\nprint(xs[1])\nprint(len(xs))\n' '[10, 20, 30]\n20\n3' || fails=$((fails+1))
run_case iarraysum 'def total(xs: list[int]) -> int:\n    s: int = 0\n    for x in xs:\n        s = s + x\n    return s\nys: list[int] = [1, 2, 3, 4]\nprint(total(ys))\nprint(len(ys))\n' '10\n4' || fails=$((fails+1))
run_case iarrayappend 'xs: list[int] = [1]\nxs.append(2)\nxs.append(3)\nprint(xs)\nprint(len(xs))\n' '[1, 2, 3]\n3' || fails=$((fails+1))
run_case iarrayset 'xs: list[int] = [5, 6, 7]\nxs[1] = 99\nprint(xs)\nprint(xs[-1])\n' '[5, 99, 7]\n7' || fails=$((fails+1))
run_case iarrayliteralarg 'def first(xs: list[int]) -> int:\n    return xs[0]\nprint(first([42, 7]))\n' '42' || fails=$((fails+1))
run_case farray    'xs: list[float] = [1.5, 2.5, 3.0]\nprint(xs)\nprint(xs[1])\nprint(len(xs))\n' '[1.5, 2.5, 3.0]\n2.5\n3' || fails=$((fails+1))
run_case farraysum 'def total(xs: list[float]) -> float:\n    s: float = 0.0\n    for x in xs:\n        s = s + x\n    return s\nys: list[float] = [1.5, 2.5]\nprint(total(ys))\n' '4.0' || fails=$((fails+1))
run_case farraymix 'xs: list[float] = [1.0, 2.0]\nxs.append(3)\nxs[0] = 9.5\nprint(xs)\n' '[9.5, 2.0, 3.0]' || fails=$((fails+1))

# --- sets + set theory (A = B & C) ---
run_case set_intersect 'B = {1, 2, 3, 4}\nC = {3, 4, 5, 6}\nA = B & C\nprint(A)\n' '{3, 4}' || fails=$((fails+1))
run_case set_union 'print({1, 2} | {2, 3})\n'                                   '{1, 2, 3}'   || fails=$((fails+1))
run_case set_diff  'print({1, 2, 3} - {2})\n'                                   '{1, 3}'      || fails=$((fails+1))
run_case set_symdiff 'print({1, 2, 3} ^ {2, 3, 4})\n'                           '{1, 4}'      || fails=$((fails+1))
run_case set_member 's = {1, 2, 3}\nprint(2 in s)\nprint(9 not in s)\n'         'True\nTrue'  || fails=$((fails+1))
run_case set_dedup 'print(len({1, 1, 2, 3, 3, 3}))\n'                           '3'           || fails=$((fails+1))
run_case set_iter 'total = 0\nfor x in {10, 20, 30}:\n    total = total + x\nprint(total)\n' '60' || fails=$((fails+1))
run_case str_ordering 'print("apple" < "pear")
print("pear" < "apple")
print("a" <= "a")
print("b" > "a")
print("b" >= "c")
print("Zoe" < "amy")
print("app" < "apple")
' 'True
False
True
True
False
True
True' || fails=$((fails+1))
run_case substr_in 'print("ll" in "hello")\nprint("z" in "hello")\n'           'True\nFalse' || fails=$((fails+1))
run_case int_bitwise 'print(6 & 3)\nprint(5 | 2)\n'                             '2\n7'        || fails=$((fails+1))
run_case set_add   's = {1, 2}\ns.add(3)\ns.add(2)\nprint(len(s))\nprint(3 in s)\n' '3\nTrue' || fails=$((fails+1))
run_case set_remove 's = {1, 2, 3}\ns.remove(2)\ns.discard(9)\nprint(len(s))\nprint(2 in s)\n' '2\nFalse' || fails=$((fails+1))
run_case set_methods 'a = {1, 2, 3}\nb = {2, 3, 4}\nprint(len(a.union(b)))\nprint(len(a.intersection(b)))\nprint(a.issubset({1, 2, 3, 4}))\n' '4\n2\nTrue' || fails=$((fails+1))
run_case set_copy_clear 's = {1, 2, 3}\nt = s.copy()\ns.clear()\nprint(len(s))\nprint(len(t))\n' '0\n3' || fails=$((fails+1))
run_case set_pop   's = {5}\nx = s.pop()\nprint(x)\nprint(len(s))\n'             '5\n0'        || fails=$((fails+1))
# --- tuples (a distinct, immutable type) ---
run_case tuple_print 't = (1, 2, 3)\nprint(t)\n' '(1, 2, 3)' || fails=$((fails+1))
run_case tuple_single 't = (5,)\nprint(t)\n' '(5,)' || fails=$((fails+1))
run_case tuple_membership 't = (1, 2, 3)\nprint(2 in t)\nprint(9 in t)\n' 'True\nFalse' || fails=$((fails+1))
run_case tuple_iter 't = (1, 2, 3)\ns = 0\nfor x in t:\n    s = s + x\nprint(s)\n' '6' || fails=$((fails+1))
run_case tuple_in_list 'xs = [(1, 2), (3, 4)]\nprint(xs)\n' '[(1, 2), (3, 4)]' || fails=$((fails+1))
run_case tuple_in_set 's = {(1, 2), (3, 4), (1, 2)}\nprint(len(s))\n' '2' || fails=$((fails+1))
run_case tuple_unpack 't = (1, 2, 3)\na, b, c = t\nprint(a)\nprint(c)\n' '1\n3' || fails=$((fails+1))
run_case tuple_swap 'a = 1\nb = 2\na, b = b, a\nprint(a)\nprint(b)\n' '2\n1' || fails=$((fails+1))
run_case tuple_return 'def minmax(x: int, y: int):\n    if x < y:\n        return x, y\n    return y, x\nlo, hi = minmax(5, 3)\nprint(lo)\nprint(hi)\n' '3\n5' || fails=$((fails+1))
run_case tuple_index 'pt = (10, 20, 30)\nprint(pt[1])\nprint(len(pt))\n' '20\n3' || fails=$((fails+1))
run_case comp_tuple_target 'pairs = [(1, 10), (2, 20), (3, 30)]\nsums: list[int] = [a + b for a, b in pairs]\nprint(sums)\n' '[11, 22, 33]' || fails=$((fails+1))
# --- slice drop-reuse (p2w_slice_assign) + its adversaries ---
run_case slice_peel_str 's = "abcd"\nwhile len(s) > 0:\n    print(s[0])\n    s = s[1:]\n' 'a\nb\nc\nd' || fails=$((fails+1))
run_case slice_popfront 'xs = [1, 2, 3]\nwhile len(xs) > 0:\n    print(xs[0])\n    xs = xs[1:]\n' '1\n2\n3' || fails=$((fails+1))
run_case slice_alias_self 's = "hello"\nt = s\ns = s[1:]\nprint(s)\nprint(t)\n' 'ello\nhello' || fails=$((fails+1))
run_case slice_dying 'xs = [1, 2, 3, 4]\nys = xs[1:3]\nprint(ys)\n' '[2, 3]' || fails=$((fails+1))
run_case slice_dying_alias 'xs = [1, 2, 3, 4]\nzs = xs\nys = xs[1:]\nprint(ys)\nprint(zs)\n' '[2, 3, 4]\n[1, 2, 3, 4]' || fails=$((fails+1))
run_case slice_self_step 's = "abcdefg"\ns = s[::2]\nprint(s)\n' 'aceg' || fails=$((fails+1))
run_case slice_self_rev 's = "abc"\ns = s[::-1]\nprint(s)\n' 'cba' || fails=$((fails+1))
run_case slice_self_negb 's = "abcdef"\ns = s[-4:-1]\nprint(s)\n' 'cde' || fails=$((fails+1))
run_case slice_self_empty 's = "abc"\ns = s[5:]\nprint(len(s))\n' '0' || fails=$((fails+1))
run_case slice_drop_release 'xs = [["a"], ["b"], ["c"]]\nxs = xs[1:]\nprint(xs)\n' "[['b'], ['c']]" || fails=$((fails+1))
run_case slice_step_release 'xs = ["a", "b", "c", "d", "e"]\nxs = xs[1::2]\nprint(xs)\n' "['b', 'd']" || fails=$((fails+1))
run_case slice_borrowed 'def peel(s):\n    s = s[1:]\n    return s\na = "hey"\nprint(peel(a))\nprint(a)\n' 'ey\nhey' || fails=$((fails+1))
# --- type inference (task 3): typed-call adoption + its adversaries ---
run_case comp_typed_call 'def dbl(n: int) -> int:\n    return n * 2\na: list[int] = [1, 2, 3]\nb = [dbl(x) for x in a]\nprint(b)\n' '[2, 4, 6]' || fails=$((fails+1))
run_case comp_int_elem_float_src 'a: list[float] = [1.5, 2.5]\nb = [7 for x in a]\nprint(b)\n' '[7, 7]' || fails=$((fails+1))
run_case comp_call_unannotated 'def g(n):\n    return n * 2\na: list[int] = [1, 2]\nb = [g(x) for x in a]\nprint(b)\n' '[2, 4]' || fails=$((fails+1))
run_case call_int_arg_borrowed 'def g(n):\n    return n * 2\nx: int = 3\nprint(g(x))\n' '6' || fails=$((fails+1))
run_case call_float_arg_borrowed 'def r(n):\n    print(n)\n    return 0\ny: float = 1.5\nr(y)\n' '1.5' || fails=$((fails+1))
run_case comp_len_element 'def wc(s):\n    return s\nxs = ["ab", "cde"]\nns = [len(x) for x in xs]\nprint(ns)\nprint(wc(xs))\n' "[2, 3]\n['ab', 'cde']" || fails=$((fails+1))
# --- first-assignment slot inference + the demote-on-churn adversaries ---
run_case infer_scalar_loop 't = 0\nfor i in range(5):\n    t = t + i\nprint(t)\n' '10' || fails=$((fails+1))
run_case infer_while 'n = 0\nwhile n < 4:\n    n = n + 1\nprint(n)\n' '4' || fails=$((fails+1))
run_case infer_float_accum 'z = 0.5\nz = z + 0.25\nprint(z)\n' '0.75' || fails=$((fails+1))
run_case infer_cross_var 'a = 2\nb = a * 3\nprint(b)\n' '6' || fails=$((fails+1))
run_case infer_branch_join 'flag = 1\nif flag == 1:\n    v = 10\nelse:\n    v = 20\nprint(v)\n' '10' || fails=$((fails+1))
run_case infer_typed_call_ret 'def sq(n: int) -> int:\n    return n * n\ns = sq(3)\nprint(s + 1)\n' '10' || fails=$((fails+1))
run_case infer_big_int 't = 0\nfor i in range(8):\n    t = t + 200000000\nprint(t)\n' '1600000000' || fails=$((fails+1))
run_case infer_neg 'm = 0 - 5\nprint(m)\n' '-5' || fails=$((fails+1))
run_case churn_str 'x = 1\nprint(x)\nx = "hi"\nprint(x)\n' '1\nhi' || fails=$((fails+1))
run_case churn_float 'y = 1\nprint(y)\ny = 1.5\nprint(y)\nprint(y + y)\n' '1\n1.5\n3.0' || fails=$((fails+1))
run_case churn_after_loop 'v = 0\nfor i in range(3):\n    v = v + 1\nv = "done"\nprint(v)\n' 'done' || fails=$((fails+1))
run_case churn_loopvar 'x = 1\nfor x in ["a", "b"]:\n    print(x)\nprint(x)\n' 'a\nb\nb' || fails=$((fails+1))
run_case infer_unpack_boxed 'p, q = 1, 2\nprint(p + q)\n' '3' || fails=$((fails+1))
# --- reuse tokens across if/else join points ---
run_case branch_reuse 'flag = 1\nxs: list[int] = [1, 2, 3]\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [x * 3 for x in xs]\nprint(ys)\n' '[2, 4, 6]' || fails=$((fails+1))
run_case branch_reuse_else 'flag = 0\nxs: list[int] = [1, 2, 3]\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [x * 3 for x in xs]\nprint(ys)\n' '[3, 6, 9]' || fails=$((fails+1))
run_case branch_reuse_alias 'flag = 1\nxs: list[int] = [1, 2, 3]\nzs = xs\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [x * 3 for x in xs]\nprint(ys)\nprint(zs)\n' '[2, 4, 6]\n[1, 2, 3]' || fails=$((fails+1))
run_case branch_unmentioned_arm 'flag = 0\nxs: list[int] = [1, 2, 3]\nif flag == 1:\n    ys = [x * 2 for x in xs]\nelse:\n    ys = [9]\nprint(ys)\n' '[9]' || fails=$((fails+1))
run_case branch_token_slice 'flag = 1\nxs = [1, 2, 3, 4]\nif flag == 1:\n    ys = xs[1:]\nelse:\n    ys = xs[:2]\nprint(ys)\n' '[2, 3, 4]' || fails=$((fails+1))

# --- class variables (instance shadows; chain fallback; per-class storage) ---
run_case classvar_basic 'class Counter:\n    kind = "counter"\n    limit = 10\n    def __init__(self):\n        self.n = 0\nc = Counter()\nprint(c.kind)\nprint(c.limit)\nc.limit = 3\nprint(c.limit)\nd = Counter()\nprint(d.limit)\n' 'counter\n10\n3\n10' || fails=$((fails+1))
run_case classvar_inherit 'class Base:\n    tag = "b"\nclass Kid(Base):\n    extra = 1\n    def __init__(self):\n        self.z = 0\nk = Kid()\nprint(k.tag)\nprint(k.extra)\n' 'b\n1' || fails=$((fails+1))
run_case classvar_shadow_sub 'class A:\n    v = 1\nclass B(A):\n    v = 2\n    def __init__(self):\n        self.w = 0\nb = B()\nprint(b.v)\n' '2' || fails=$((fails+1))
run_case classvar_str 'class M:\n    words = "hello"\n    def __init__(self):\n        self.x = 0\nm1 = M()\nm2 = M()\nprint(m1.words + " " + m2.words)\n' 'hello hello' || fails=$((fails+1))

# --- class-NAME access (compile-time resolution; classes aren't values) ---
run_case cn_read 'class K:\n    count = 7\nprint(K.count)\n' '7' || fails=$((fails+1))
run_case cn_counter 'class Counter:\n    made = 0\n    def __init__(self):\n        Counter.made = Counter.made + 1\na = Counter()\nb = Counter()\nc = Counter()\nprint(Counter.made)\nprint(a.made)\n' '3\n3' || fails=$((fails+1))
run_case cn_chain 'class Base:\n    tag = "b"\nclass Kid(Base):\n    def __init__(self):\n        self.z = 0\nprint(Kid.tag)\n' 'b' || fails=$((fails+1))
run_case cn_shadow 'class K:\n    v = 1\nK = 5\nprint(K)\n' '5' || fails=$((fails+1))

# --- operator dunders on native (p2w_obj_op: direct / reflected-eq / identity) ---
run_case dunder_add 'class Vec:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def __add__(self, o):\n        return Vec(self.x + o.x, self.y + o.y)\n    def __str__(self):\n        return "Vec(" + str(self.x) + ", " + str(self.y) + ")"\nv = Vec(1, 2) + Vec(3, 4)\nprint(v)\n' 'Vec(4, 6)' || fails=$((fails+1))
run_case dunder_eq 'class Pt:\n    def __init__(self, x):\n        self.x = x\n    def __eq__(self, o):\n        return self.x == o.x\na = Pt(3)\nb = Pt(3)\nc = Pt(4)\nprint(a == b)\nprint(a == c)\nprint(a != c)\n' 'True\nFalse\nTrue' || fails=$((fails+1))
run_case dunder_eq_identity 'class Tag:\n    def __init__(self):\n        self.z = 0\nt1 = Tag()\nt2 = Tag()\nprint(t1 == t1)\nprint(t1 == t2)\nprint(t1 == 5)\n' 'True\nFalse\nFalse' || fails=$((fails+1))
run_case dunder_eq_in_list 'class Pt:\n    def __init__(self, x):\n        self.x = x\n    def __eq__(self, o):\n        return self.x == o.x\nps = [Pt(1), Pt(2)]\nprint(Pt(2) in ps)\nprint(Pt(9) in ps)\n' 'True\nFalse' || fails=$((fails+1))
run_case dunder_lt 'class Coin:\n    def __init__(self, v):\n        self.v = v\n    def __lt__(self, o):\n        return self.v < o.v\nprint(Coin(1) < Coin(2))\nprint(Coin(3) < Coin(2))\n' 'True\nFalse' || fails=$((fails+1))
run_case dunder_len_getitem 'class Deck:\n    def __init__(self):\n        self.cards = ["A", "K", "Q"]\n    def __len__(self):\n        return len(self.cards)\n    def __getitem__(self, i):\n        return self.cards[i]\nd = Deck()\nprint(len(d))\nprint(d[0])\nprint(d[2])\n' '3\nA\nQ' || fails=$((fails+1))
run_case dunder_mul_sub 'class N:\n    def __init__(self, v):\n        self.v = v\n    def __mul__(self, o):\n        return N(self.v * o.v)\n    def __sub__(self, o):\n        return N(self.v - o.v)\n    def __repr__(self):\n        return "N" + str(self.v)\nprint(N(6) * N(7))\nprint(N(10) - N(3))\n' 'N42\nN7' || fails=$((fails+1))
run_case dunder_pow 'class Cell:\n    def __init__(self, v):\n        self.v = v\n    def __repr__(self):\n        return "Cell(" + repr(self.v) + ")"\n    def __pow__(self, k):\n        return Cell(self.v ** k)\n    def __rpow__(self, base):\n        return Cell(base ** self.v)\nc = Cell(3)\nprint(c ** 2)\nprint(2 ** c)\nprint(c ** 0.5)\nprint(Cell(2.0) ** -1)\n' 'Cell(9)\nCell(8)\nCell(1.7320508075688772)\nCell(0.5)' || fails=$((fails+1))

# --- lambda (desugars to def; the assigned-to-a-name form is THE form) ---
run_case lambda_basic 'f = lambda x: x + 1\nprint(f(2))\n' '3' || fails=$((fails+1))
run_case lambda_two 'area = lambda w, h: w * h\nprint(area(3, 4))\n' '12' || fails=$((fails+1))
run_case lambda_default 'g = lambda n, k=10: n + k\nprint(g(5))\nprint(g(5, 1))\n' '15\n6' || fails=$((fails+1))
run_case lambda_noarg 'seven = lambda: 7\nprint(seven())\n' '7' || fails=$((fails+1))
run_case lambda_feeds_comp 'dbl = lambda n: n * 2\na: list[int] = [1, 2, 3]\nb = [dbl(x) for x in a]\nprint(b)\n' '[2, 4, 6]' || fails=$((fails+1))

# --- classes (native v1): construction/attrs/methods/inheritance/super/repr ---
run_case cls_basic 'class Animal:\n    def __init__(self, name):\n        self.name = name\n    def speak(self):\n        return self.name + " makes a sound"\nclass Dog(Animal):\n    def __init__(self, name):\n        super().__init__(name)\n        self.tricks = []\n    def speak(self):\n        return self.name + " barks"\n    def learn(self, t):\n        self.tricks.append(t)\nd = Dog("Rex")\nd.learn("sit")\nprint(d.speak())\nprint(d.tricks)\na = Animal("Cat")\nprint(a.speak())\n' 'Rex barks\n[\x27sit\x27]\nCat makes a sound' || fails=$((fails+1))
run_case cls_str 'class Pt:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def __str__(self):\n        return "Pt(" + str(self.x) + ", " + str(self.y) + ")"\np = Pt(1, 2)\nprint(p)\nprint(str(p))\n' 'Pt(1, 2)\nPt(1, 2)' || fails=$((fails+1))
run_case cls_repr_in_list 'class Frac:\n    def __init__(self, n):\n        self.n = n\n    def __repr__(self):\n        return "Frac " + str(self.n)\nf = Frac(3)\nprint(f)\nprint([f])\n' 'Frac 3\n[Frac 3]' || fails=$((fails+1))
run_case cls_alias 'class Box:\n    def __init__(self):\n        self.v = 0\nb = Box()\nc = b\nc.v = 9\nprint(b.v)\n' '9' || fails=$((fails+1))
run_case cls_in_list 'class N:\n    def __init__(self, k):\n        self.k = k\n    def get(self):\n        return self.k\nns = [N(1), N(2), N(3)]\ntotal = 0\nfor n in ns:\n    total = total + n.get()\nprint(total)\n' '6' || fails=$((fails+1))
run_case cls_ref_to_func 'class C:\n    def __init__(self):\n        self.hits = 0\n    def hit(self):\n        self.hits = self.hits + 1\ndef poke(c):\n    c.hit()\n    c.hit()\nx = C()\npoke(x)\nprint(x.hits)\n' '2' || fails=$((fails+1))
run_case cls_inherited_only 'class Base:\n    def __init__(self):\n        self.n = 5\n    def twice(self):\n        return self.n * 2\nclass Kid(Base):\n    def __init__(self):\n        super().__init__()\nk = Kid()\nprint(k.twice())\n' '10' || fails=$((fails+1))
run_case cls_method_and_container 'class W:\n    def __init__(self):\n        self.x = 1\n    def append(self, v):\n        self.x = self.x + v\nw = W()\nw.append(4)\nxs = [1]\nxs.append(2)\nprint(w.x)\nprint(xs)\n' '5\n[1, 2]' || fails=$((fails+1))
run_case cls_no_init 'class Empty:\n    def tag(self):\n        return 7\ne = Empty()\nprint(e.tag())\n' '7' || fails=$((fails+1))

# --- p2w parity batch: defaults/kwargs, format specs, input(), set sort ---
run_case default_args 'def greet(name, punct="!"):\n    return name + punct\nprint(greet("Ana"))\nprint(greet("Bo", "?"))\n' 'Ana!\nBo?' || fails=$((fails+1))
run_case default_int 'def scale(n: int, k: int = 3) -> int:\n    return n * k\nprint(scale(5))\nprint(scale(5, 2))\n' '15\n10' || fails=$((fails+1))
run_case kwargs 'def area(w, h):\n    return w * h\nprint(area(h=3, w=4))\n' '12' || fails=$((fails+1))
run_case kwargs_mixed 'def f(a, b, c=10):\n    return a + b + c\nprint(f(1, c=2, b=3))\nprint(f(1, 2))\n' '6\n13' || fails=$((fails+1))
run_case fmt_float 'x = 3.14159\nprint(f"{x:.2f}")\nprint(f"{2.5:.0f}")\nprint(f"{1.005:.2f}")\nprint(f"{-3.456:.1f}")\n' '3.14\n2\n1.00\n-3.5' || fails=$((fails+1))
# round(x, n) and .nf round the float's EXACT value (2.675 is 2.67499…), and
# a fixed format has no size limit (the old one saturated at 64 bits).
run_case round_exact 'print(round(2.675, 2))\nprint(round(25.0, -1))\nprint(round(-0.001, 2))\nprint(f"{2.675:.2f}")\nprint(f"{1e22:.2f}")\nprint(f"{0.1:.30f}")\nprint(f"{123456789.98765433:.5f}")\n' '2.67\n20.0\n-0.0\n2.67\n10000000000000000000000.00\n0.100000000000000005551115123126\n123456789.98765' || fails=$((fails+1))
# Every float format type, from the exact value (CPython's text).
run_case fmt_types 'x = 0.000123456\nprint(f"{x:.3e}", f"{x:g}", f"{x:E}", f"{6.02e23:.2e}")\nprint(f"{100.0:.3}", f"{3.14159:.3}", f"{9.9996:.3g}", f"{1234567.0:g}")\nprint(f"{0.125:.1%}", f"{7:%}", f"{5:.2e}", f"{-0.0:g}")\nprint(f"[{3.14159:>10.3e}]", f"[{0.5:*^9.1%}]", f"[{2.5:<8g}]")\n' '1.235e-04 0.000123456 1.234560E-04 6.02e+23\n1e+02 3.14 10 1.23457e+06\n12.5% 700.000000% 5.00e+00 -0\n[ 3.142e+00] [**50.0%**] [2.5     ]' || fails=$((fails+1))
# import ... as ...: rewritten to the plain import in the front end.
run_case import_alias 'import math as m\nfrom math import sqrt as root, pi\nfrom units import mm as millimetres\nprint(m.sqrt(2.0), m.pi == pi, root(16.0))\nprint(millimetres(5))\n' '1.4142135623730951 True 4.0\n5.0 mm' || fails=$((fails+1))
# obj[1:3] and obj[i, 1:3] hand __getitem__ a slice (the spliced class).
run_case getitem_slices 'class G:\n    def __getitem__(self, key):\n        return key\n\ng = G()\nprint(g[1:3], g[::-1], g[0, 2:])\nk = g[:4]\nprint(isinstance(k, slice), k.stop, k.indices(10), slice(3))\nprint([1, 2, 3][None:2])\n' 'slice(1, 3, None) slice(None, None, -1) (0, slice(2, None, None))\nTrue 4 (0, 4, 1) slice(None, 3, None)\n[1, 2]' || fails=$((fails+1))
# print evaluates every argument before writing any, as CPython does.
run_case print_order 'l = [1, 2, 3]\nprint(l, l.pop())\nx = [9]\n\ndef rebind():\n    global x\n    x = [7]\n    return 0\n\nprint(x, rebind(), x)\n' '[1, 2] 3\n[9] 0 [7]' || fails=$((fails+1))
# A comparison's value is the dunder's; comparisons reflect; __ne__ dispatches.
run_case cmp_dunders 'class V:\n    def __init__(self, xs):\n        self.xs = xs\n\n    def __eq__(self, other):\n        return [x == other for x in self.xs]\n\n    def __gt__(self, other):\n        return [x > other for x in self.xs]\n\n\nclass N:\n    def __ne__(self, other):\n        return "ne"\n\n\nv = V([1, 2, 3])\nprint(v == 2, 2 < v, N() != 5, v != 2)\n' '[False, True, False] [False, False, True] ne False' || fails=$((fails+1))
# @property: obj.name reads by calling the method (front-end rewrite).
run_case properties 'class Mat:\n    def __init__(self, rows):\n        self.rows = rows\n\n    @property\n    def shape(self):\n        return (len(self.rows), len(self.rows[0]))\n\n    @property\n    def first(self):\n        return Mat([self.rows[0]])\n\n\nclass Sq(Mat):\n    @property\n    def size(self):\n        return self.shape[0]\n\n\na = Mat([[1, 2, 3], [4, 5, 6]])\nprint(a.shape, a.first.shape, a.shape[0] * 2, Sq([[1, 2], [3, 4]]).size)\n' '(2, 3) (1, 3) 4 2' || fails=$((fails+1))
# iter()/next(), for over __iter__, builtins over iterators (no exceptions needed).
run_case iteration 'class Rows:\n    def __init__(self, rows):\n        self.rows = rows\n\n    def __iter__(self):\n        return iter(self.rows)\n\n\nr = Rows([3, 1, 2])\nit = iter([10, 20, 30, 40])\nfor x in it:\n    if x == 20:\n        break\nprint(next(it), next(it), next(it, "done"))\nprint([x * 2 for x in r], sorted(r), min(r), max(r), sum(r))\nprint(list(enumerate(r)), list(zip(r, "abc")), any(r), all(r), set(r), tuple(r))\nprint("-".join(iter(["a", "b"])), list(iter({"k": 1, "j": 2})), list(iter((1, 2))), list(iter("hi")))\nd = iter({"a": 1})\nprint(next(d), next(d, None))\nprint(iter([1]), iter((1,)), iter("x"), iter({}), iter({1}))\nprint(list(iter(iter([5]))), [iter([1])], str(iter({1})))\n' '30 40 done\n[6, 2, 4] [1, 2, 3] 1 3 6\n[(0, 3), (1, 1), (2, 2)] [(3, '\''a'\''), (1, '\''b'\''), (2, '\''c'\'')] True True {1, 2, 3} (3, 1, 2)\na-b ['\''k'\'', '\''j'\''] [1, 2] ['\''h'\'', '\''i'\'']\na None\n<list_iterator object> <tuple_iterator object> <str_ascii_iterator object> <dict_keyiterator object> <set_iterator object>\n[5] [<list_iterator object>] <set_iterator object>' || fails=$((fails+1))
# // and % round toward minus infinity: a negative divisor gives CPython's signs.
run_case floor_signs 'a = 7\nb = -2\nprint(a // b, a % b, -7 // 2, -7 % 2, -7 // -2, -7 % -2, 7 // 2, 7 % 2)\n\ndef f(x: int, y: int) -> int:\n    return x // y\n\ndef g(x: int, y: int) -> int:\n    return x % y\n\nprint(f(7, -2), g(7, -2), f(-7, 2), g(-7, 2), f(-7, -2), g(-7, -2))\nprint(7.5 // -2, 7.5 % -2)\n' '-4 -1 -4 1 3 -1 3 1\n-4 -1 -4 1 3 -1\n-4.0 -0.5' || fails=$((fails+1))
# divmod (a prelude function) is (a // b, a % b).
run_case divmod 'print(divmod(7, 2), divmod(7, -2), divmod(-7.5, 2), divmod(10, 0.75))\nq, r = divmod(17, 5)\nprint(q, r)\n\ndef f():\n    return divmod(9, 4)\n\nprint(f())\n' '(3, 1) (-4, -1) (-4.0, 0.5) (13.0, 0.25)\n3 2\n(2, 1)' || fails=$((fails+1))

# strip(chars), ljust/rjust/center (characters, not bytes), copy,
# is_integer, math.is*.
run_case small_builtins 'print("--x".lstrip("-"), "xxhixx".strip("x"), "abcba".strip("ab"), "hi".strip(None), "[" + "ññx".strip("ñ") + "]")\nprint("ab".center(5), "abc".center(7, "-"), "x".ljust(3, "."), "x".rjust(3, "."), "é".center(4, "ñ"))\nxs = [1, 2]\nys = xs.copy()\nys.append(3)\nprint(xs, ys)\nprint((2.5).is_integer(), (3.0).is_integer())\nimport math\nprint(math.isfinite(1.0), math.isinf(-float("inf")), math.isnan(float("nan")), math.isfinite(3))\n' 'x hi c hi [x]\n  ab  --abc-- x.. ..x ñéññ\n[1, 2] [1, 2, 3]\nFalse True\nTrue True True True' || fails=$((fails+1))

# Typed // and % inline: sdiv/srem plus the floor fix-up, and a literal
# 2**k divisor as a shift or mask. -2147483648 % -1 must not hit
# srem's undefined case.
run_case typed_floor_divmod 'def fd(a: int, b: int) -> int:\n    return a // b\n\ndef fm(a: int, b: int) -> int:\n    return a % b\n\ndef by8(a: int) -> int:\n    return a // 8\n\ndef mod8(a: int) -> int:\n    return a % 8\n\nlo = -2147483647 - 1\nfor a in [7, -7, 13, -13, lo]:\n    print(fd(a, 2), fm(a, 2), fd(a, -3), fm(a, -3), by8(a), mod8(a), fm(a, -1))\n' '3 1 -3 -2 0 7 0\n-4 1 2 -1 -1 1 0\n6 1 -5 -2 1 5 0\n-7 1 4 -1 -2 3 0\n-1073741824 0 715827882 -2 -268435456 0 0' || fails=$((fails+1))
run_case fmt_width 'n = 42\nprint(f"{n:5d}|")\nprint(f"{7:04d}")\nprint(f"{5:^5d}|")\n' '   42|\n0007\n  5  |' || fails=$((fails+1))
run_case fmt_str 's = "hi"\nprint(f"[{s:>5}]")\nprint(f"[{s:5}]")\n' '[   hi]\n[hi   ]' || fails=$((fails+1))
run_case set_sorted_display 'print({3, 1, 2})\nprint({2.5, 1, 3})\n' '{1, 2, 3}\n{1, 2.5, 3}' || fails=$((fails+1))
# Canonical SORTED display is ours by design (CPython prints hash order) —
# the expected strings here are the canonical form, not a CPython diff.
run_case set_sorted_strs 'print({"pear", "apple", "fig"})\n' "{'apple', 'fig', 'pear'}" || fails=$((fails+1))
# Bit shifts + invert — the viper intersection.
run_case shifts 'print(1 << 4)\nprint(255 >> 2)\nprint(1 + 1 << 2)\n' '16\n63\n8' || fails=$((fails+1))
run_case invert 'print(~5)\nprint(~0)\nprint(~~42)\n' '-6\n-1\n42' || fails=$((fails+1))
run_case shift_typed 'def sh(a: int, b: int) -> int:\n    return a << b\nprint(sh(3, 4))\n' '48' || fails=$((fails+1))
run_case shift_aug 'x = 3\nx <<= 4\nx >>= 1\nprint(x)\n' '24' || fails=$((fails+1))
run_case bitwise_ints 'print(5 | 2)\nprint(6 & 3)\nprint(5 ^ 3)\n' '7\n2\n6' || fails=$((fails+1))
run_case_in input_line 'x = input()\nprint("got " + x)\n' 'got hello' 'hello\n' || fails=$((fails+1))
run_case_in input_prompt 'name = input("Who? ")\nprint("Hi " + name)\n' 'Who? Hi Ana' 'Ana\n' || fails=$((fails+1))
run_case_in input_last_line_unended 'x = input()\ny = input()\nprint(len(x), y)\n' '0 end' '\nend' || fails=$((fails+1))
run_case_trap input_eof 'print("hi")\nx = input()\nprint(len(x))\n' 'hi\n\nEOFError: EOF when reading a line' || fails=$((fails+1))
run_case_in input_loop 'a = input()\nb = input()\nprint(b + a)\n' 'ba' 'a\nb\n' || fails=$((fails+1))
# math + random: expected strings are the WASM-GC backend's output for the
# SAME programs (p2w run, seed 42) — cross-backend parity, bit for bit.
run_case math_libm 'import math\nprint(math.exp(1.0))\nprint(math.log(10.0))\nprint(math.log2(8.0))\nprint(math.log10(1000.0))\nprint(math.pow(2, 10))\nprint(math.sqrt(2.0))\n' '2.718281828459045\n2.302585092994046\n3.0\n3.0\n1024.0\n1.4142135623730951' || fails=$((fails+1))
# fabs/floor/ceil/trunc used to be a compile-time "doesn't handle yet"
# error on native — the first gap found in this session's parity audit.
# tanh: correctly rounded (CORE-MATH); these inputs CPython rounds the same.
run_case math_tanh 'import math\nprint(math.tanh(0.5))\nprint(math.tanh(-2.0))\nprint(math.tanh(20.0))\nprint(math.tanh(-0.0))\nfrom math import tanh\nprint(tanh(3))\n' '0.46211715726000974\n-0.9640275800758169\n1.0\n-0.0\n0.9950547536867305' || fails=$((fails+1))
run_case math_fabs_etc 'import math\nprint(math.fabs(-2.5))\nprint(math.floor(-2.7))\nprint(math.ceil(-2.1))\nprint(math.trunc(-2.9))\n' '2.5\n-3\n-2\n-2' || fails=$((fails+1))
run_case random_parity 'import random\nprint(random.randint(1, 100))\nprint(random.random())\nxs = [1, 2, 3, 4, 5]\nrandom.shuffle(xs)\nprint(xs)\nprint(random.choice([1]))\nrandom.seed(7)\nprint(random.randint(1, 100))\n' '70\n0.3458877553122256\n[1, 2, 3, 5, 4]\n1\n43' || fails=$((fails+1))

run_case dict_get "d = {'a': 1}\nprint(d.get('a', 0))\nprint(d.get('b', 0))\nprint(d.get('b'))\n" '1\n0\nNone' || fails=$((fails+1))
run_case dict_get_heap "d = {'k': [1, 2]}\nxs = d.get('k', [])\nys = d.get('z', [9])\nprint(len(xs) + len(ys))\n" '3' || fails=$((fails+1))
run_case unpack_exact "a, b = 1, 2\nc, d = [3, 4]\nprint(a + b + c + d)\n" '10' || fails=$((fails+1))
run_case class_pass_variant 'class Part:\n    def __init__(self, pin: int):\n        self.pin = pin\nclass Motor(Part):\n    def speed(self) -> int:\n        return 3 * self.pin * self.pin\nclass Buzzer(Part):\n    pass\nb = Buzzer(4)\nprint(b.pin)\nprint(Motor(2).speed())\n' '4\n12' || fails=$((fails+1))

# --- file capability (open/read/readline/write/close, with) -----------------
# The real host shim lives in putc.c above (real libc fopen/fread/fwrite);
# this is the genuine end-to-end path, not a mock — same reason this file is
# "the authority for the native backend" per CLAUDE.md. Fixture staged once.
printf 'one\ntwo' > "$OUT/filetest_data.txt"
run_case_file file_read 'f = open("filetest_data.txt")\nprint(f.readline())\nprint(f.read())\nf.close()\n' 'one\n\ntwo' || fails=$((fails+1))
run_case_file file_write 'out = open("filetest_out.txt", "w")\nn = out.write("hi")\nprint(n)\nout.close()\nf2 = open("filetest_out.txt")\nprint(f2.read())\nf2.close()\n' '2\nhi' || fails=$((fails+1))
run_case_file file_with 'with open("filetest_data.txt") as f:\n    print(f.readline())\nprint("done")\n' 'one\n\ndone' || fails=$((fails+1))
# Leaving a `with` early, `+=` on a target that makes a call, and a list
# returned through another name (expected output from CPython).
run_case with_break_continue 'class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print("in", self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print("out", self.n)\nfor i in range(4):\n    with G(i) as g:\n        if i == 1:\n            continue\n        if i == 2:\n            break\n        print("body", i)\nprint("end")\n' "in 0\nbody 0\nout 0\nin 1\nout 1\nin 2\nout 2\nend" || fails=$((fails+1))
run_case with_return_value 'class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print("in", self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print("out", self.n)\ndef t(x):\n    print("t", x)\n    return x\ndef f():\n    with G("a") as g:\n        return t(5)\nprint(f())\n' "in a\nt 5\nout a\n5" || fails=$((fails+1))
run_case with_nested 'class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print("in", self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print("out", self.n)\ndef f(n):\n    for i in range(2):\n        with G("a") as a:\n            with G("b") as b:\n                if n == 0:\n                    break\n                if n == 1:\n                    return "r"\n            print("between")\n    return "end"\nfor n in range(3):\n    print(f(n))\n' "in a\nin b\nout b\nout a\nend\nin a\nin b\nout b\nout a\nr\nin a\nin b\nout b\nbetween\nout a\nin a\nin b\nout b\nbetween\nout a\nend" || fails=$((fails+1))
run_case with_loop_inside 'class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print("in", self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print("out", self.n)\nwith G("a") as a:\n    for i in range(5):\n        if i == 2:\n            break\n        print(i)\n    print("body")\n' "in a\n0\n1\nbody\nout a" || fails=$((fails+1))
run_case with_typed_list 'class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print("in", self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print("out", self.n)\ndef f(n: int) -> list[int]:\n    xs: list[int] = [n]\n    with G("a") as g:\n        return xs\na = f(3)\nb = [9, 9]\nprint(a, b)\n' "in a\nout a\n[3] [9, 9]" || fails=$((fails+1))
run_case augmented_index_once 'def t(x):\n    print("t", x)\n    return x\nxs = [1, 2]\nxs[t(1)] += t(5)\nprint(xs)\n' "t 1\nt 5\n[1, 7]" || fails=$((fails+1))
run_case augmented_nested_index_once 'def t(x):\n    print("t", x)\n    return x\nb = [[1, 2], [3, 4]]\nb[t(1)][t(0)] += t(10)\nprint(b)\n' "t 1\nt 0\nt 10\n[[1, 2], [13, 4]]" || fails=$((fails+1))
run_case augmented_pop_index 'q = [0, 1, 1]\nc = [0, 0]\nwhile len(q) > 0:\n    c[q.pop()] += 1\nprint(c, q)\n' "[1, 2] []" || fails=$((fails+1))
run_case augmented_attr_moves 'class P:\n    def __init__(self):\n        self.i = 0\n        self.xs = [10, 20]\n    def step(self):\n        self.i = 1\n        return 5\n    def go(self):\n        self.xs[self.i] += self.step()\np = P()\np.go()\nprint(p.xs, p.i)\n' "[15, 20] 1" || fails=$((fails+1))
run_case augmented_global_moves 'i = 0\nxs = [10, 20]\ndef step():\n    global i\n    i = 1\n    return 5\nxs[i] += step()\nprint(xs)\n' "[15, 20]" || fails=$((fails+1))
run_case return_alias_of_typed_list 'def g(n: int) -> list[int]:\n    xs: list[int] = [n]\n    y = xs\n    return y\na = g(3)\nb = [9, 9]\nprint(a, b)\n' "[3] [9, 9]" || fails=$((fails+1))
# __repr__ runs once (values from CPython).
run_case repr_once 'class R:\n    def __init__(self):\n        self.n = 0\n    def __repr__(self):\n        print("asked")\n        self.n = self.n + 1\n        return "R" * self.n\nr = R()\nprint(str([r]), repr(r), f"{(r, 1)}")\nprint([r])\n' 'asked\nasked\nasked\n[R] RR (RRR, 1)\nasked\n[RRRR]' || fails=$((fails+1))
run_case_trap repr_whole 'class R:\n    def __repr__(self):\n        print("asked")\n        return "R"\nr = R()\nprint({"a": r})\nprint("x", [r, (r, 1)], {1: [r]}, "y")\nclass B:\n    def __repr__(self):\n        raise ValueError("no repr")\nprint("before", [1, B()])\n' "asked\n{'a': R}\nx asked\nasked\n[R, (R, 1)] asked\n{1: [R]} y\nbefore \nValueError: no repr" || fails=$((fails+1))
run_case repr_grows 'class G:\n    def __init__(self):\n        self.n = 1\n    def __repr__(self):\n        self.n = self.n * 40\n        return "g" * self.n\ng = G()\nkeep = ["before"]\ns = str([g])\nafter = ["after"]\nprint(len(s), len(repr(g)), keep, after)\n' '42 1600 ['\''before'\''] ['\''after'\'']' || fails=$((fails+1))
run_case str_of_text 'a = "hi"\nb = str(a)\nb += "!"\nprint(a, b, str(12), str("é" * 40) == "é" * 40)\n' 'hi hi! 12 True' || fails=$((fails+1))
# Keys, and errors that name their class (values from CPython).
run_case hash_ok 'd = {}\nk = (1, (2, "a"))\nd[k] = 1\ns = {1, (2, 3)}\nprint(d[k], k in d, (2, 3) in s, {1} in s)\n' '1 True True False' || fails=$((fails+1))
run_case dict_literal 'def t(x):\n    print(x)\n    return x\nd = {t("a"): t(1), t("b"): t(2), t("a"): t(3)}\nprint(d, len(d))\n' 'a\n1\nb\n2\na\n3\n{'\''a'\'': 3, '\''b'\'': 2} 2' || fails=$((fails+1))
run_case dict_pop_default 'd = {1: "a", 2: [5]}\nprint(d.pop(9, 0), d.pop(1, 0), d)\nx = d.pop(2, [])\nprint(x, d, d.pop(2, [7]))\n' '0 a {2: [5]}\n[5] {} [7]' || fails=$((fails+1))
run_case set_any_iterable 's = {1, 2}\nprint(sorted(s.union([2, 3])), s.issubset([1, 2, 3]), s.issuperset((1,)))\n' '[1, 2, 3] True True' || fails=$((fails+1))
run_case_trap err_key_list 'd = {}\nk = [2]\nd[k] = 1\n' '\nTypeError: unhashable type: '\''list'\''' || fails=$((fails+1))
run_case_trap err_key_tuple 'k = (1, [2])\nprint({k: 1})\n' '\nTypeError: unhashable type: '\''list'\''' || fails=$((fails+1))
run_case_trap err_key_in 'd = {1: 1}\nk = [2]\nprint(k in d)\n' '\nTypeError: unhashable type: '\''list'\''' || fails=$((fails+1))
run_case_trap err_set_in 's = {1}\nk = [2]\nprint(k in s)\n' '\nTypeError: unhashable type: '\''list'\''' || fails=$((fails+1))
run_case_trap err_split_empty 's = ""\nprint("ab".split(s))\n' '\nValueError: empty separator' || fails=$((fails+1))
run_case_trap err_join_item 'def f(a):\n    return ",".join(a)\nprint(f(["a", 2]))\n' '\nTypeError: sequence item 1: expected str instance, int found' || fails=$((fails+1))
run_case_trap err_no_method 'def f(a):\n    return a.pop()\nprint(f([[1], "ab"][0]))\nprint(f([[1], "ab"][1]))\n' '1\n\nAttributeError: '\''str'\'' object has no attribute '\''pop'\''' || fails=$((fails+1))
run_case_trap err_method_few 'class A:\n    def m(self, x):\n        return x\ndef f(o):\n    return o.m()\nprint(f([1, A()][1]))\n' '\nTypeError: method called with the wrong number of arguments' || fails=$((fails+1))
run_case_trap err_update_int 'd = {1: 1}\ndef f(a):\n    d.update(a)\nf([{2: 2}, 5][1])\n' '\nTypeError: '\''int'\'' object is not iterable' || fails=$((fails+1))
# Numbers with no answer, and float powers (values from CPython).
run_case num_pow_digits 'for b in [2.45, 13.1, 9.81, 0.6]:\n    print(b ** 2, b ** 21, b ** -3)\nprint(10.0 ** -320, 2 ** -3)\n' '6.002500000000001 148760548.7272944 0.06799887801851268\n171.60999999999999 2.9019986680524635e+23 0.00044482185107275467\n96.23610000000001 6.684195673679901e+20 0.0010592365981633254\n0.36 2.193695064037784e-05 4.62962962962963\n1e-320 0.125' || fails=$((fails+1))
run_case num_pow_small_base 'n = 2000000001\nprint(1 ** n, (-1) ** n, (-1) ** (n + 1), 0 ** n)\n' '1 -1 1 0' || fails=$((fails+1))
run_case num_math_inf 'import math\nx = 1e308 * 10\nn = x - x\nprint(math.sqrt(x), math.exp(-x), math.log(x), math.sqrt(n), x ** 2, math.hypot(1.7e308, 1.7e308))\n' 'inf 0.0 inf nan inf inf' || fails=$((fails+1))
run_case num_shift_range 'print(1 << 30, -1 << 31, 0 << 99, 5 >> 40, -5 >> 40)\n' '1073741824 -2147483648 0 0 -1' || fails=$((fails+1))
run_case_trap num_err_sqrt 'import math\nx = -1.0\nprint(math.sqrt(x))\n' '\nValueError: math domain error' || fails=$((fails+1))
run_case_trap num_err_log 'import math\nx = 0\nprint(math.log(x))\n' '\nValueError: math domain error' || fails=$((fails+1))
run_case_trap num_err_asin 'import math\nx = 2\nprint(math.asin(x))\n' '\nValueError: math domain error' || fails=$((fails+1))
run_case_trap num_err_exp 'import math\nx = 1000\nprint(math.exp(x))\n' '\nOverflowError: math range error' || fails=$((fails+1))
run_case_trap num_err_mathpow 'import math\nx = 0\nprint(math.pow(x, -1))\n' '\nValueError: math domain error' || fails=$((fails+1))
run_case_trap num_err_zeropow 'x = 0\nn = -1\nprint(x ** n)\n' '\nZeroDivisionError: division by zero' || fails=$((fails+1))
run_case_trap num_err_intpow 'n = 31\nprint(2 ** n)\n' '\nOverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)' || fails=$((fails+1))
run_case_trap num_err_intinf 'x = 1e308 * 10\nprint(int(x))\n' '\nOverflowError: cannot convert float infinity to integer' || fails=$((fails+1))
run_case_trap num_err_intnan 'x = 1e308 * 10\nprint(round(x - x))\n' '\nValueError: cannot convert float NaN to integer' || fails=$((fails+1))
run_case_trap num_err_intbig 'x = 3e9\nprint(int(x))\n' '\nOverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)' || fails=$((fails+1))
run_case_trap num_err_shl 'n = 31\nprint(1 << n)\n' '\nOverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)' || fails=$((fails+1))
run_case_trap num_err_shiftneg 'n = -1\nprint(1 << n)\n' '\nValueError: negative shift count' || fails=$((fails+1))
run_case_trap num_err_complex 'x = -8.0\nprint(x ** 0.5)\n' '\nValueError: a negative number to a fractional power is a complex number, which isn'\''t supported here' || fails=$((fails+1))
# Loop variables, and variables read before they have a value (expected
# output from CPython).
run_case loopvar_after 'def f():\n    for i in range(3):\n        pass\n    for j in range(10, 0, -3):\n        pass\n    return i, j\nprint(f())\n' '(2, 1)' || fails=$((fails+1))
run_case loopvar_changed 'def f():\n    for i in range(4):\n        i += 1\n        print(i)\n    return i\nprint(f())\n' '1\n2\n3\n4\n4' || fails=$((fails+1))
run_case loopvar_empty 'def f():\n    i = 7\n    for i in range(0):\n        pass\n    return i\nprint(f())\n' '7' || fails=$((fails+1))
run_case loopvar_nested 'def f():\n    for i in range(2):\n        for i in range(3):\n            pass\n        print(i)\nf()\n' '2\n2' || fails=$((fails+1))
run_case loopvar_reused 'def f():\n    i = "a"\n    for i in range(2):\n        print(i)\n    i = "b"\n    return i\nprint(f())\n' '0\n1\nb' || fails=$((fails+1))
run_case loopvar_typed 'def f(xs: list[int]):\n    v = 9\n    for v in xs:\n        v = v * 2\n    return v\nprint(f([]), f([4]))\n' '9 8' || fails=$((fails+1))
run_case_trap unset_branch 'def f(a):\n    if a:\n        x = 1\n    return x\nprint(f(True))\nprint(f(False))\n' '1\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_typed 'def f(a: bool) -> float:\n    if a:\n        x: float = 1.5\n    return x\nprint(f(True))\nprint(f(False))\n' '1.5\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_loop 'def f(n):\n    for i in range(n):\n        pass\n    return i\nprint(f(3))\nprint(f(0))\n' '2\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_passed 'def g(v):\n    return 1\ndef f(a):\n    if a:\n        n = 0\n    return g(n)\nprint(f(True))\nprint(f(False))\n' '1\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_copied 'def f(a):\n    if a:\n        s = [1]\n    t = s\n    return 5\nprint(f(True))\nprint(f(False))\n' '5\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_added 'def f(a):\n    if a:\n        s = "a"\n    s += "b"\n    return s\nprint(f(True))\nprint(f(False))\n' 'ab\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_global 'def f():\n    return g\nprint("start")\nprint(f())\ng = 5\n' 'start\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case_trap unset_method 'class A:\n    def m(self):\n        return g + 1\na = A()\nprint("start")\nprint(a.m())\ng = 5\n' 'start\n\nNameError: a variable was used before it was given a value' || fails=$((fails+1))
run_case unset_every 'def f(a):\n    if a == 1:\n        x = "one"\n    elif a == 2:\n        x = "two"\n    else:\n        return "none"\n    return x\nprint(f(1), f(2), f(3))\n' 'one two none' || fails=$((fails+1))
run_case_trap file_missing 'f = open("no_such_file.txt")\nprint(f.read())\n' "\nFileNotFoundError: can't open 'no_such_file.txt' — it isn't one of this program's available files" || fails=$((fails+1))

# --- string case/strip methods (ASCII-only on every backend, by design —
# non-ASCII bytes pass through untouched; see runtime/src/lib.rs's
# str_case_shift) ---
run_case str_case_strip 's = "  Hello World  "\nprint(s.strip())\nprint(s.lstrip())\nprint(s.rstrip())\nprint("Hello World".upper())\nprint("Hello World".lower())\nprint("hELLO wORLD".capitalize())\nprint("hELLO wORLD".title())\n' 'Hello World\nHello World  \n  Hello World\nHELLO WORLD\nhello world\nHello world\nHello World' || fails=$((fails+1))
# split()/join() used to hang on native (the generic "unknown method" trap
# then looped, with zero output) — this is the regression guard.
run_case str_split_join 'print("  a  bb   c  ".split())\nprint("a,,b,".split(","))\nprint(", ".join(["a", "bb", "c"]))\n' "['a', 'bb', 'c']\n['a', '', 'b', '']\na, bb, c" || fails=$((fails+1))
# find/count/index/startswith/endswith/isdigit/isalpha/zfill/replace — same
# shape as split/join: used to hang on native (zero output), not error.
run_case str_find_etc 'print("abcabc".find("bc"))\nprint("abcabc".count("bc"))\nprint("abcabc".index("ca"))\nprint([1, 2, 3, 2].index(2))\nprint("hello".startswith("he"))\nprint("123".isdigit())\nprint("42".zfill(5))\nprint("abcabc".replace("a", "XY"))\n' '1\n2\n2\n1\nTrue\nTrue\n00042\nXYbcXYbc' || fails=$((fails+1))
# sort/reverse/extend/insert — same shape as the string methods above: used
# to hang on native (zero output), not error.
run_case list_sort_etc 'xs = [3, 1, 2]\nxs.sort()\nprint(xs)\nxs.reverse()\nprint(xs)\nxs.extend([9, 8])\nprint(xs)\nxs.insert(0, 99)\nprint(xs)\n' '[1, 2, 3]\n[3, 2, 1]\n[3, 2, 1, 9, 8]\n[99, 3, 2, 1, 9, 8]' || fails=$((fails+1))
# update/clear/setdefault/keys/values/items — same shape as the earlier
# method closures: these used to hang on native (zero output), not error.
run_case dict_update_etc 'd = {"a": 1}\nd.update({"b": 2})\nprint(d)\nprint(d.keys())\nprint(d.values())\nprint(d.items())\nprint(d.setdefault("c", 3))\nd.clear()\nprint(d)\n' "{'a': 1, 'b': 2}\n['a', 'b']\n[1, 2]\n[('a', 1), ('b', 2)]\n3\n{}" || fails=$((fails+1))

# First-class functions (monomorphic case): fnval.rs resolves each of these
# at compile time to a direct call, so nothing here exercises new runtime
# machinery — the case is that the REWRITE is correct on this backend too.
run_case fnval_alias 'def double(x):\n    return x * 2\ng = double\nprint(g(7))\n' '14' || fails=$((fails+1))
run_case fnval_callback 'def double(x):\n    return x * 2\ndef apply(f, x):\n    return f(x)\nprint(apply(double, 5))\n' '10' || fails=$((fails+1))

# sorted(xs, key=...): decorate-sort-undecorate, synthesized as ordinary
# Python AST (list/append/for) run through the normal statement compiler —
# only the sort-by-key step itself is a raw runtime call. live==0 here is
# the real test: it confirms the borrow around that call (and the reused
# pairs-list slot) doesn't leak or double-free.
run_case sortedkey_builtin "words = ['kiwi', 'fig', 'banana', 'ox']\nprint(sorted(words, key=len))\n" "['ox', 'fig', 'kiwi', 'banana']" || fails=$((fails+1))
run_case sortedkey_userdef 'def neg(x):\n    return 0 - x\nnums = [3, 1, 4, 1, 5]\nprint(sorted(nums, key=neg))\n' '[5, 4, 3, 1, 1]' || fails=$((fails+1))

# --- Mojo-bridge cases (docs/MOJO_BRIDGE.md Lane 1) --------------------------
# Every profile-ready bridge case must ALSO compile through the native
# backend and match CPython, so "valid Mojo too" and "runs on the board"
# stay the same set of programs. Expected output comes from CPython itself.
# `command -v` alone isn't enough: on Windows, `python3`/`python` can exist
# as the Microsoft Store's placeholder stub (a real file on PATH that prints
# an install nag and exits nonzero instead of running anything), so a
# present-but-dead candidate must be skipped, not trusted.
PY=""
for cand in python3 python; do
  if command -v "$cand" >/dev/null 2>&1 && "$cand" --version >/dev/null 2>&1; then
    PY="$cand"
    break
  fi
done
if [ -z "$PY" ]; then
  echo "SKIP: no working Python found — the Mojo-bridge oracle cases need a real interpreter."
fi
if [ -n "$PY" ]; then
  for bcase in tests/mojo_bridge/*.py; do
    bname="mojo_$(basename "$bcase" .py)"
    [[ "$bname" == mojo_not_* ]] && continue
    bwant=$(PYTHONIOENCODING=utf-8 "$PY" "$bcase" | tr -d '\r')
    bsrc=$(cat "$bcase")
    run_case "$bname" "$bsrc" "$bwant" || fails=$((fails+1))
  done
fi

# `raise`: the last line of CPython's traceback, then the halt.
run_case_trap raise_message 'print(1)\nraise ValueError("bad")\nprint(2)\n' '1\n\nValueError: bad' || fails=$((fails+1))
run_case_trap raise_bare_class 'raise ValueError\n' '\nValueError' || fails=$((fails+1))
run_case_trap raise_keyerror_repr 'raise KeyError("x")\n' "\nKeyError: 'x'" || fails=$((fails+1))
run_case_trap raise_in_function 'def check(n):\n    if n > 3:\n        raise ValueError("too big: " + str(n))\n    return n\nprint(check(2))\nprint(check(7))\nprint("never")\n' '2\n\nValueError: too big: 7' || fails=$((fails+1))

# The NumPy subset (stdlib/ndarray.py): each tests/numpy program must print
# its .out, which tools/check_numpy.py takes from real NumPy.
for ncase in tests/numpy/*.py; do
  nname="numpy_$(basename "$ncase" .py)"
  run_case "$nname" "$(cat "$ncase")" "$(cat "${ncase%.py}.out")" || fails=$((fails+1))
done

# The NumPy subset's errors (tests/numpy/errors): what NumPy prints, then
# the last line of its traceback, then the halt.
for ecase in tests/numpy/errors/*.py; do
  ename="numpy_error_$(basename "$ecase" .py)"
  run_case_trap "$ename" "$(cat "$ecase")" "$(cat "${ecase%.py}.out")" || fails=$((fails+1))
done

case_text() { sed 's/\\/\\\\/g' "$1" | tr -d '\r'; }

# Whole programs against what CPython prints (tests/native/NAME.out).
for pcase in tests/native/*.py; do
  run_case "program_$(basename "$pcase" .py)" "$(case_text "$pcase")" "$(case_text "${pcase%.py}.out")" || fails=$((fails+1))
done

# Errors and `try` (tests/exceptions): the first two folders print what CPython
# prints; `errors/` ends in an error nothing caught.
for tcase in tests/exceptions/*.py tests/exceptions/missing_errors/*.py; do
  run_case "try_$(basename "$tcase" .py)" "$(case_text "$tcase")" "$(case_text "${tcase%.py}.out")" || fails=$((fails+1))
done
for ecase in tests/exceptions/errors/*.py; do
  run_case_trap "try_error_$(basename "$ecase" .py)" "$(case_text "$ecase")" "$(case_text "${ecase%.py}.out")" || fails=$((fails+1))
done

finish
echo "---"
if [ "${#ORDER[@]}" -eq 0 ]; then
  echo "FAIL: no case ran"
  exit 1
fi
if [ "$fails" -eq 0 ]; then
  echo "all ${#ORDER[@]} native-run cases passed"
else
  echo "$fails case(s) FAILED"
fi
exit "$fails"
