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


def first_square_over(n: int, limit: int) -> int:
    i = 0
    while i < n:
        if i * i > limit:
            return i
        i = i + 1
    return -1


def sum_skip_threes(n: int) -> int:
    total = 0
    i = 0
    while i < n:
        i = i + 1
        if i % 3 == 0:
            continue
        total = total + i
    return total


def first_six_mod_seven(n: int) -> int:
    i = 0
    found = 0
    while i < n:
        if i % 7 == 6:
            found = i
            break
        i = i + 1
    return found


def sum_to_inclusive(n: int) -> int:
    total = 0
    for i in range(1, n + 1):
        total = total + i
    return total


def countdown_by_twos(n: int) -> int:
    count = 0
    for i in range(n, 0, -2):
        count = count + 1
    return count


def average_up_to(n: int) -> int:
    total = 0
    i = 0
    while i < n:
        total = total + i
        i = i + 1
    if n <= 0:
        return 0
    avg = total // n
    return avg


def first_multiple(n: int, k: int) -> int:
    i = 1
    found = 0
    while i <= n:
        if i % k == 0:
            found = i
            break
        i = i + 1
    if found == 0:
        return -1
    return found * 10
