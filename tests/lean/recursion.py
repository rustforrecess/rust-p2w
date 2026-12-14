# Recursive functions (docs/VERIFY.md, "Totality"): each goes down by a
# fixed step or a division by a number, so its depth stays small for the
# differential's inputs (up to 2024; CPython's recursion limit is 1000).


def digits(n: int) -> int:
    if n < 10:
        return 1
    return 1 + digits(n // 10)


def digit_sum(n: int) -> int:
    if n <= 0:
        return 0
    return n % 10 + digit_sum(n // 10)


def halvings(n: int) -> int:
    if n <= 1:
        return 0
    return 1 + halvings(n // 2)


def count_by_sevens(n: int) -> int:
    if n < 7:
        return 0
    return 1 + count_by_sevens(n - 7)


def tens_between(i: int, n: int) -> int:
    if i >= n:
        return 0
    return 1 + tens_between(i + 10, n)


def two_piles(x: int, y: int) -> int:
    if x <= 0 and y <= 0:
        return 0
    if x > 0:
        return 1 + two_piles(x - 10, y)
    return 1 + two_piles(x, y - 10)
