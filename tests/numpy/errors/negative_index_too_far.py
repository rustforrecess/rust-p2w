# A negative index counts from the end, and the error names it as written.
import numpy as np

readings = np.array([12.5, 13.0, 12.8])
print(readings[-3])
print(readings[-4])
