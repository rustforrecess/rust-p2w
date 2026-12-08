# An index past the end of a 1-D array: NumPy names the axis and its size.
import numpy as np

readings = np.array([12.5, 13.0, 12.8])
print(readings[2])
print(readings[3])
