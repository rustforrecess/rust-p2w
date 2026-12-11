"""The robot module (docs/ROBOT.md).

One file, two worlds (docs/UNITS.md, step 2). CPython imports it as written,
so a robot program runs there. p2w builds the same file into a program, with
one difference: the functions under "The host" are the hardware's, so p2w
takes each from its host table (src/hostmod.rs: the browser simulator, the
step debugger, a test host or the board) and splices in the rest. Here they
are stand-ins for a robot alone on a flat floor: nothing in range, no ring
edge, level, free. A test keeps them in step with the table.

A program reads measurements with their units (docs/UNITS.md, step 3):
distance() is a distance, tilt() an angle. A state is an enum member:
tilt_state() is a Tilt, and a Tilt is the angle where that state begins, so
`robot.tilt() >= robot.Tilt.FLIPPED` and
`robot.tilt_state() == robot.Tilt.FLIPPED` are both questions about angles.
tag_state() is a Tag, which isn't a measurement.
"""

from enum import Enum

from units import AngleEnum, degrees, mm


class Tilt(AngleEnum):
    """How far the robot leans. Each state is the angle where it begins; the
    robot stays FLIPPED until it comes back 10 degrees below 150."""

    LEVEL = 0
    TILTED = 30
    FLIPPED = 150


class Tag(Enum):
    """Whether another robot's IR beam has the robot pinned."""

    FREE = 0
    TAGGED = 1
    IMMUNE = 2


# The host. Names starting with `_` are the module's own: a program uses
# distance(), tilt(), tilt_state() and tag_state() below.


def set_motor(left: int, right: int) -> None:
    pass


def stop() -> None:
    pass


def read_line(sensor: int) -> bool:
    return False


# A handler is the name of a function with no arguments; a robot alone on a
# flat floor never tips or gets tagged, so it never runs here.
def on_tilt(handler) -> None:
    pass


def on_tag(handler) -> None:
    pass


def _distance_mm(sensor: int) -> int:
    return 2000


def _tilt_deg() -> float:
    return 0.0


def _tilt_code() -> int:
    return 0


def _tag_code() -> int:
    return 0


# What a program reads.


def distance(sensor):
    """How far the nearest thing is in front of distance sensor `sensor`."""
    return mm(_distance_mm(sensor))


def tilt():
    """How far the robot leans from level, as an angle."""
    return degrees(_tilt_deg())


def tilt_state():
    """The Tilt the robot is in."""
    code = _tilt_code()
    if code == 2:
        return Tilt.FLIPPED
    if code == 1:
        return Tilt.TILTED
    return Tilt.LEVEL


def tag_state():
    """The Tag the robot is in."""
    code = _tag_code()
    if code == 2:
        return Tag.IMMUNE
    if code == 1:
        return Tag.TAGGED
    return Tag.FREE
