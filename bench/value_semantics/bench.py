"""Value-semantics benchmark: every program in this folder through the
native build (emit_ll, clang -O2, the real p2w-rt runtime with its 64 KB
arena), checked against CPython's output, timed best of 5, with
allocation and peak-live counts.

usage (from the rust-p2w crate root):  python -I bench/value_semantics/bench.py

Needs LLVM's clang: $CLANG, else C:/Program Files/LLVM/bin/clang.exe on
Windows, else `clang` on PATH.
"""
import os
import re
import shutil
import subprocess
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))
crate = os.path.dirname(os.path.dirname(here))
out = os.path.join(crate, "target", "bench_value_semantics")
os.makedirs(out, exist_ok=True)
env = dict(os.environ, RUSTC_WRAPPER="", CARGO_BUILD_RUSTC_WRAPPER="")

clang = os.environ.get("CLANG")
if not clang:
    win = "C:/Program Files/LLVM/bin/clang.exe"
    clang = win if os.path.exists(win) else shutil.which("clang")
assert clang, "LLVM clang not found; set CLANG"

# The runtime, built as the run oracle builds it.
subprocess.run(
    ["cargo", "rustc", "--manifest-path", "runtime/Cargo.toml", "--release",
     "--crate-type", "staticlib", "--", "-C", "panic=abort"],
    cwd=crate, env=env, check=True, capture_output=True,
)
meta = subprocess.run(
    ["cargo", "metadata", "--manifest-path", "runtime/Cargo.toml", "--format-version", "1", "--no-deps"],
    cwd=crate, env=env, check=True, capture_output=True, text=True,
).stdout
target = re.search(r'"target_directory":"([^"]*)"', meta).group(1).replace("\\\\", "/")
lib = os.path.join(target, "release", "p2w_rt.lib" if os.name == "nt" else "libp2w_rt.a")
assert os.path.exists(lib), lib

# The run oracle's C shim (tools/native_run.sh), plus a peak-live readout
# and a flush per character, so an "out of memory" message shows up: on
# native a trap prints its message and halts, as on a board.
script = open(os.path.join(crate, "tools", "native_run.sh"), encoding="utf-8").read()
m = re.search(r"cat > \"\$OUT/putc\.c\" <<'EOF'\n(.*?)\nEOF\n", script, re.S)
assert m, "the C shim moved in tools/native_run.sh"
shim = m.group(1) + "\n"
for a, b in [
    ("extern int p2w_allocs(void);\n", "extern int p2w_allocs(void);\nextern int p2w_peak(void);\n"),
    ('  fprintf(stderr, "P2W_ALLOCS=%d\\n", p2w_allocs());\n',
     '  fprintf(stderr, "P2W_ALLOCS=%d\\n", p2w_allocs());\n  fprintf(stderr, "P2W_PEAK=%d\\n", p2w_peak());\n'),
    ("void p2w_putc(unsigned char c) { putchar(c); }",
     "void p2w_putc(unsigned char c) { putchar(c); fflush(stdout); }"),
]:
    assert shim.count(a) == 1, a
    shim = shim.replace(a, b)
shim_c = os.path.join(out, "shim.c")
open(shim_c, "w", encoding="utf-8").write(shim)

rows = []
for name in sorted(f for f in os.listdir(here) if f.endswith(".py") and f != "bench.py"):
    src = os.path.join(here, name)
    stem = name[:-3]
    want = subprocess.run([sys.executable, "-I", src], capture_output=True, text=True, check=True).stdout
    with open(src, "rb") as f:
        ll = subprocess.run(
            ["cargo", "run", "-q", "--release", "--example", "emit_ll"],
            cwd=crate, env=env, stdin=f, capture_output=True, check=True,
        ).stdout
    llf = os.path.join(out, stem + ".ll")
    open(llf, "wb").write(ll)
    exe = os.path.join(out, stem + ".exe")
    subprocess.run([clang, "-O2", "-Wno-override-module", llf, shim_c, lib, "-o", exe],
                   env=env, check=True, capture_output=True)
    best = None
    for _ in range(5):
        t0 = time.perf_counter()
        try:
            r = subprocess.run([exe], capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired as t:
            got = t.stdout.decode() if isinstance(t.stdout, bytes) else (t.stdout or "")
            r = subprocess.CompletedProcess([exe], -1, got, "timed out: halted after a trap?")
            best = None
            break
        dt = time.perf_counter() - t0
        best = dt if best is None else min(best, dt)
    got = r.stdout.replace("\r", "")
    stats = dict(re.findall(r"P2W_(\w+)=(-?\d+)", r.stderr))
    ok = got == want and r.returncode == 0
    rows.append((stem, ok, best, stats.get("ALLOCS"), stats.get("PEAK"), stats.get("LIVE"),
                 got.strip(), "" if ok else r.stderr.strip()))

print(f"{'program':26} {'same as CPython':>15} {'best of 5':>10} {'allocs':>9} {'peak live':>9} {'live at end':>11}")
for stem, ok, t, a, p, live, got, err in rows:
    ms = f"{t * 1000:8.1f}ms" if t is not None else "       -  "
    print(f"{stem:26} {('yes' if ok else 'NO'):>15} {ms} {str(a):>9} {str(p):>9} {str(live):>11}   -> {got}")
    if err:
        print("   ", err[:300])
