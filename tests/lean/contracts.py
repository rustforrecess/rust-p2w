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


# Two loops, one after the other: each has its own invariants. The first
# loop's have to say where it ends (`i <= out`, so i is `out` there), which
# is what makes the second loop's true when it starts.
@ensures(lambda out, back, result: result == 3 * out + 2 * back)
def trip(out: int, back: int) -> int:
    requires(out >= 0)
    requires(back >= 0)
    paces = 0
    i = 0
    while i < out:
        invariant(paces == 3 * i)
        invariant(i <= out)
        paces = paces + 3
        i = i + 1
    j = 0
    while j < back:
        invariant(paces == 3 * out + 2 * j)
        invariant(j <= back)
        paces = paces + 2
        j = j + 1
    return paces


# Three loops, and the first can stop early: a `break` goes on to the next
# loop too, so that way out has to hand its invariant on as well.
@ensures(lambda cells, limit, result: 0 <= result and result <= limit)
def charge_then_rest(cells: int, limit: int) -> int:
    requires(limit >= 0)
    level = 0
    for c in range(cells):
        invariant(0 <= level and level <= limit)
        if level + 4 > limit:
            break
        level = level + 4
    while level < limit:
        invariant(0 <= level and level <= limit)
        level = level + 1
    k = 0
    while k < 3:
        invariant(0 <= level and level <= limit)
        if level > 0:
            level = level - 1
        k = k + 1
    return level


# Code before the loop that branches: an early `return`, then a stride
# chosen three ways. Each way into the loop has to make the invariants true,
# and the way that runs no loop has to keep the promise by itself.
@ensures(lambda steps, gear, result: result >= 0)
@ensures(lambda steps, gear, result: result <= 3 * steps)
def geared(steps: int, gear: int) -> int:
    requires(steps >= 0)
    if gear <= 0:
        return 0
    if gear == 1:
        stride = 1
    elif gear == 2:
        stride = 2
    else:
        stride = 3
    moved = 0
    i = 0
    while i < steps:
        invariant(0 <= i and i <= steps)
        invariant(1 <= stride and stride <= 3)
        invariant(0 <= moved and moved <= 3 * i)
        moved = moved + stride
        i = i + 1
    return moved


# A loop inside a loop. The inside loop has its own invariants, and they
# have to say where it ends (`c <= 4`, so c is 4 there): that is what keeps
# the outside loop's invariant true after each row.
@ensures(lambda rows, result: result == 4 * rows)
def plant(rows: int) -> int:
    requires(rows >= 0)
    seeds = 0
    for r in range(rows):
        invariant(0 <= r and r <= rows)
        invariant(seeds == 4 * r)
        for c in range(4):
            invariant(0 <= c and c <= 4)
            invariant(seeds == 4 * r + c)
            seeds = seeds + 1
    return seeds


# The inside loop can stop early: after a `break` only its invariants are
# known, not that its test is false, so they have to hold at the `break`.
@ensures(lambda bins, cap, result: 0 <= result and result <= cap)
def pack(bins: int, cap: int) -> int:
    requires(cap >= 0)
    load = 0
    for b in range(bins):
        invariant(0 <= load and load <= cap)
        for item in range(4):
            invariant(0 <= load and load <= cap)
            if load + 3 > cap:
                break
            load = load + 3
    return load
