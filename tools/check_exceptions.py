"""Check tests/exceptions/*.out against CPython.

The programs say what `try` / `except` must do (docs/EXCEPTIONS.md); each
.out is what CPython prints (tools/cpython_corpus.py).

    py -3.12 tools/check_exceptions.py           # still matches?
    py -3.14 tools/check_exceptions.py           # and in a newer Python?
    py -3.14 tools/check_exceptions.py --bless   # rewrite them

Run both versions: CPython rewords its messages, and a program here must
not depend on one version's words. Programs in refused/ have no .out; this
only checks that they are valid Python.
"""

import os
import sys
import warnings

import cpython_corpus

CORPUS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "exceptions")

if __name__ == "__main__":
    # A `return` in `finally` is valid, and warns from 3.14 on.
    warnings.simplefilter("ignore", SyntaxWarning)
    for path in cpython_corpus.programs(os.path.join(CORPUS, "refused")):
        with open(path, encoding="utf-8") as f:
            compile(f.read(), path, "exec")
    cpython_corpus.check(
        [CORPUS, os.path.join(CORPUS, "missing_errors")],
        os.path.join(CORPUS, "errors"),
        f"CPython {sys.version.split()[0]}",
    )
