# Rule 18: a failed operation leaves its container as it was.
def slowness(speed):
    return 60 // speed

speeds = [3, 2, 0, 1]
try:
    speeds = sorted(speeds, key=slowness)
except ZeroDivisionError:
    print(speeds)
try:
    speeds = [slowness(s) for s in speeds]
except ZeroDivisionError:
    print(speeds)
try:
    speeds.remove(99)
except ValueError:
    print(speeds)
try:
    speeds.pop(99)
except IndexError:
    print(speeds)
mixed = [3, "a", 1]
try:
    mixed.sort()
except TypeError:
    print(mixed)
ports = {"a": 1}
try:
    ports["b"] = ports["c"]
except KeyError:
    print(ports)
