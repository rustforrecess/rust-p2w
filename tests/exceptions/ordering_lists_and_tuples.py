# Lists and tuples are ordered item by item, like words in a dictionary:
# the first place where they differ decides, and a shorter one that runs
# out first comes before the longer.

print([1, 2] < [1, 3], [1, 2] < [1, 2], [1, 2] <= [1, 2], [1, 2] < [1, 2, 0])
print([2] > [1, 9, 9], [1, 2] >= [1, 2, 0], [] < [0], [] < [], [] <= [])
print((1, 2) < (1, 3), (1, 2) > (1, 1, 5), (3,) >= (3,), () < (0,))
print([1, 2.5] < [1, 3], [True, 2] < [2, 0], ["dock", 2] < ["ramp", 1])
print([[1, 2], [3]] < [[1, 2], [4]], [(1, "a")] < [(1, "b")], [[1]] < [[1], []])

# sorted, sort, min and max use the same order
scores = [(3, "ramp"), (1, "dock"), (3, "bay"), (2, "yard")]
print(sorted(scores))
print(sorted(scores, reverse=True))
print(min(scores), max(scores))
rows = [[2, 1], [1, 5], [1], [], [1, 5, 0]]
print(sorted(rows))
rows.sort()
print(rows, min(rows), max(rows))
print(sorted(rows, reverse=True))
print(sorted([(2, [1]), (1, [9]), (2, [0])]))


def by_distance(stop):
    return (stop[1], stop[0])


stops = [("ramp", 4), ("dock", 1), ("bay", 4)]
print(sorted(stops, key=by_distance))

# equal items are passed over without being ordered
print([1, "a"] < [2, 5], [1, [2]] < [1, [2], "x"], (1, None) <= (1, None))

# a tie-break that can't be ordered is Python's TypeError
for attempt in range(5):
    try:
        if attempt == 0:
            print([1, "a"] < [1, 2])
        elif attempt == 1:
            print([1, 2] < (1, 3))
        elif attempt == 2:
            print(sorted([(1, "a"), (1, 2)]))
        elif attempt == 3:
            print([1] < 5)
        else:
            print((1, None) < (1, None))
    except TypeError:
        print("TypeError")
