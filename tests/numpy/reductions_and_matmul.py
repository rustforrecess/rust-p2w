# Sums, means and the matrix product. A float sum uses NumPy's own order
# (eight running totals, halves above 128 items), so even the last digit of
# a long sum matches.
import numpy as np

readings = np.array([1.0, 2.5, 3.0])
print(np.sum(readings), readings.mean(), readings.max(), readings.min(), readings.argmax())
print(np.sum(np.linspace(0, 1, 100)))
print(np.sum(np.linspace(0, 1, 1000)))
print(np.sum(np.linspace(0, 0.1, 37) ** 2))
print(np.sum(np.linspace(0, 0.1, 300) ** 2))
counts = np.array([4, 1, 3])
print(np.sum(counts), counts.max(), counts.argmax())
turn = np.array([[0.0, -1.0], [1.0, 0.0]])
print(turn @ turn)
print(turn @ np.array([1.0, 0.0]))
m = np.array([[1.0, 2.0], [3.0, 4.0]])
print(m @ m)
print(np.array([1, 1]) @ np.array([[1, 2], [3, 4]]))
print(counts.dot(counts), readings @ readings)
