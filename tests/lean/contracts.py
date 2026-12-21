# Functions that say what they need and what they promise
# (docs/CONTRACTS.md). `p2w lean` reads each `requires` as a hypothesis and
# each `ensures` as a theorem; contracts.proofs.lean proves the ones that
# unfolding and `omega` settle, which is what `p2w prove contracts.py` tries.
from contracts import requires, ensures, invariant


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
