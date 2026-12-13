"""The first slice of docs/VERIFY.md: tools/lean_diff.py runs each of these in
p2w, CPython and Lean on the same inputs, and they must agree."""


def clamp(x: int, lo: int, hi: int) -> int:
    if x < lo:
        return lo
    if x > hi:
        return hi
    return x


def sign(n: int) -> int:
    if n > 0:
        return 1
    elif n < 0:
        return -1
    else:
        return 0


def is_leap(year: int) -> int:
    if year % 400 == 0:
        return 1
    if year % 100 == 0:
        return 0
    if year % 4 == 0:
        return 1
    return 0


# Floor division and its remainder, in every sign case: Lean's own `/`
# would disagree with Python when b is negative.
def floor_div(a: int, b: int) -> int:
    return a // b


def floor_mod(a: int, b: int) -> int:
    return a % b


def both(a: int, b: int) -> int:
    q = a // b
    r = a % b
    return q * b + r


# A whole number as a condition is true when it isn't 0.
def nonzero(n: int) -> int:
    if n:
        return 1
    return 0


def logic(a: int, b: int) -> int:
    if a > 0 and not b <= 0 or a == b:
        return 1
    if 0 < a < b:
        return 2
    return 3


def distance(a: int, b: int) -> int:
    d = a - b
    if d < 0:
        d = -d
    return d


def biggest(a: int, b: int, c: int) -> int:
    return clamp(c, min_of(a, b), max_of(a, b)) + (a - a)


def min_of(a: int, b: int) -> int:
    if a < b:
        return a
    return b


def max_of(a: int, b: int) -> int:
    if a > b:
        return a
    return b


# Python names that are Lean keywords.
def fun(at: int) -> int:
    show = at * 2 - 1
    return show


# Division by a number written in the code: Lean's `/` and `%`, which agree
# with Python's floor division only because the divisor is positive.
def tens(n: int) -> int:
    return n // 10


def last_digit(n: int) -> int:
    return n % 10


def week_day(day: int, shift: int) -> int:
    return (day + shift) % 7 - (day - shift) // 3
