"""Check the Python-to-Lean translation by running it (docs/VERIFY.md, plan step 1).

For each FILE: `p2w lean` translates it; the Lean must compile in the pinned
Lean version; then every translated function runs on the same inputs in
CPython, in p2w and in Lean (`#eval`), and the three must agree. Inputs where
Python raises ZeroDivisionError are counted, not compared: there Lean's
division returns a value by design, which is why the translation states a
not-zero obligation. The same for inputs a contract stops (AssertionError):
the translation reads `requires` and `ensures` as a theorem's hypothesis and
goal, and the definition itself is total.

Lean runs in WSL (Ubuntu-26.04), installed with elan; see docs/VERIFY.md.

    python tools/lean_diff.py [FILE ...]     (default: tests/lean/*.py)
"""

import inspect
import itertools
import os
import subprocess
import sys
from pathlib import Path

LEAN_VERSION = "4.36.0"
WSL = ["wsl", "-d", "Ubuntu-26.04", "--", "bash", "-lc"]
ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target" / "leandiff"
ENV = dict(os.environ, RUSTC_WRAPPER="", CARGO_BUILD_RUSTC_WRAPPER="")

WIDE = [-7, -3, -2, -1, 0, 1, 2, 3, 7, 100, 400, 1900, 2000, 2024]
NARROW = [-7, -2, -1, 0, 1, 3, 7]


def wsl_path(p: Path) -> str:
    s = str(p.resolve()).replace("\\", "/")
    return "/mnt/" + s[0].lower() + s[2:]


def p2w(*args: str) -> str:
    out = subprocess.run(
        ["cargo", "run", "-q", "--features", "run", "--bin", "p2w", "--", *args],
        cwd=ROOT, env=ENV, capture_output=True, text=True, encoding="utf-8",
    )
    return out.stdout


def lean(path: Path) -> tuple[int, str]:
    # The pinned toolchain by name (elan's `+`): the machine's default
    # moves on when a new Lean is released.
    pinned = f"lean +leanprover/lean4:v{LEAN_VERSION}"
    cmd = f"{pinned} --version && {pinned} '{wsl_path(path)}'"
    out = subprocess.run(WSL + [cmd], capture_output=True, text=True, encoding="utf-8")
    return out.returncode, out.stdout + out.stderr


def inputs(arity: int):
    pool = WIDE if arity <= 2 else NARROW
    return list(itertools.product(pool, repeat=arity))


def lean_arg(v: int) -> str:
    return f"({v})" if v < 0 else str(v)


def check(file: Path) -> int:
    source = file.read_text(encoding="utf-8")
    translation = p2w("lean", str(file))
    # A loop's helper (`sum_to.loop`) has no Python counterpart; the
    # function that calls it does.
    names = [
        l.split()[1]
        for l in translation.splitlines()
        if l.startswith("def ") and "." not in l.split()[1]
    ]
    refused = [l for l in translation.splitlines() if l.startswith("-- not translated")]
    if not names:
        print(f"{file.name}: nothing translated")
        return 1

    space: dict = {}
    if str(ROOT / "stdlib") not in sys.path:
        sys.path.insert(0, str(ROOT / "stdlib"))  # `from contracts import ...`
    exec(compile(source, str(file), "exec"), space)
    cases = []  # (function, args, CPython's answer or None when it raises)
    raised = 0
    stopped = 0
    for name in names:
        fn = space[name.strip("«»")]
        for args in inputs(len(inspect.signature(fn).parameters)):
            try:
                cases.append((name, args, fn(*args)))
            except ZeroDivisionError:
                raised += 1
            except AssertionError:
                stopped += 1

    OUT.mkdir(parents=True, exist_ok=True)
    stem = file.stem
    calls = [f"print({n.strip('«»')}({', '.join(map(str, a))}))" for n, a, _ in cases]
    (OUT / f"{stem}.py").write_text(source + "\n" + "\n".join(calls) + "\n", encoding="utf-8")
    evals = [f"#eval {n} {' '.join(map(lean_arg, a))}" for n, a, _ in cases]
    (OUT / f"{stem}.lean").write_text(translation + "\n" + "\n".join(evals) + "\n", encoding="utf-8")

    import json
    run = json.loads(p2w("run", "--fuel", "500000000", str(OUT / f"{stem}.py")))
    p2w_out = run.get("output", "").splitlines()
    code, lean_out = lean(OUT / f"{stem}.lean")
    lines = lean_out.splitlines()
    if not lines or LEAN_VERSION not in lines[0]:
        print(f"{file.name}: Lean {LEAN_VERSION} is pinned; found {lines[:1]}")
        return 1
    lean_vals = lines[1:]
    if code != 0:
        print(f"{file.name}: the translation doesn't compile in Lean:\n" + "\n".join(lean_vals[:20]))
        return 1

    bad = 0
    for i, (name, args, want) in enumerate(cases):
        got_p = p2w_out[i] if i < len(p2w_out) else "<missing>"
        got_l = lean_vals[i] if i < len(lean_vals) else "<missing>"
        if not (str(want) == got_p == got_l):
            bad += 1
            if bad <= 10:
                print(f"  {name}{args}: CPython {want}  p2w {got_p}  Lean {got_l}")
    print(
        f"{file.name}: {len(names)} functions, {len(cases)} cases, {bad} disagree; "
        f"{raised} inputs where Python raises ZeroDivisionError (not compared); "
        + (f"{stopped} inputs a contract stops (not compared); " if stopped else "")
        +
        f"{len(refused)} functions not translated"
    )
    return 1 if bad else 0


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8")  # ≤, ⊢ on a Windows console
    files = [Path(a) for a in sys.argv[1:]] or sorted((ROOT / "tests" / "lean").glob("*.py"))
    return max((check(f) for f in files), default=0)


if __name__ == "__main__":
    sys.exit(main())
