"""A subset of NumPy's API, written in p2w Python (docs/NDARRAY.md).

Programs write `import numpy as np`, the code they will write in any real
course. src/modules.rs splices THIS file in under the name `numpy`; the file
is called ndarray.py so that it never shadows real NumPy. Under CPython the
same program imports real NumPy, and that is the oracle this file is checked
against (tools/check_numpy.py, tests/numpy/): results and printed output
must match.

An array is NumPy's own model, small enough to read: one flat list of
numbers (the buffer), a shape, and strides (how far to step through the
buffer for each axis). Indexing a row or taking .T makes a VIEW, a new shape
and strides over the same buffer, so writing through it changes the
original, as in NumPy. Arrays have one or two axes, and hold int64 ("i") or
float64 ("f") numbers.
"""

import math


class ndarray:
    def __init__(self, data, shape, strides, offset, kind):
        self.data = data        # the buffer: a flat list, shared by views
        self.shape = shape      # a tuple, (n,) or (rows, cols)
        self.strides = strides  # buffer steps per axis, in items
        self.offset = offset    # where item 0 sits in the buffer
        self.kind = kind        # "i" int64, "f" float64

    @property
    def ndim(self):
        return len(self.shape)

    @property
    def size(self):
        if len(self.shape) == 1:
            return self.shape[0]
        return self.shape[0] * self.shape[1]

    @property
    def T(self):
        if len(self.shape) == 1:
            return self
        return ndarray(
            self.data,
            (self.shape[1], self.shape[0]),
            (self.strides[1], self.strides[0]),
            self.offset,
            self.kind,
        )

    def _values(self):
        # Every item in reading order (row by row).
        out = []
        if len(self.shape) == 1:
            for i in range(self.shape[0]):
                out.append(self.data[self.offset + i * self.strides[0]])
        else:
            for i in range(self.shape[0]):
                for j in range(self.shape[1]):
                    out.append(self.data[self.offset + i * self.strides[0] + j * self.strides[1]])
        return out

    def __len__(self):
        return self.shape[0]

    def __iter__(self):
        items = []
        for i in range(self.shape[0]):
            items.append(self[i])
        return iter(items)

    def _axis(self, k, axis):
        # An index on one axis: (start, count, step), negatives counted
        # from the end, as NumPy does.
        n = self.shape[axis]
        if isinstance(k, slice):
            start, stop, step = k.indices(n)
            count = 0
            if step > 0 and stop > start:
                count = (stop - start + step - 1) // step
            if step < 0 and stop < start:
                count = (start - stop - step - 1) // (-step)
            return (start, count, step)
        i = k
        if i < 0:
            i = i + n
        if i < 0 or i >= n:
            # NumPy's words, which name the index as written, the axis and
            # its size.
            _index_error(k, axis, n)
        return (i, -1, 0)

    def _view(self, key):
        # The view `key` selects: a tuple of per-axis (start, count, step),
        # where count -1 means a single index that removes the axis.
        if not isinstance(key, tuple):
            key = (key,)
        offset = self.offset
        shape = []
        strides = []
        for axis in range(len(self.shape)):
            if axis < len(key):
                start, count, step = self._axis(key[axis], axis)
            else:
                start, count, step = (0, self.shape[axis], 1)
            offset = offset + start * self.strides[axis]
            if count >= 0:
                shape.append(count)
                strides.append(step * self.strides[axis])
        return (offset, shape, strides)

    def __getitem__(self, key):
        offset, shape, strides = self._view(key)
        if len(shape) == 0:
            return self.data[offset]
        return ndarray(self.data, tuple(shape), tuple(strides), offset, self.kind)

    def __setitem__(self, key, value):
        offset, shape, strides = self._view(key)
        if len(shape) == 0:
            self.data[offset] = _store(value, self.kind)
            return
        target = ndarray(self.data, tuple(shape), tuple(strides), offset, self.kind)
        n = len(shape)
        if isinstance(value, ndarray):
            source = value._values()
        else:
            source = []
            for i in range(target.size):
                source.append(value)
        k = 0
        if n == 1:
            for i in range(shape[0]):
                self.data[offset + i * strides[0]] = _store(source[k], self.kind)
                k = k + 1
        else:
            for i in range(shape[0]):
                for j in range(shape[1]):
                    self.data[offset + i * strides[0] + j * strides[1]] = _store(source[k], self.kind)
                    k = k + 1

    # Arithmetic, item by item. A plain number on either side is used
    # against every item ("broadcast").
    def __add__(self, other):
        return _binary(self, other, "+")

    def __radd__(self, other):
        return _binary(other, self, "+")

    def __sub__(self, other):
        return _binary(self, other, "-")

    def __rsub__(self, other):
        return _binary(other, self, "-")

    def __mul__(self, other):
        return _binary(self, other, "*")

    def __rmul__(self, other):
        return _binary(other, self, "*")

    def __truediv__(self, other):
        return _binary(self, other, "/")

    def __rtruediv__(self, other):
        return _binary(other, self, "/")

    def __pow__(self, other):
        return _binary(self, other, "**")

    def __rpow__(self, other):
        return _binary(other, self, "**")

    def __neg__(self):
        return _binary(0, self, "-")

    def __matmul__(self, other):
        return dot(self, other)

    def dot(self, other):
        return dot(self, other)

    def sum(self):
        return sum(self)

    def mean(self):
        return mean(self)

    def max(self):
        return max(self)

    def min(self):
        return min(self)

    def argmax(self):
        return argmax(self)

    def cumsum(self):
        return cumsum(self)

    def copy(self):
        return copy(self)

    def tolist(self):
        if len(self.shape) == 1:
            return self._values()
        out = []
        for i in range(self.shape[0]):
            out.append(self[i]._values())
        return out

    def __str__(self):
        return _format(self, " ", "")

    def __repr__(self):
        return "array(" + _format(self, ", ", "array(") + ")"


def _index_error(k, axis, n):
    raise IndexError(
        "index " + str(k) + " is out of bounds for axis " + str(axis) + " with size " + str(n)
    )


def _store(value, kind):
    if kind == "f":
        return float(value)
    if kind == "b":
        return bool(value)
    return int(value)


def _kind_of(value):
    if isinstance(value, ndarray):
        return value.kind
    if isinstance(value, float):
        return "f"
    return "i"


def _new(values, shape, kind):
    # A fresh array that owns its buffer, laid out row by row.
    strides = (1,)
    if len(shape) == 2:
        strides = (shape[1], 1)
    return ndarray(values, shape, strides, 0, kind)


def _apply(x, y, op):
    if op == "+":
        return x + y
    if op == "-":
        return x - y
    if op == "*":
        return x * y
    if op == "/":
        return x / y
    if op == "max":
        return _larger(x, y)
    if op == "min":
        return _smaller(x, y)
    return _power(x, y)


# The larger and the smaller of two numbers, as NumPy picks them: nan if
# either is nan, and the second when they are equal (so 0.0 and -0.0 give
# whichever came second).

def _larger(x, y):
    if x != x:
        return x
    return x if x > y else y


def _smaller(x, y):
    if x != x:
        return x
    return x if x < y else y


# NumPy answers nan or inf where Python's own math raises an error, so the
# cases Python refuses are answered here first.

_INF = 1e308 * 10.0
_NAN = _INF - _INF


def _power(x, y):
    if not (isinstance(x, float) or isinstance(y, float)):
        return x ** y
    x = float(x)
    y = float(y)
    if x == 0.0 and y < 0.0:
        return _INF
    if x < 0.0 and math.isfinite(x) and math.isfinite(y) and y % 1.0 != 0.0:
        return _NAN
    if x == 0.0 or not math.isfinite(x) or not math.isfinite(y):
        return x ** y
    # Past the largest float: log gives the size of the answer.
    size = y * math.log(math.fabs(x))
    if size > 709.7827:
        half = math.fabs(x) ** (y / 2.0) if size < 1400.0 else _INF
        if not math.isfinite(half * half):
            return -_INF if x < 0.0 and y % 2.0 == 1.0 else _INF
    return x ** y


def _binary(a, b, op):
    kind = "i"
    if op == "/" or _kind_of(a) == "f" or _kind_of(b) == "f":
        kind = "f"
    elif (op == "max" or op == "min") and _kind_of(a) == "b" and _kind_of(b) == "b":
        kind = "b"
    shape = (0,)
    xs = []
    ys = []
    if isinstance(a, ndarray):
        shape = a.shape
        xs = a._values()
    if isinstance(b, ndarray):
        if isinstance(a, ndarray) and a.shape != b.shape:
            _shape_error(a.shape, b.shape)
        shape = b.shape
        ys = b._values()
    n = shape[0]
    if len(shape) == 2:
        n = shape[0] * shape[1]
    out = []
    for k in range(n):
        x = a
        if isinstance(a, ndarray):
            x = xs[k]
        y = b
        if isinstance(b, ndarray):
            y = ys[k]
        out.append(_store(_apply(x, y, op), kind))
    return _new(out, shape, kind)


def _shape_text(s):
    # NumPy writes shapes without spaces: (3,) and (2,3).
    if len(s) == 1:
        return "(" + str(s[0]) + ",)"
    return "(" + str(s[0]) + "," + str(s[1]) + ")"


def _could_broadcast(s1, s2):
    # NumPy's rule: line the shapes up from the right; each pair of sizes
    # must be equal, or one of them 1.
    i = len(s1) - 1
    j = len(s2) - 1
    while i >= 0 and j >= 0:
        if s1[i] != s2[j] and s1[i] != 1 and s2[j] != 1:
            return False
        i = i - 1
        j = j - 1
    return True


def _shape_error(s1, s2):
    if _could_broadcast(s1, s2):
        # NumPy would combine these (a row against a matrix, say); this
        # subset only combines equal shapes, or an array and a number.
        raise NotImplementedError(
            "combining shapes " + _shape_text(s1) + " and " + _shape_text(s2)
            + " (broadcasting) isn't supported here yet"
        )
    raise ValueError(
        "operands could not be broadcast together with shapes "
        + _shape_text(s1) + " " + _shape_text(s2) + " "
    )


# Making arrays.

def array(obj):
    if isinstance(obj, ndarray):
        return copy(obj)
    kind = "i"
    values = []
    if len(obj) > 0 and isinstance(obj[0], list):
        for row in obj:
            for v in row:
                values.append(v)
        shape = (len(obj), len(obj[0]))
    else:
        for v in obj:
            values.append(v)
        shape = (len(obj),)
    for v in values:
        if isinstance(v, float):
            kind = "f"
    stored = []
    for v in values:
        stored.append(_store(v, kind))
    return _new(stored, shape, kind)


def _filled(shape, value):
    if isinstance(shape, int):
        shape = (shape,)
    n = shape[0]
    if len(shape) == 2:
        n = shape[0] * shape[1]
    values = []
    for i in range(n):
        values.append(value)
    return _new(values, shape, "f")


def zeros(shape):
    return _filled(shape, 0.0)


def ones(shape):
    return _filled(shape, 1.0)


def eye(n):
    a = _filled((n, n), 0.0)
    for i in range(n):
        a.data[i * n + i] = 1.0
    return a


def arange(start, stop=None, step=1):
    if stop is None:
        stop = start
        start = 0
    kind = "i"
    if isinstance(start, float) or isinstance(stop, float) or isinstance(step, float):
        kind = "f"
    n = math.ceil((stop - start) / step)
    if n < 0:
        n = 0
    values = []
    for i in range(n):
        values.append(_store(start + i * step, kind))
    return _new(values, (n,), kind)


def linspace(start, stop, num=50):
    # NumPy's own arithmetic: item i is i * step + start, and the last
    # item is exactly `stop`.
    values = []
    step = (stop - start) / (num - 1) if num > 1 else 0.0
    for i in range(num):
        values.append(i * step + start)
    if num > 1:
        values[num - 1] = float(stop)
    return _new(values, (num,), "f")


def copy(a):
    return _new(a._values(), a.shape, a.kind)


# Functions applied to every item.

def _math(v, f):
    if f == "sqrt":
        return _NAN if v < 0 else math.sqrt(v)
    if f == "sin":
        return math.sin(v) if math.isfinite(v) else _NAN
    if f == "cos":
        return math.cos(v) if math.isfinite(v) else _NAN
    if f == "exp":
        # The largest float whose exp is a float.
        if v > 709.782712893384 and math.isfinite(v):
            return _INF
        return math.exp(v)
    if v == 0:
        return -_INF
    return _NAN if v < 0 else math.log(v)


def _each(a, f):
    if not isinstance(a, ndarray):
        return _math(a, f)
    out = []
    for v in a._values():
        out.append(_math(v, f))
    return _new(out, a.shape, "f")


def sqrt(a):
    return _each(a, "sqrt")


def sin(a):
    return _each(a, "sin")


def cos(a):
    return _each(a, "cos")


def exp(a):
    return _each(a, "exp")


def log(a):
    return _each(a, "log")


def abs(a):
    if not isinstance(a, ndarray):
        return a if a >= 0 else -a
    out = []
    for v in a._values():
        out.append(v if v >= 0 else -v)
    return _new(out, a.shape, a.kind)


def _pick(a, b, op):
    if isinstance(a, ndarray) or isinstance(b, ndarray):
        return _binary(a, b, op)
    v = _apply(a, b, op)
    if isinstance(a, float) or isinstance(b, float):
        return float(v)
    return v


def maximum(a, b):
    # The larger of each pair of items, or of each item and one number.
    return _pick(a, b, "max")


def minimum(a, b):
    return _pick(a, b, "min")


def _flat(a):
    if isinstance(a, ndarray):
        return a._values()
    return [a]


def outer(a, b):
    # A table: every item of a times every item of b, one row for each
    # item of a. A matrix is read row by row first, as NumPy does.
    kind = "f" if _kind_of(a) == "f" or _kind_of(b) == "f" else "i"
    xs = _flat(a)
    ys = _flat(b)
    out = []
    for x in xs:
        for y in ys:
            out.append(_store(x * y, kind))
    return _new(out, (len(xs), len(ys)), kind)


pi = math.pi
e = math.e


# Reductions over every item.

def _pairwise(xs, lo, n):
    # NumPy's float sum: blocks of 8 running totals, halves above 128
    # items, so the rounding matches NumPy's to the last bit.
    if n < 8:
        r = -0.0
        for i in range(lo, lo + n):
            r = r + xs[i]
        return r
    if n <= 128:
        r = [xs[lo], xs[lo + 1], xs[lo + 2], xs[lo + 3],
             xs[lo + 4], xs[lo + 5], xs[lo + 6], xs[lo + 7]]
        i = 8
        while i < n - n % 8:
            for k in range(8):
                r[k] = r[k] + xs[lo + i + k]
            i = i + 8
        res = ((r[0] + r[1]) + (r[2] + r[3])) + ((r[4] + r[5]) + (r[6] + r[7]))
        while i < n:
            res = res + xs[lo + i]
            i = i + 1
        return res
    n2 = n // 2
    n2 = n2 - n2 % 8
    return _pairwise(xs, lo, n2) + _pairwise(xs, lo + n2, n - n2)


def sum(a):
    xs = a._values()
    if a.kind != "f":
        t = 0
        for v in xs:
            t = t + v
        return t
    return _pairwise(xs, 0, len(xs))


def mean(a):
    return sum(a) / a.size


def max(a):
    xs = a._values()
    best = xs[0]
    for v in xs:
        if v > best:
            best = v
    return best


def min(a):
    xs = a._values()
    best = xs[0]
    for v in xs:
        if v < best:
            best = v
    return best


def argmax(a):
    xs = a._values()
    k = 0
    for i in range(len(xs)):
        if xs[i] > xs[k]:
            k = i
    return k


def dot(a, b):
    kind = "f" if a.kind == "f" or b.kind == "f" else "i"
    if len(a.shape) == 1 and len(b.shape) == 1:
        t = 0.0 if kind == "f" else 0
        for k in range(a.shape[0]):
            t = t + a[k] * b[k]
        return t
    if len(a.shape) == 1:
        a = ndarray(a.data, (1, a.shape[0]), (0, a.strides[0]), a.offset, a.kind)
        return dot(a, b)[0]
    if len(b.shape) == 1:
        rows = []
        for i in range(a.shape[0]):
            rows.append(dot(a[i], b))
        return _new(rows, (a.shape[0],), kind)
    out = []
    for i in range(a.shape[0]):
        for j in range(b.shape[1]):
            t = 0.0 if kind == "f" else 0
            for k in range(a.shape[1]):
                t = t + a[i, k] * b[k, j]
            out.append(t)
    return _new(out, (a.shape[0], b.shape[1]), kind)


def cumsum(a):
    # Running totals, added left to right as NumPy does.
    out = []
    t = 0.0 if a.kind == "f" else 0
    for v in a._values():
        t = t + v
        out.append(t)
    return _new(out, (len(out),), "f" if a.kind == "f" else "i")


def diff(a):
    return a[1:] - a[:-1]


def trapezoid(y, x=None, dx=1.0):
    # NumPy's own steps: (width * (right + left)) / 2 for each strip, then
    # its float sum.
    d = dx
    if x is not None:
        d = diff(x)
    return sum(d * (y[1:] + y[:-1]) / 2.0)


def isclose(a, b, rtol=1e-05, atol=1e-08):
    if not isinstance(a, ndarray) and not isinstance(b, ndarray):
        return _abs1(a - b) <= atol + rtol * _abs1(b)
    if not isinstance(a, ndarray):
        a = _filled(b.shape, a)
    if not isinstance(b, ndarray):
        b = _filled(a.shape, b)
    xs = a._values()
    ys = b._values()
    out = []
    for k in range(len(xs)):
        out.append(_abs1(xs[k] - ys[k]) <= atol + rtol * _abs1(ys[k]))
    return _new(out, a.shape, "b")


def allclose(a, b, rtol=1e-05, atol=1e-08):
    close = isclose(a, b, rtol, atol)
    if not isinstance(close, ndarray):
        return close
    for v in close._values():
        if not v:
            return False
    return True


def _abs1(v):
    return v if v >= 0 else -v


def _triangle(m, k, upper):
    out = []
    for i in range(m.shape[0]):
        for j in range(m.shape[1]):
            keep = j >= i + k if upper else j <= i + k
            out.append(m[i, j] if keep else _store(0, m.kind))
    return _new(out, m.shape, m.kind)


def triu(m, k=0):
    return _triangle(m, k, True)


def tril(m, k=0):
    return _triangle(m, k, False)


# Linear algebra, by LAPACK's own steps (the library NumPy hands it to), so
# the rounding matches: LU with partial pivoting, the pivot's reciprocal
# multiplied down the column, then triangular solves.

def _lu(a):
    n = a.shape[0]
    m = []
    for i in range(n):
        row = []
        for j in range(n):
            row.append(float(a[i, j]))
        m.append(row)
    order = []
    for i in range(n):
        order.append(i)
    swaps = 0
    for j in range(n):
        p = j
        for i in range(j + 1, n):
            if _abs1(m[i][j]) > _abs1(m[p][j]):
                p = i
        if p != j:
            row = m[p]
            m[p] = m[j]
            m[j] = row
            t = order[p]
            order[p] = order[j]
            order[j] = t
            swaps = swaps + 1
        if m[j][j] != 0.0:
            r = 1.0 / m[j][j]
            for i in range(j + 1, n):
                m[i][j] = m[i][j] * r
        for i in range(j + 1, n):
            for k in range(j + 1, n):
                m[i][k] = m[i][k] - m[i][j] * m[j][k]
    return (m, order, swaps)


def _lu_solve(lu, order, b):
    # b: a list, one right-hand side. Rows swapped as the pivots were, then
    # the unit-lower solve and the upper solve, column by column.
    n = len(lu)
    x = []
    for i in range(n):
        x.append(float(b[order[i]]))
    for k in range(n):
        if x[k] != 0.0:
            for i in range(k + 1, n):
                x[i] = x[i] - x[k] * lu[i][k]
    for k in range(n - 1, -1, -1):
        if x[k] != 0.0:
            x[k] = x[k] / lu[k][k]
            for i in range(k):
                x[i] = x[i] - x[k] * lu[i][k]
    return x


class _Linalg:
    # np.linalg: the functions are this one object's methods.

    def det(self, a):
        # NumPy's det is sign * exp(sum of log |pivot|), not a product, so
        # det([[1, 2], [3, 4]]) is -2.0000000000000004, as in NumPy.
        lu, order, swaps = _lu(a)
        sign = -1.0 if swaps % 2 == 1 else 1.0
        logdet = 0.0
        for i in range(len(lu)):
            d = lu[i][i]
            if d < 0:
                sign = -sign
                d = -d
            if d == 0.0:
                return 0.0
            logdet = logdet + math.log(d)
        return sign * _math(logdet, "exp")

    def solve(self, a, b):
        lu, order, swaps = _lu(a)
        if len(b.shape) == 1:
            return _new(_lu_solve(lu, order, b._values()), b.shape, "f")
        cols = []
        for j in range(b.shape[1]):
            cols.append(_lu_solve(lu, order, b[:, j]._values()))
        out = []
        for i in range(b.shape[0]):
            for j in range(b.shape[1]):
                out.append(cols[j][i])
        return _new(out, b.shape, "f")

    def inv(self, a):
        # NumPy solves a x = I.
        return self.solve(a, eye(a.shape[0]))

    def norm(self, a):
        # The 2-norm of the items: sqrt of their dot product.
        xs = a._values()
        t = 0.0
        for v in xs:
            t = t + v * v
        return math.sqrt(t)


linalg = _Linalg()


# Printing, to NumPy's rules: every item formatted alike, padded to one
# width, lines wrapped at 75 characters.

def _not_finite(v):
    return "nan" if v != v else ("inf" if v > 0 else "-inf")


def _float_words(xs):
    finite = []
    for v in xs:
        if math.isfinite(v) and v != 0:
            finite.append(v if v >= 0 else -v)
    exp_form = False
    if len(finite) > 0:
        hi = finite[0]
        lo = finite[0]
        for v in finite:
            if v > hi:
                hi = v
            if v < lo:
                lo = v
        exp_form = hi >= 1e8 or lo < 0.0001 or hi / lo > 1000.0
    lefts = []
    rights = []
    tails = []
    for v in xs:
        if not math.isfinite(v):
            lefts.append("")
            rights.append("")
            tails.append("")
            continue
        if exp_form:
            s = format(v, ".8e")
            at = s.index("e")
            tails.append(s[at:])
            s = s[:at]
        else:
            s = format(v, ".8f")
            tails.append("")
        s = s.rstrip("0")
        dot_at = s.index(".")
        lefts.append(s[:dot_at])
        rights.append(s[dot_at + 1:])
    wl = 0
    wr = 0
    wt = 0
    for k in range(len(xs)):
        if len(lefts[k]) > wl:
            wl = len(lefts[k])
        if len(rights[k]) > wr:
            wr = len(rights[k])
        if len(tails[k]) > wt:
            wt = len(tails[k])
    # nan and inf take the whole width of a number, and widen it if need be.
    for v in xs:
        if not math.isfinite(v):
            need = len(_not_finite(v)) - wr - wt - 1
            if need > wl:
                wl = need
    words = []
    for k in range(len(xs)):
        v = xs[k]
        if not math.isfinite(v):
            words.append(_not_finite(v).rjust(wl + wr + wt + 1))
            continue
        tail = tails[k]
        if exp_form and len(tail) < wt:
            tail = tail[:2] + tail[2:].rjust(wt - 2, "0")
        # Positional form pads the fraction with spaces; exponent form
        # writes every mantissa to the same number of digits.
        fill = "0" if exp_form else " "
        words.append(lefts[k].rjust(wl) + "." + rights[k].ljust(wr, fill) + tail)
    return words


def _words(a):
    xs = a._values()
    if a.kind == "f":
        return _float_words(xs)
    if a.kind == "b":
        # NumPy always gives True a leading space, to line up with False.
        words = []
        for v in xs:
            words.append(" True" if v else "False")
        return words
    # Ints: right-aligned to the widest.
    words = []
    w = 0
    for v in xs:
        if len(str(v)) > w:
            w = len(str(v))
    for v in xs:
        words.append(str(v).rjust(w))
    return words


def _row(words, lo, n, sep, indent, width):
    # One bracketed row. NumPy wraps before a word that would reach the
    # last column, which it keeps for the separator or closing bracket.
    s = ""
    line = indent
    for k in range(lo, lo + n):
        word = words[k]
        if len(line) + len(word) > width - 1 and len(line) > len(indent):
            s = s + line.rstrip() + "\n"
            line = indent
        line = line + word
        if k < lo + n - 1:
            line = line + sep
    s = s + line
    return "[" + s[len(indent):] + "]"


def _format(a, sep, prefix):
    words = _words(a)
    width = 75
    if prefix != "":
        width = 74
    indent = " " * (len(prefix) + 1)
    if len(a.shape) == 1:
        return _row(words, 0, a.shape[0], sep, indent, width)
    rows = []
    cols = a.shape[1]
    for i in range(a.shape[0]):
        rows.append(_row(words, i * cols, cols, sep, indent + " ", width - 1))
    joiner = sep.rstrip() + "\n" + indent
    return "[" + joiner.join(rows) + "]"
