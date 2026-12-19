# np.maximum and np.minimum pick from each pair of items; np.outer makes a
# table of every product.
import numpy as np

left = np.array([40, -120, 85, 0])
right = np.array([55, 30, -200, 0])
print(np.maximum(left, right), np.minimum(left, right))

# Keeping motor power inside -100..100.
power = np.minimum(np.maximum(left, -100), 100)
print(power, np.maximum(-100, right))

volts = np.array([7.4, 8.25, 6.9])
print(np.maximum(volts, 7), np.minimum(volts, np.array([8, 8, 8])))
print(np.maximum(left, 2.5), np.minimum(3, volts))
print(np.maximum(2, 3), np.minimum(2, 3), np.maximum(3, 2.5), np.minimum(2.5, 3))

grid = np.array([[1, 8], [5, 2]])
print(np.maximum(grid, grid.T))
print(np.minimum(grid, 4))
print(np.maximum(grid[:, 0], grid[1]))

# nan wins; of 0.0 and -0.0 the second is picked.
nan = float("nan")
print(np.maximum(np.array([1.0, nan, 3.0]), np.array([2.0, 1.0, nan])))
print(np.minimum(np.array([1.0, nan, 3.0]), np.array([2.0, 1.0, nan])))
print(np.maximum(np.array([0.0, -0.0]), np.array([-0.0, 0.0])))
print(np.minimum(np.array([0.0, -0.0]), np.array([-0.0, 0.0])))
near = np.isclose(volts, 7.4)
print(np.maximum(near, np.isclose(volts, 6.9)), np.minimum(near, near))

# A times table, and gear ratios: every wheel gear against every motor gear.
print(np.outer(np.array([1, 2, 3]), np.array([1, 2, 3, 4])))
wheel = np.array([36, 60])
motor = np.array([12, 18, 24])
print(np.outer(wheel, 1 / motor))
print(np.outer(grid, np.array([1.5, 2])))
print(np.outer(volts, 2), np.outer(3, wheel))
print(np.outer(wheel, motor).shape, np.outer(wheel, motor).T[2])
