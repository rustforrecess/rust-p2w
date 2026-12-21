# A set method takes an array as it takes any other iterable.

import numpy as np

readings = np.array([3.0, 1.0, 3.0, 2.0])
seen = set(readings)
print(len(seen), 2.0 in seen)
tags = {1.0}
print(len(tags.union(readings)))
tags.update(readings)
print(len(tags), tags.isdisjoint(np.array([9.0])), tags >= set(readings))
print(len(tags.intersection(np.array([2.0, 5.0]))), tags.issuperset(readings))
tags.difference_update(np.array([1.0]))
print(len(tags), 1.0 in tags)
