# NumPy answers nan or inf where Python's own math stops with an error.
import numpy as np

a = np.array([-4.0, 0.0, 9.0])
print(np.sqrt(a))
print(np.log(a))
print(np.exp(np.array([-1000.0, 0.0, 1000.0])))
print(np.array([0.0, 2.0]) ** -1.0)
print(np.array([-8.0, 4.0]) ** 0.5)
print(np.array([10.0, -10.0, 1.5]) ** 401.0)
print(np.sin(np.array([1e308 * 10, 0.0])))
print(np.array([-1e308 * 10, 1.0]), np.log(np.array([-1.0, 10.0 ** 12])))
print(np.sqrt(np.array([[-1.0, 1.0], [4.0, 9.0]])))
