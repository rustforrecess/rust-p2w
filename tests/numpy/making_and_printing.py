# Making arrays, and printing them exactly as NumPy does: every item padded
# to one width, `1.` for a whole float, exponent form when the sizes are
# far apart, lines wrapped at 75 characters, and repr() as array(...).
import numpy as np

readings = np.array([1.0, 2.5, 3.0])
print(readings)
print(repr(readings))
counts = np.array([1, 2, 3])
print(counts)
print(repr(counts))
print(readings.shape, readings.ndim, readings.size, len(readings))
grid = np.array([[1.0, 2.0], [3.0, 4.0]])
print(grid)
print(repr(grid))
print(np.zeros(3), np.ones((2, 3)))
print(np.eye(3))
print(np.arange(5), np.arange(1, 2, 0.25))
print(np.linspace(0, 1, 5))
print(np.linspace(0, 1, 7))
print(np.arange(30.0))
print(repr(np.arange(30.0)))
print(np.array([1e-5, 1.0]))
print(np.array([1e10, 1.5]))
print(np.array([-1.5, 2.0, -0.25]))
print(np.array([0.1 + 0.2, 1 / 3]))
print(np.sin(np.linspace(0, np.pi, 4)))
