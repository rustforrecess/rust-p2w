# Item-by-item arithmetic, with a plain number used against every item, and
# views: a row of a matrix, a column, and .T share the matrix's numbers, so
# writing through a view changes the matrix, as in NumPy.
import numpy as np

speeds = np.array([1.0, 2.5, 3.0])
laps = np.array([1, 2, 3])
print(speeds + laps)
print(speeds * 2)
print(2 * speeds)
print(1 / laps)
print(-speeds)
x = np.linspace(0, 2, 5)
print(x ** 2)
print(2 ** np.arange(6))
print(np.arange(4) ** 2)
print(x ** 0.5)
print(np.sqrt(np.array([1.0, 2.0, 3.0])))
m = np.array([[1.0, 2.0], [3.0, 4.0]])
print(m.T)
print(m[0, 1], m[1])
print(m[:, 0])
row = m[0]
row[0] = 9.0
print(m)
m[1, :] = 7
print(m)
m.T[0, 1] = 5
print(m)
print(np.arange(10)[::2], np.arange(10)[-3:])
for lap in laps:
    print(lap)
