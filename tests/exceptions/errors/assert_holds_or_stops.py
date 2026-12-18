# `assert` checks a promise. While it holds nothing happens; the message is
# only worked out when it fails.
def describe(name):
    print("describing", name)
    return name + " is out of range"

def set_speed(left, right):
    assert -100 <= left <= 100, describe("left")
    assert -100 <= right <= 100, describe("right")
    return (left + right) / 2

print(set_speed(40, 60))

battery = None
readings = [7.9, 8.1, 8.0]
if len(readings) > 2:
    battery = sum(readings) / len(readings)
assert battery is not None
assert battery > 6, f"battery is at {battery}"
assert readings and not []
print(round(battery, 2))

# A failed check is not for catching: `finally` still tidies up.
try:
    print(set_speed(40, 160))
finally:
    print("motors off")
print("not reached")
