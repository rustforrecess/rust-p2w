# refuses: a promise in the program was broken
def drive(speed):
    if speed < 0:
        raise AssertionError("speed must be at least 0")
    return speed

try:
    print(drive(-1))
except AssertionError as e:
    print("hidden:", e)
