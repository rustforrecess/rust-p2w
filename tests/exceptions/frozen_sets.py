# A frozenset is a set that can't change, so it can be a member of a set
# or a key of a dict: sets of sets.

evens = frozenset([2, 4, 6])
small = frozenset({2, 4})
nothing = frozenset()
print(len(evens), 4 in evens, 5 in evens, len(nothing))
print(evens, nothing, frozenset([7]))
print(sorted(evens), sorted(frozenset("ramp")))

# equal to a set with the same members, and to another frozenset
print(evens == {2, 4, 6}, {2, 4, 6} == evens, evens == frozenset((6, 4, 2)), evens != small)
print(small <= evens, small < evens, evens >= {2}, evens.issuperset([2]), evens.isdisjoint({1}))

# the operators give the kind on the left
both = evens | {8}
print(sorted(both), both == frozenset([2, 4, 6, 8]))
mixed = {8} | evens
mixed.add(10)
print(sorted(mixed))
print(sorted(evens & small), sorted(evens - small), sorted(evens ^ {2, 9}))
print(sorted(evens.union([1])), sorted(evens.intersection(small)), sorted(evens.difference(small)))
print(sorted(evens.symmetric_difference({2, 9})), sorted(evens.copy()))

# sets of sets
families = {frozenset({1, 2}), frozenset({3}), frozenset({2, 1})}
print(len(families), frozenset({3}) in families, frozenset({4}) in families)
families.add(frozenset([3]))
families.add(frozenset())
print(len(families), sorted([len(f) for f in families]))

# keys of a dict
visits = {frozenset({"dock", "ramp"}): 2}
visits[frozenset({"ramp", "dock"})] += 1
visits[frozenset({"bay"})] = 1
print(len(visits), visits[frozenset(["dock", "ramp"])])

# inside a tuple key, and a frozenset of tuples
grid = {(frozenset({1}), 0): "a"}
print(grid[(frozenset([1]), 0)], len(frozenset([(1, 2), (1, 2), (3, 4)])))


def power_set(items):
    subsets = {frozenset()}
    for item in items:
        subsets = subsets | {s | {item} for s in subsets}
    return subsets


p = power_set([1, 2, 3])
print(len(p), sorted([str(sorted(s)) for s in p]))
print(all(s <= frozenset([1, 2, 3]) for s in p))

parts = [frozenset({1, 2}), frozenset({3}), frozenset({4, 5})]
whole = frozenset()
for part in parts:
    whole = whole | part
print(sorted(whole), len(set(parts)))

total = 0
for x in evens:
    total += x
print(total, sum(evens), min(evens), max(evens), list(small) == [2, 4] or list(small) == [4, 2])
if evens and not nothing:
    print("truth")
print(isinstance(evens, frozenset), isinstance({1}, frozenset), isinstance(evens, set))
print(frozenset(evens) == evens, len(frozenset(range(4))), set(evens) == evens)

# it can't change, and a plain set still can't be a member
for attempt in range(4):
    try:
        if attempt == 0:
            evens.add(8)
        elif attempt == 1:
            evens.update({8})
        elif attempt == 2:
            bad = {{1, 2}}
        else:
            bad = {frozenset([[1]])}
    except AttributeError as e:
        print("AttributeError:", e)
    except TypeError as e:
        print("TypeError:", e)
print(sorted(evens))
