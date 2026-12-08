# Two grids whose shapes can't be combined.
import numpy as np

a = np.array([[1, 2, 3], [4, 5, 6]])
b = np.array([[1, 0], [0, 1]])
print(a * a)
print(a * b)
