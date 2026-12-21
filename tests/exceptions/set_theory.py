# Subsets, supersets, disjoint sets and the in-place set methods.

evens = {2, 4, 6, 8}
small = {2, 4}
odds = {1, 3, 5}
empty = set()

# subset and superset, written as comparisons
print(small <= evens, evens <= small, evens <= evens)
print(small < evens, evens < evens, evens < small)
print(evens >= small, small >= evens, evens >= evens)
print(evens > small, evens > evens, small > evens)
print(empty <= small, empty < small, empty < empty, empty <= empty)
print(small < odds, small > odds, small <= odds, small >= odds)
print({"left", "right"} <= {"left", "right", "stop"})
print({(0, 1)} < {(0, 1), (2, 3)})
if small < evens:
    print("a proper subset")
if not evens <= odds:
    print("not a subset")
print(sorted([s for s in [evens, small, empty] if s <= small], key=len))

# disjoint
print(evens.isdisjoint(odds), evens.isdisjoint(small), empty.isdisjoint(empty))
print(evens.isdisjoint([1, 3]), evens.isdisjoint((8, 9)), evens.isdisjoint("ab"))
print(evens.isdisjoint(range(1, 3)))

# the in-place methods change the set every name shares
seen = {1, 2}
same = seen
print(seen.update({2, 3}))
print(sorted(seen), sorted(same))
seen.update([9, 9, 1])
seen.update((7,))
seen.update(range(20, 22))
print(sorted(same))
seen.update(seen)
print(len(seen))

seen.intersection_update({1, 2, 3, 50})
print(sorted(same))
seen.difference_update([2, 60])
print(sorted(same))
seen.symmetric_difference_update({3, 4})
print(sorted(same))
seen.difference_update(seen)
print(len(same), same)

words = {"go"}
words.update("ab")
print(sorted(words))


class Robot:
    def __init__(self):
        self.visited = set()

    def visit(self, places):
        self.visited.update(places)
        return len(self.visited)


r = Robot()
print(r.visit(["dock", "ramp"]), r.visit({"ramp", "bay"}))
print(r.visited >= {"dock"}, r.visited.isdisjoint({"roof"}))


def is_partition(parts, whole):
    union = set()
    for p in parts:
        if not union.isdisjoint(p):
            return False
        union.update(p)
    return union == whole


print(is_partition([{1, 2}, {3}, {4, 5}], {1, 2, 3, 4, 5}))
print(is_partition([{1, 2}, {2, 3}], {1, 2, 3}))

# several sets (or any iterables) in one call
north = {"dock", "ramp"}
print(sorted(north.union({"bay"}, ["roof", "dock"], ("yard",))))
print(sorted({1, 2, 3, 4}.intersection({2, 3, 4}, [3, 4, 9], range(4, 9))))
print(sorted({1, 2, 3, 4}.difference({1}, [2], (9,))))
print(sorted(north))
north.update({"bay"}, ["roof"], "ab")
print(sorted(north))
north.intersection_update({"bay", "roof", "a", "b"}, ["bay", "a", "zzz"])
print(sorted(north))
north.difference_update(["a"], {"nothing"}, ("bay",))
print(len(north), north)


def order(label, value):
    print("made", label)
    return value


print(sorted(order("first", {1}).union(order("second", [2]), order("third", (3,)))))
