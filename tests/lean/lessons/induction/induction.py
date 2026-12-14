def count(n: int) -> int:
    if n <= 0:
        return 0
    return 1 + count(n - 1)


def digits(n: int) -> int:
    if n < 10:
        return 1
    return 1 + digits(n // 10)
