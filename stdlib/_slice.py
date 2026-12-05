"""The `slice` built-in, written in Python.

`a[1:3]` and `a[:, j]` hand a slice to a class's __getitem__ and
__setitem__, as in CPython. p2w writes slice here, as a class, rather than
as a new kind of value in each backend, so printing, attributes,
isinstance and == work on every surface with no backend code of their own.
src/modules.rs splices it into a program that can use it, under the name
`slice`. It is not a module a program imports.

Calls arrive normalised by the compiler: slice(stop) as
slice(None, stop, None), and slice(start, stop) with a step of None.
CPython can import this file too, and the behaviour is checked against
its own built-in slice (tests/slice_class.rs).
"""


class slice:
    def __init__(self, start, stop, step):
        self.start = start
        self.stop = stop
        self.step = step

    def __repr__(self):
        return "slice(" + repr(self.start) + ", " + repr(self.stop) + ", " + repr(self.step) + ")"

    def __eq__(self, other):
        return (
            isinstance(other, slice)
            and self.start == other.start
            and self.stop == other.stop
            and self.step == other.step
        )

    def indices(self, length):
        # CPython's slice.indices: the (start, stop, step) a sequence of
        # `length` items would use, every bound clamped into range.
        step = 1
        if self.step is not None:
            step = self.step
        if step == 0:
            # A step of zero raises CPython's own ValueError, with its
            # words ("slice step cannot be zero"): slicing does that.
            step = [][::0]
        lower = 0
        upper = length
        if step < 0:
            lower = -1
            upper = length - 1
        if self.start is None:
            start = lower
            if step < 0:
                start = upper
        else:
            start = self.start
            if start < 0:
                start = start + length
                if start < lower:
                    start = lower
            elif start > upper:
                start = upper
        if self.stop is None:
            stop = upper
            if step < 0:
                stop = lower
        else:
            stop = self.stop
            if stop < 0:
                stop = stop + length
                if stop < lower:
                    stop = lower
            elif stop > upper:
                stop = upper
        return (start, stop, step)
