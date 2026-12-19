import numpy as np

# Wheel speeds from four test runs, in metres per second.
speeds = np.array([0.4, 1.25, 0.9, 1.6])

in_cm = [float(s) * 100 for s in speeds]
print(in_cm)

too_fast = [float(s) for s in speeds if s > 1.0]
print(too_fast)

# Each row is one run: left wheel, right wheel.
runs = np.array([[0.4, 0.5], [1.25, 1.0], [0.9, 0.9]])

gaps = [float(row[0] - row[1]) for row in runs]
print(gaps)

straight = [i for i, row in enumerate(runs) if row[0] == row[1]]
print(straight)

wheels = [float(w) for row in runs for w in row]
print(wheels)

by_run = {i: float(row.sum()) for i, row in enumerate(runs)}
print(by_run)

seen = {float(s) > 1.0 for s in speeds}
print(len(seen))


def fastest(table):
    return [float(row.max()) for row in table]


print(fastest(runs))
