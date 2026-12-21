# The two arrays must have the same shape.
import numpy as np

left = np.array([40, 55, 70])
right = np.array([30, 65])
print("comparing")
print(np.maximum(left, right))
