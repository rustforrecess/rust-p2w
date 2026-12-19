# Which objects can be a dict key or go in a set.


class Tag:
    """Equal when the numbers match, and says how to hash."""

    def __init__(self, number):
        self.number = number

    def __eq__(self, other):
        return self.number == other.number

    def __hash__(self):
        return self.number


class Marker:
    """Neither method: only the very same marker matches."""

    def __init__(self, number):
        self.number = number


class Reading:
    """Equal by value, but no __hash__: not allowed as a key."""

    def __init__(self, cm):
        self.cm = cm

    def __eq__(self, other):
        return self.cm == other.cm


class WideTag(Tag):
    """Inherits both methods from Tag."""


class LooseTag(Tag):
    """Its own __eq__ and no __hash__ of its own: not allowed as a key."""

    def __eq__(self, other):
        return True


class FixedTag(LooseTag):
    """Says how to hash again, so it is allowed."""

    def __hash__(self):
        return 1


def attempt(label, value):
    try:
        found = {value: label}
        print(label, "is a key:", len(found))
    except TypeError as e:
        print(label, "TypeError:", e)


seen = {Tag(7): "dock"}
print(Tag(7) in seen, Tag(8) in seen)
print(seen[Tag(7)])
seen[Tag(7)] = "ramp"
seen[Tag(9)] = "goal"
print(len(seen), seen[Tag(7)])

tags = {Tag(1), Tag(1), Tag(2)}
print(len(tags), Tag(2) in tags, Tag(3) in tags)
tags.add(Tag(2))
print(len(tags))

first = Marker(1)
markers = {first: "start"}
print(first in markers, Marker(1) in markers)

attempt("tag", Tag(4))
attempt("marker", Marker(4))
attempt("reading", Reading(4))
attempt("wide tag", WideTag(4))
attempt("loose tag", LooseTag(4))
attempt("fixed tag", FixedTag(4))
attempt("pair with a reading", (1, Reading(4)))

try:
    print(Reading(3) in {1, 2})
except TypeError as e:
    print("TypeError:", e)

try:
    readings = set()
    readings.add(Reading(3))
except TypeError as e:
    print("TypeError:", e)

print(Reading(3) in [Reading(3)], Reading(3) == Reading(3))
depths = {}
depths[Reading(5)] = "deep"
