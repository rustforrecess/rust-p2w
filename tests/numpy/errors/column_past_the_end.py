# A column past the end is axis 1, with the row count's partner size.
import numpy as np

grid = np.array([[0, 1, 0], [1, 1, 0]])
print(grid[1, 2])
print(grid[1, 5])
