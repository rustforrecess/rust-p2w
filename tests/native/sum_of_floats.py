# sum() of floats keeps what each step loses to rounding and puts it back at
# the end, as CPython does from 3.12 on. A plain loop does not.
steps = [0.1] * 10
total = 0.0
for s in steps:
    total += s
print(total, sum(steps))

print(sum([0.1, 0.2, 0.3]))
print(sum((0.1, 0.7, 0.2)))

# A big number in the middle swallows the small ones in a plain loop.
print(sum([1e16, 1.0, -1e16]))
print(sum([3.3, 1e17, 4.4, -1e17, 0.1]))

# An int or a bool among the floats is added plainly.
print(sum([1, 0.1, 0.2, 0.3]))
print(sum([0.1, 0.2, 1, 0.3, True, 0.4]))
print(sum([7, 2, 0.5, 0.1, 0.2]))

# Past the largest float it stays infinite.
print(sum([1e308, 1e308, -1e308]))
print(sum([1e308, -1e308, 1e308, 1e308]))

print(sum([-0.0]), sum([]), sum([1, 2, 3]), sum([2.5]), sum([True, True]))

# A place to start from.
print(sum([0.1, 0.2], 10), sum([0.1, 0.2], 0.3), sum([1, 2], 0.5))
print(sum([0.1] * 3, 1e16), sum([4, 5], 6), sum([], 2.5), sum([0.5], True))
print(sum([0.1, 0.2], start=0.3))

laps = {"red": 12.3, "blue": 11.9, "green": 12.7}
print(sum(laps.values()), sum([laps[k] for k in laps]) / len(laps))
print(sum({0.25, 0.5}), sum(x * 0.1 for x in range(10)))
