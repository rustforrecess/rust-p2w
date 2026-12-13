"""Units for p2w programs: distances, angles, durations (docs/UNITS.md).

This one file is both what the p2w compiler builds into a program that says
`from units import ...` and what CPython imports when this directory is on
its path, so the two cannot drift apart. It may only use what p2w compiles,
which a test checks.

A distance is stored in tenths of a millimetre, so whole conversions between
mm, cm, m, inches and feet are exact (12 inches is exactly 1.0 feet). A cast
scales: inches(feet(1)) is 12.0 inches, the same length shown in inches.
"""

from enum import Enum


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

    def _same(self, other):
        # Another distance's amount, or a TypeError that says what's missing.
        if not isinstance(other, Distance):
            raise TypeError("a distance can only be added to, taken from or compared with another distance: say which unit a plain number is, like mm(12)")
        return other.tenths

    def __add__(self, other):
        return Distance(self.tenths + self._same(other), self.unit, self.per)

    def __sub__(self, other):
        return Distance(self.tenths - self._same(other), self.unit, self.per)

    def __mul__(self, k):
        if isinstance(k, Distance):
            raise TypeError("a distance times a distance is an area, which isn't a unit here yet: multiply by a plain number, like x * 2")
        return Distance(self.tenths * k, self.unit, self.per)

    def __eq__(self, other):
        return isinstance(other, Distance) and self.tenths == other.tenths

    def __lt__(self, other):
        return self.tenths < self._same(other)

    def __le__(self, other):
        return self.tenths <= self._same(other)

    def __gt__(self, other):
        return self.tenths > self._same(other)

    def __ge__(self, other):
        return self.tenths >= self._same(other)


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


# Angles are stored in degrees, so degrees(90) stays exactly 90; radians
# convert through pi and are inexact by nature, as in CPython. float() gives
# the number in the shown unit, so a trig function wants
# math.sin(float(radians(a))).

_PI = 3.141592653589793


class Angle:
    def __init__(self, deg, unit="degrees", per=1):
        self.deg = deg    # the angle, in degrees
        self.unit = unit  # the unit it is shown in, e.g. "degrees"
        self.per = per    # degrees in one of that unit

    def __float__(self):
        return self.deg / self.per

    def __str__(self):
        return str(self.deg / self.per) + " " + self.unit

    def __repr__(self):
        return self.unit + "(" + str(self.deg / self.per) + ")"

    def _same(self, other):
        # Another angle's amount, or a TypeError that says what's missing.
        if not isinstance(other, Angle):
            raise TypeError("an angle can only be added to, taken from or compared with another angle: say which unit a plain number is, like degrees(30)")
        return other.deg

    def __add__(self, other):
        return Angle(self.deg + self._same(other), self.unit, self.per)

    def __sub__(self, other):
        return Angle(self.deg - self._same(other), self.unit, self.per)

    def __mul__(self, k):
        if isinstance(k, Angle):
            raise TypeError("an angle times an angle is not an angle, which isn't a unit here yet: multiply by a plain number, like x * 2")
        return Angle(self.deg * k, self.unit, self.per)

    def __eq__(self, other):
        return isinstance(other, Angle) and self.deg == other.deg

    def __lt__(self, other):
        return self.deg < self._same(other)

    def __le__(self, other):
        return self.deg <= self._same(other)

    def __gt__(self, other):
        return self.deg > self._same(other)

    def __ge__(self, other):
        return self.deg >= self._same(other)


class AngleEnum(Angle, Enum):
    """An Enum whose members are angles: IntEnum's pattern, for Angle.
    `class Tilt(AngleEnum): FLIPPED = 150` makes Tilt.FLIPPED both a member
    (it prints as Tilt.FLIPPED) and 150 degrees (it compares, adds and
    converts as any angle)."""

    __str__ = Enum.__str__
    __hash__ = Enum.__hash__


def _angle(n, unit, per):
    if isinstance(n, Angle):
        return Angle(n.deg, unit, per)
    return Angle(n * per, unit, per)


def degrees(n):
    return _angle(n, "degrees", 1)


def radians(n):
    return _angle(n, "radians", 180 / _PI)


# Durations are stored in milliseconds, so ms, seconds, minutes and hours
# convert exactly (every(minutes(10), ...) is 600000 ms).


class Duration:
    def __init__(self, millis, unit, per):
        self.millis = millis  # the duration, in milliseconds
        self.unit = unit      # the unit it is shown in, e.g. "seconds"
        self.per = per        # milliseconds in one of that unit

    def __float__(self):
        return self.millis / self.per

    def __str__(self):
        return str(self.millis / self.per) + " " + self.unit

    def __repr__(self):
        return self.unit + "(" + str(self.millis / self.per) + ")"

    def _same(self, other):
        # Another duration's amount, or a TypeError that says what's missing.
        if not isinstance(other, Duration):
            raise TypeError("a duration can only be added to, taken from or compared with another duration: say which unit a plain number is, like ms(500)")
        return other.millis

    def __add__(self, other):
        return Duration(self.millis + self._same(other), self.unit, self.per)

    def __sub__(self, other):
        return Duration(self.millis - self._same(other), self.unit, self.per)

    def __mul__(self, k):
        if isinstance(k, Duration):
            raise TypeError("a duration times a duration is not a duration, which isn't a unit here yet: multiply by a plain number, like x * 2")
        return Duration(self.millis * k, self.unit, self.per)

    def __eq__(self, other):
        return isinstance(other, Duration) and self.millis == other.millis

    def __lt__(self, other):
        return self.millis < self._same(other)

    def __le__(self, other):
        return self.millis <= self._same(other)

    def __gt__(self, other):
        return self.millis > self._same(other)

    def __ge__(self, other):
        return self.millis >= self._same(other)


def _duration(n, unit, per):
    if isinstance(n, Duration):
        return Duration(n.millis, unit, per)
    return Duration(n * per, unit, per)


def ms(n):
    return _duration(n, "ms", 1)


def seconds(n):
    return _duration(n, "seconds", 1000)


def minutes(n):
    return _duration(n, "minutes", 60000)


def hours(n):
    return _duration(n, "hours", 3600000)
