"""The robot module (docs/ROBOT.md).

One file, two worlds (docs/UNITS.md, step 2). CPython imports it as written,
so a robot program runs there, every function a stand-in for a robot alone
on a flat floor: nothing in range, no ring edge, level, free. p2w takes each
of these names from its host table instead (src/hostmod.rs: the browser
simulator, the step debugger, a test host or the board), and splices in only
what the table doesn't provide. A test keeps the two in step: this file
declares exactly the table's functions and constants, with the table's
stand-in values.
"""

# Thresholds, in degrees, and the states a host classifies.
TILTED_DEG = 30.0
FLIPPED_DEG = 150.0
LEVEL = 0
TILTED = 1
FLIPPED = 2
FREE = 0
TAGGED = 1
IMMUNE = 2


def set_motor(left: int, right: int) -> None:
    pass


def stop() -> None:
    pass


def read_distance(sensor: int) -> int:
    return 2000


def read_line(sensor: int) -> bool:
    return False


def tilt() -> float:
    return 0.0


def tilt_state() -> int:
    return 0


def tag_state() -> int:
    return 0


# A handler is the name of a function with no arguments; a robot alone on a
# flat floor never tips or gets tagged, so it never runs here.
def on_tilt(handler) -> None:
    pass


def on_tag(handler) -> None:
    pass
