"""Check stdlib/_slice.py against CPython's built-in slice.

    python tools/check_slice_class.py

The p2w `slice` class is written in Python (stdlib/_slice.py) and spliced
into programs that use slicing on their own classes. This compares it
with the real built-in, under CPython, on every combination of a grid of
start / stop / step values and sequence lengths: repr, indices() and ==,
and the ValueError for a step of zero.
"""

import importlib.util
import itertools
from pathlib import Path

SOURCE = Path(__file__).resolve().parents[1] / "stdlib" / "_slice.py"


def main():
    spec = importlib.util.spec_from_file_location("_slice", SOURCE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    ours = module.slice
    values = [None, -12, -5, -3, -1, 0, 1, 2, 3, 5, 12]
    steps = [None, -3, -2, -1, 1, 2, 3]
    checked = 0
    for a, b, c, length in itertools.product(values, values, steps, [0, 1, 4, 7]):
        want, got = slice(a, b, c), ours(a, b, c)
        assert repr(got) == repr(want), (repr(got), repr(want))
        assert got.indices(length) == want.indices(length), (a, b, c, length)
        assert got == ours(a, b, c) and not got == ours(a, b, 9)
        checked += 1
    try:
        ours(None, None, 0).indices(3)
        raise SystemExit("a step of zero should raise ValueError")
    except ValueError as e:
        assert str(e) == "slice step cannot be zero", e
    print(f"{checked} cases match CPython's slice, and a zero step raises its ValueError")


if __name__ == "__main__":
    main()
