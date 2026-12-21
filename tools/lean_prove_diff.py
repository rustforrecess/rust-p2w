"""Check `p2w prove` against real Lean (docs/VERIFY.md, plan step 3).

Every file is checked by both. They must give the same verdict, and where
both accept it, print exactly the same output (`trace_state` goal states and
`#eval` values): the in-browser checker shows what Lean would show.

The corpus: tests/lean/proofs/*.lean as they are, and for each
tests/lean/NAME.py with a NAME.proofs.lean beside it, `p2w lean NAME.py`
followed by those proofs, so the translator and the checker are tested
together. And each lesson, tests/lean/lessons/NAME/: `p2w lean NAME.py`
followed by each of its pages (*.lean) on its own, since a lesson has pages
meant to fail.

Lean runs in WSL (Ubuntu-26.04), installed with elan; see docs/VERIFY.md.

    python tools/lean_prove_diff.py
"""

import os
import subprocess
import sys
from pathlib import Path

LEAN_VERSION = "4.36.0"
WSL = ["wsl", "-d", "Ubuntu-26.04", "--", "bash", "-lc"]
ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "target" / "leandiff"
ENV = dict(os.environ, RUSTC_WRAPPER="", CARGO_BUILD_RUSTC_WRAPPER="")


def wsl_path(p: Path) -> str:
    s = str(p.resolve()).replace("\\", "/")
    return "/mnt/" + s[0].lower() + s[2:]


def p2w(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["cargo", "run", "-q", "--bin", "p2w", "--", *args],
        cwd=ROOT, env=ENV, capture_output=True, text=True, encoding="utf-8",
    )


def lean(path: Path) -> tuple[int, str]:
    # The pinned toolchain by name (elan's `+`): the machine's default
    # moves on when a new Lean is released.
    pinned = f"lean +leanprover/lean4:v{LEAN_VERSION}"
    cmd = f"{pinned} --version && {pinned} '{wsl_path(path)}'"
    out = subprocess.run(WSL + [cmd], capture_output=True, text=True, encoding="utf-8")
    return out.returncode, out.stdout


def corpus() -> list[Path]:
    OUT.mkdir(parents=True, exist_ok=True)
    files = sorted((ROOT / "tests" / "lean" / "proofs").glob("*.lean"))
    for proofs in sorted((ROOT / "tests" / "lean").glob("*.proofs.lean")):
        py = proofs.with_name(proofs.name.replace(".proofs.lean", ".py"))
        combined = OUT / proofs.name.replace(".proofs.lean", ".combined.lean")
        combined.write_text(
            p2w("lean", str(py)).stdout + "\n" + proofs.read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        files.append(combined)
    for lesson in sorted((ROOT / "tests" / "lean" / "lessons").iterdir()):
        py = lesson / (lesson.name + ".py")
        defs = p2w("lean", str(py)).stdout
        for page in sorted(lesson.glob("*.lean")):
            combined = OUT / f"{lesson.name}_{page.name}"
            combined.write_text(defs + "\n" + page.read_text(encoding="utf-8"), encoding="utf-8")
            files.append(combined)
    return files


def main() -> int:
    sys.stdout.reconfigure(encoding="utf-8")  # ≤, ⊢ on a Windows console
    bad = 0
    for f in corpus():
        code, out = lean(f)
        lines = out.splitlines()
        if not lines or LEAN_VERSION not in lines[0]:
            print(f"{f.name}: Lean {LEAN_VERSION} is pinned; found {lines[:1]}")
            return 1
        lean_out = "\n".join(lines[1:])
        mine = p2w("prove", str(f))
        lean_ok, mine_ok = code == 0, mine.returncode == 0
        if lean_ok != mine_ok:
            bad += 1
            print(f"{f.name}: Lean {'accepts' if lean_ok else 'rejects'}, p2w prove "
                  f"{'accepts' if mine_ok else 'rejects'}")
            print("  Lean: " + "\n  ".join(lean_out.splitlines()[:12]))
            print("  p2w:  " + "\n  ".join(mine.stderr.splitlines()[:12]))
            continue
        if lean_ok and lean_out.rstrip("\n") != mine.stdout.rstrip("\n"):
            bad += 1
            print(f"{f.name}: both accept, but the output differs")
            for i, (a, b) in enumerate(zip(lean_out.splitlines(), mine.stdout.splitlines())):
                if a != b:
                    print(f"  line {i + 1}:\n    Lean: {a}\n    p2w:  {b}")
                    break
            else:
                print(f"  Lean has {len(lean_out.splitlines())} lines, p2w {len(mine.stdout.splitlines())}")
            continue
        verdict = "both accept, same output" if lean_ok else "both reject"
        why = "" if lean_ok else "  (p2w: " + mine.stderr.splitlines()[0] + ")"
        print(f"{f.name}: {verdict}{why}")
    print(f"{bad} disagreement(s)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
