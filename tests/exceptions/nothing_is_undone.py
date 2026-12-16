# Rules 16 and 17: what happened before the error stays.
log = []
speed = 5
left = 0
right = 0
slots = [0, 0]

def note(x):
    log.append(x)
    return x

try:
    note("a")
    speed = note(10) // 0
except ZeroDivisionError:
    print(speed, log)
try:
    left, right = [1, 2, 3]
except ValueError:
    print(left, right)
try:
    left, slots[5] = 8, 9
except IndexError:
    print(left, slots)
try:
    slots[0] = 1
    slots[1] = 10 // slots[1]
except ZeroDivisionError:
    print(slots)
