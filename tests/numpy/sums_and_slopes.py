# Running totals, differences, the trapezoid rule, and closeness tests:
# the pieces of numerical integration and differentiation.
import numpy as np

steps = np.array([1, 2, 3, 4])
print(np.cumsum(steps), steps.cumsum())
print(np.cumsum(np.array([0.1, 0.2, 0.3])))
t = np.linspace(0, 1, 11)
height = t ** 2
print(np.diff(height))
print(np.diff(height) / np.diff(t))
print(np.trapezoid(height, t))
print(np.trapezoid(np.array([1.0, 2.0, 3.0])))
# Rounded: p2w's sin is correctly rounded, NumPy's is not (and differs by
# platform), so a full-precision sum of 101 sines can differ in its last
# digit.
print(round(np.trapezoid(np.sin(np.linspace(0, np.pi, 101)), dx=np.pi / 100), 14))
print(np.isclose(np.array([1.0, 2.0]), np.array([1.0, 2.1])))
print(repr(np.isclose(np.array([1.0]), np.array([1.0]))))
print(np.isclose(0.1 + 0.2, 0.3), 0.1 + 0.2 == 0.3)
print(np.allclose(height, t * t), np.allclose(height, t))
print(np.sum(np.isclose(height, 0.25)))
