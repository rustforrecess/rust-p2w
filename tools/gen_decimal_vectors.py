"""Write tests/fixtures/decimal_cpython.txt: CPython's own answers for
format(x, spec) (types f F e E g G %, and a precision with no type) and
round(x, n), which tests/decimal_cpython.rs checks p2w's src/decimal.rs
against.

    python tools/gen_decimal_vectors.py

Each line: the float's bits in hex, n, then either `<type> <text>` (the
format with precision n; type `n` means no type, as in f"{x:.3}") or
`r <bits in hex>` / `r OverflowError` (round).

CPython is an implementation, not the definition, so every answer is also
checked against exact arithmetic before the file is written: the float's
exact value as a Fraction, rounded half-to-even by the definition. The
script refuses to write a fixture where the two disagree.
"""

import random
import struct
from fractions import Fraction
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "tests" / "fixtures" / "decimal_cpython.txt"


def bits(x: float) -> str:
    return struct.pack(">d", x).hex()


def half_even(q: Fraction) -> int:
    whole = q.numerator // q.denominator
    rest = q - whole
    if rest > Fraction(1, 2) or (rest == Fraction(1, 2) and whole % 2 == 1):
        whole += 1
    return whole


def exact_fixed(x: float, n: int) -> str:
    if x != x:
        return "nan"
    sign = "-" if struct.pack(">d", x)[0] & 0x80 else ""
    if abs(x) == float("inf"):
        return sign + "inf"
    digits = str(half_even(abs(Fraction(x)) * 10**n)).rjust(n + 1, "0")
    return sign + (digits[:-n] + "." + digits[-n:] if n > 0 else digits)


def exact_digits(x: float, p: int):
    """|x| (not zero) to p significant digits: (digit string, exponent)."""
    q = abs(Fraction(x))
    e = len(str(q.numerator // q.denominator)) - 1 if q >= 1 else -len(str(q.denominator // q.numerator))
    while True:
        r = half_even(q * Fraction(10) ** (p - 1 - e))
        if len(str(r)) == p:
            return str(r), e
        e += 1 if len(str(r)) > p else -1


def exp_text(e: int, upper: bool) -> str:
    return ("E" if upper else "e") + ("-" if e < 0 else "+") + str(abs(e)).rjust(2, "0")


def exact_format(x: float, kind: str, p: int) -> str:
    upper = kind in "FEG"
    if x != x:
        return ("NAN" if upper else "nan") + ("%" if kind == "%" else "")
    if abs(x) == float("inf"):
        return ("-" if x < 0 else "") + ("INF" if upper else "inf") + ("%" if kind == "%" else "")
    if kind in "fF":
        return exact_fixed(x, p)
    if kind == "%":
        return exact_fixed(x * 100.0, p) + "%"
    sign = "-" if struct.pack(">d", x)[0] & 0x80 else ""
    if kind in "eE":
        d, e = ("0" * (p + 1), 0) if x == 0 else exact_digits(x, p + 1)
        return sign + d[0] + ("." + d[1:] if p > 0 else "") + exp_text(e, upper)
    p = max(p, 1)
    d, decpt = ("0", 1) if x == 0 else (lambda de: (de[0].rstrip("0") or "0", de[1] + 1))(exact_digits(x, p))
    dot0 = kind == "n"
    if decpt <= -4 or decpt > (p - 1 if dot0 else p):
        return sign + d[0] + ("." + d[1:] if len(d) > 1 else "") + exp_text(decpt - 1, upper)
    if decpt <= 0:
        return sign + "0." + "0" * -decpt + d
    if decpt >= len(d):
        return sign + d + "0" * (decpt - len(d)) + (".0" if dot0 else "")
    return sign + d[:decpt] + "." + d[decpt:]


def exact_round(x: float, n: int) -> str:
    """The answer by definition; CPython's limits on n are part of it."""
    if x != x or abs(x) == float("inf") or x == 0 or n > 323:
        return bits(x)
    if n < -308:
        return bits(0.0 * x)
    q = Fraction(half_even(abs(Fraction(x)) * Fraction(10) ** n)) / Fraction(10) ** n
    try:
        v = q.numerator / q.denominator  # big-int true division: correctly rounded
    except OverflowError:
        return "OverflowError"
    return bits(-v if x < 0 else v)


def cases(rng: random.Random):
    # Any float at all: random bit patterns (finite only).
    while True:
        x = struct.unpack(">d", rng.getrandbits(64).to_bytes(8, "big"))[0]
        if x == x and abs(x) != float("inf"):
            break
    yield x
    # Everyday sizes, and values just around decimal ties: k.xx5 and friends.
    yield rng.uniform(-1000, 1000)
    yield round(rng.uniform(-100, 100), rng.randint(0, 4)) + rng.choice([0.5, 0.05, 0.005, 0.0005]) * rng.choice([1, -1])
    yield rng.randint(-10**6, 10**6) / rng.choice([2, 4, 8, 16, 1000, 10**6])
    yield rng.uniform(-1, 1) * 10.0 ** rng.randint(-30, 30)


def main():
    rng = random.Random(20261204)
    lines = []
    fixed_specials = [0.0, -0.0, 2.675, 0.125, 0.375, 2.5, 3.5, -2.5, 1e22, 1e23, 5e-324, 2.2250738585072014e-308,
                      1.7976931348623157e308, 0.1, 1 / 3, 450359962737050.0625, 123456789.987654321]
    xs = fixed_specials + [x for _ in range(45) for x in cases(rng)]
    for x in xs:
        for n in sorted({0, 1, 2, 3, 6, 10, 17, rng.randint(0, 40)}):
            lines.append(f"{bits(x)} {n} f {format(x, f'.{n}f')}")
        for kind in "FeEgG%n":
            for n in sorted({0, 1, 3, 6, 16, 17, rng.randint(0, 30)}):
                spec = f".{n}" if kind == "n" else f".{n}{kind}"
                lines.append(f"{bits(x)} {n} {kind} {format(x, spec)}")
        for n in sorted({-3, -1, 0, 1, 2, 3, 5, 15, 17, rng.randint(-25, 30)}):
            try:
                r = round(x, n)
                lines.append(f"{bits(x)} {n} r {bits(r)}")
            except OverflowError:
                lines.append(f"{bits(x)} {n} r OverflowError")
    # The far ends: every digit of the smallest floats, the largest float,
    # CPython's ndigits limits.
    for x in [5e-324, -5e-324, 2.2250738585072014e-308, 1.7976931348623157e308]:
        for n in [300, 400, 1074, 1100]:
            lines.append(f"{bits(x)} {n} f {format(x, f'.{n}f')}")
        for kind in "eg":
            for n in [100, 766, 767, 800, 1000]:
                lines.append(f"{bits(x)} {n} {kind} {format(x, f'.{n}{kind}')}")
    # The specials, through every kind.
    for x in [float("nan"), -float("nan"), float("inf"), -float("inf"), 0.0, -0.0, 9.9996, 99999.5, 100.0]:
        for kind in "fFeEgG%n":
            for n in [0, 1, 3, 6]:
                spec = f".{n}" if kind == "n" else f".{n}{kind}"
                lines.append(f"{bits(x)} {n} {kind} {format(x, spec)}")
    for x in [1.5, -2.675, 1.7976931348623157e308, 9.5e307, 123.456]:
        for n in [-400, -309, -308, -307, -300, 300, 322, 323, 324, 1000]:
            try:
                lines.append(f"{bits(x)} {n} r {bits(round(x, n))}")
            except OverflowError:
                lines.append(f"{bits(x)} {n} r OverflowError")
    for line in lines:
        h, n, kind, want = line.split(" ", 3)
        x, n = struct.unpack(">d", bytes.fromhex(h))[0], int(n)
        exact = exact_round(x, n) if kind == "r" else exact_format(x, kind, n)
        if exact != want:
            raise SystemExit(f"CPython and exact arithmetic disagree: {kind} {x!r} {n}: {want} vs {exact}")
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {len(lines)} cases to {OUT}, each also checked against exact arithmetic")


if __name__ == "__main__":
    main()
