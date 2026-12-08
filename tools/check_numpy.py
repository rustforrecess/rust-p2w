"""Check tests/numpy/*.out against real NumPy.

Each tests/numpy/NAME.py is an ordinary NumPy program; NAME.out is what it
prints under CPython with real NumPy installed. The Rust tests
(tests/numpy_subset.rs) and tools/native_run.sh compare p2w's output with
those files on every surface, so they need no NumPy. This script is where
the files come from:

    python tools/check_numpy.py           # every .out still matches NumPy?
    python tools/check_numpy.py --bless   # rewrite them from NumPy

Run it after adding a program, and after upgrading NumPy (a change in
NumPy's printing would show up here first).

tests/numpy/errors/NAME.py are programs that end in an uncaught error. Their
.out is what they print, then a blank line and the last line of NumPy's
traceback, which is how p2w shows an uncaught error.
"""

import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
CORPUS = os.path.join(HERE, "..", "tests", "numpy")


def numpy_output(path, ends_in_error=False):
    env = dict(os.environ, PYTHONIOENCODING="utf-8")
    done = subprocess.run(
        [sys.executable, "-I", path], capture_output=True, text=True, env=env, check=False
    )
    out = done.stdout.replace("\r\n", "\n")
    if ends_in_error:
        if done.returncode == 0:
            sys.exit(f"{path} should end in an error, but ran to the end under NumPy")
        last = done.stderr.replace("\r\n", "\n").rstrip("\n").split("\n")[-1]
        return out + "\n" + last + "\n"
    if done.returncode != 0:
        sys.exit(f"{path} failed under CPython + NumPy:\n{done.stderr}")
    return out


def main():
    import numpy

    bless = "--bless" in sys.argv[1:]
    stale = 0
    errors = os.path.join(CORPUS, "errors")
    programs = [(os.path.join(CORPUS, n), False) for n in sorted(os.listdir(CORPUS))]
    programs += [(os.path.join(errors, n), True) for n in sorted(os.listdir(errors))]
    for path, ends_in_error in programs:
        name = os.path.basename(path)
        if not name.endswith(".py"):
            continue
        out_path = path[:-3] + ".out"
        want = numpy_output(path, ends_in_error)
        have = None
        if os.path.exists(out_path):
            # A Windows checkout may have turned the newlines into CRLF.
            with open(out_path, encoding="utf-8", newline="") as f:
                have = f.read().replace("\r\n", "\n")
        if have == want:
            continue
        if bless:
            with open(out_path, "w", encoding="utf-8", newline="\n") as f:
                f.write(want)
            print(f"wrote {name[:-3]}.out")
        else:
            print(f"STALE {name[:-3]}.out (rerun with --bless)")
            stale += 1
    print(f"NumPy {numpy.__version__}: {'ok' if stale == 0 else f'{stale} stale'}")
    sys.exit(1 if stale else 0)


if __name__ == "__main__":
    main()
