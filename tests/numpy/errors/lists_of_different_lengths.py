# Adding arrays of different lengths: NumPy lists both shapes.
import numpy as np

left = np.array([1.0, 2.0, 3.0])
right = np.array([0.5, 0.5])
print(left + left)
print(left + right)
