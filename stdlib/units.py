# Units for p2w programs: distances first (docs/UNITS.md).
#
# This one file is both what the p2w compiler builds into a program that says
# `from units import ...` and what CPython imports when this directory is on
# its path, so the two cannot drift apart. It may only use what p2w compiles
# (no docstrings yet: they don't lex), which a test checks.
#
# A distance is stored in tenths of a millimetre, so whole conversions between
# mm, cm, m, inches and feet are exact (12 inches is exactly 1.0 feet). A cast
# scales: inches(feet(1)) is 12.0 inches, the same length shown in inches.


class Distance:
    def __init__(self, tenths, unit, per):
        self.tenths = tenths  # the length, in tenths of a millimetre
        self.unit = unit      # the unit it is shown in, e.g. "inches"
        self.per = per        # tenths of a millimetre in one of that unit

    def __float__(self):
        return self.tenths / self.per

    def __str__(self):
        return str(self.tenths / self.per) + " " + self.unit

    def __repr__(self):
        return self.unit + "(" + str(self.tenths / self.per) + ")"

    def __add__(self, other):
        return Distance(self.tenths + other.tenths, self.unit, self.per)

    def __sub__(self, other):
        return Distance(self.tenths - other.tenths, self.unit, self.per)

    def __mul__(self, k):
        return Distance(self.tenths * k, self.unit, self.per)

    def __eq__(self, other):
        return isinstance(other, Distance) and self.tenths == other.tenths

    def __lt__(self, other):
        return self.tenths < other.tenths

    def __le__(self, other):
        return self.tenths <= other.tenths

    def __gt__(self, other):
        return self.tenths > other.tenths

    def __ge__(self, other):
        return self.tenths >= other.tenths


def _distance(n, unit, per):
    if isinstance(n, Distance):
        return Distance(n.tenths, unit, per)
    return Distance(n * per, unit, per)


def mm(n):
    return _distance(n, "mm", 10)


def cm(n):
    return _distance(n, "cm", 100)


def m(n):
    return _distance(n, "m", 10000)


def inches(n):
    return _distance(n, "inches", 254)


def feet(n):
    return _distance(n, "feet", 3048)
