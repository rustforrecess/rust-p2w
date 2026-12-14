# While loops (docs/VERIFY.md, "Totality"): each becomes a helper that calls
# itself with the variables' next values. Iteration counts stay small for
# the differential's inputs.


def sum_to(n: int) -> int:
    total = 0
    i = 0
    while i < n:
        total = total + i
        i = i + 1
    return total


def halve_until_small(n: int) -> int:
    steps = 0
    while n > 10:
        n = n // 2
        steps = steps + 1
    return steps


def threes_between(a: int, b: int) -> int:
    count = 0
    while a < b:
        a = a + 3
        count = count + 1
    return count
