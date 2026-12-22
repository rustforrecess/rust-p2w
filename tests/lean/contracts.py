# Functions that say what they need and what they promise
# (docs/CONTRACTS.md). `p2w lean` reads each `requires` as a hypothesis and
# each `ensures` as a theorem; contracts.proofs.lean proves the ones that
# unfolding and `omega` settle, which is what `p2w prove contracts.py` tries.
from contracts import requires, ensures, invariant, decreases


@ensures(lambda speed, result: result >= 0)
@ensures(lambda speed, result: result <= 100)
def throttle(speed: int) -> int:
    if speed < 0:
        return 0
    if speed > 100:
        return 100
    return speed


@ensures(lambda reading, low, high, result: low <= result and result <= high)
def keep_within(reading: int, low: int, high: int) -> int:
    requires(low <= high)
    if reading < low:
        return low
    if reading > high:
        return high
    return reading


@ensures(lambda left, right, result: result >= left and result >= right)
def faster_wheel(left: int, right: int) -> int:
    if left > right:
        return left
    return right


@ensures(lambda steps, result: result % 2 == 0)
def there_and_back(steps: int) -> int:
    return 2 * steps


@ensures(lambda battery, drain, result: result >= 0 and result <= battery)
def after_trip(battery: int, drain: int) -> int:
    """The charge left after a trip, never below empty."""
    requires(battery >= 0)
    requires(drain >= 0)
    if drain > battery:
        return 0
    return battery - drain


# False as written: a turn to the left is a negative number.
@ensures(lambda turn, result: result >= turn)
def double_turn(turn: int) -> int:
    return turn + turn


# True, and beyond unfolding: a loop's promise needs its invariant and a
# proof by induction.
@ensures(lambda laps, result: 2 * result == laps * (laps - 1))
def handshakes(laps: int) -> int:
    requires(laps >= 0)
    total = 0
    i = 0
    while i < laps:
        invariant(2 * total == i * (i - 1))
        total = total + i
        i = i + 1
    return total


# A loop's promise, proved by induction on the loop: each `invariant` is
# true when the loop starts, stays true each time round, and with the test
# false gives the promise.
@ensures(lambda laps, result: result == 3 * laps)
def paces(laps: int) -> int:
    requires(laps >= 0)
    total = 0
    i = 0
    while i < laps:
        invariant(total == 3 * i)
        invariant(i <= laps)
        total = total + 3
        i = i + 1
    return total


# A `for` loop: the counter is one of the loop's variables.
@ensures(lambda boxes, result: result == 5 * boxes + 2)
def load(boxes: int) -> int:
    requires(boxes >= 0)
    weight = 2
    for b in range(boxes):
        invariant(weight == 5 * b + 2)
        invariant(b <= boxes)
        weight = weight + 5
    return weight


# No `requires`, and a loop that may not run at all.
@ensures(lambda charge, result: result <= 20)
def drain_to_reserve(charge: int) -> int:
    level = charge
    while level > 20:
        invariant(level <= charge)
        level = level - 1
    return level


# The loop stops at 0 because it never goes below it.
@ensures(lambda start, result: result == 0)
def countdown(start: int) -> int:
    requires(start >= 0)
    left = start
    while left > 0:
        invariant(left >= 0)
        left = left - 1
    return left


# Here the loop's own theorem needs the `requires`: the tank is filled to
# 10, which is within its size only because the size is at least 10.
@ensures(lambda size, result: result <= size)
def fill(size: int) -> int:
    requires(size >= 10)
    level = 0
    while level < 10:
        invariant(level <= 10)
        level = level + 1
    return level


# True, with an invariant too weak to prove it: it says nothing about total.
@ensures(lambda laps, result: result == 3 * laps)
def paces_weak(laps: int) -> int:
    requires(laps >= 0)
    total = 0
    i = 0
    while i < laps:
        invariant(i <= laps)
        total = total + 3
        i = i + 1
    return total


# The search for what shrinks (each variable, the gaps between them, their
# sum) finds nothing here: a boost is spent to add one to the charge.
# `decreases` says it: the charge, plus two for each boost left.
@ensures(lambda charge, boost, result: result >= 0)
def drive(charge: int, boost: int) -> int:
    steps = 0
    while charge > 0 and boost >= 0:
        invariant(steps >= 0)
        decreases(charge + 2 * boost)
        if boost > 0:
            boost = boost - 1
            charge = charge + 1
        else:
            charge = charge - 1
        steps = steps + 1
    return steps
