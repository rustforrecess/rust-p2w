"""Programs whose expected output comes from CPython.

Each NAME.py in a folder has a NAME.out holding what CPython prints for it.
The Rust tests and tools/native_run.sh compare p2w with those files, so they
need no Python. check_numpy.py and check_exceptions.py use this module to
check the files, or to write them with --bless.

A program in a folder of errors ends in an uncaught error. Its .out is what
it prints, then a blank line and the last line of CPython's traceback, which
is how p2w shows an uncaught error.
"""

import os
import subprocess
import sys


def output(path, ends_in_error=False):
    env = dict(os.environ, PYTHONIOENCODING="utf-8")
    done = subprocess.run(
        [sys.executable, "-I", path],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
    out = done.stdout.replace("\r\n", "\n")
    if ends_in_error:
        if done.returncode == 0:
            sys.exit(f"{path} should end in an error, but ran to the end")
        last = done.stderr.replace("\r\n", "\n").rstrip("\n").split("\n")[-1]
        return out + "\n" + last + "\n"
    if done.returncode != 0:
        sys.exit(f"{path} failed under CPython:\n{done.stderr}")
    return out


def programs(folder):
    return [os.path.join(folder, n) for n in sorted(os.listdir(folder)) if n.endswith(".py")]


def check(folders, errors, against):
    """Check or bless every program, then exit. `against` names the oracle."""
    bless = "--bless" in sys.argv[1:]
    stale = 0
    cases = [(p, False) for folder in folders for p in programs(folder)]
    cases += [(p, True) for p in programs(errors)]
    for path, ends_in_error in cases:
        name = os.path.basename(path)[:-3]
        out_path = path[:-3] + ".out"
        want = output(path, ends_in_error)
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
            print(f"wrote {name}.out")
        else:
            print(f"STALE {name}.out (rerun with --bless)")
            stale += 1
    print(f"{against}: {'ok' if stale == 0 else f'{stale} stale'}")
    sys.exit(1 if stale else 0)
