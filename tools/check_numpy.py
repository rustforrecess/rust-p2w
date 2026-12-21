"""Check tests/numpy/*.out against real NumPy.

Each tests/numpy/NAME.py is an ordinary NumPy program; NAME.out is what it
prints under CPython with real NumPy installed (tools/cpython_corpus.py).
The programs in tests/numpy/errors end in an uncaught error.

    python tools/check_numpy.py           # every .out still matches NumPy?
    python tools/check_numpy.py --bless   # rewrite them from NumPy

Run it after adding a program, and after upgrading NumPy (a change in
NumPy's printing would show up here first).
"""

import os

import numpy

import cpython_corpus

CORPUS = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "numpy")

if __name__ == "__main__":
    cpython_corpus.check([CORPUS], os.path.join(CORPUS, "errors"), f"NumPy {numpy.__version__}")
