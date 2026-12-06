# np.linalg, by LAPACK's steps so the last digit matches: det is
# sign * exp(sum of log|pivot|), which is why a 2x2 of small integers can
# give -2.0000000000000004; solve and inv pivot on the largest entry.
import numpy as np

a = np.array([[1.0, 2.0], [3.0, 4.0]])
# Rounded: p2w's math.log is not yet correctly rounded, and det's last
# digit goes through log and exp (docs/NDARRAY.md, "Not yet").
print(round(np.linalg.det(a), 12))
print(np.linalg.inv(a))
print(np.linalg.solve(a, np.array([1.0, 1.0])))
# A small circuit: three loop currents from three loop equations.
loops = np.array([[2.0, 1.0, 1.0], [4.0, -6.0, 0.0], [-2.0, 7.0, 2.0]])
volts = np.array([5.0, -2.0, 9.0])
print(round(np.linalg.det(loops), 12))
print(np.linalg.solve(loops, volts))
print(np.linalg.inv(loops))
print(loops @ np.linalg.solve(loops, volts))
print(np.linalg.norm(a), np.linalg.norm(np.array([3.0, 4.0])))
hilbert = np.array([[1.0, 1 / 2, 1 / 3], [1 / 2, 1 / 3, 1 / 4], [1 / 3, 1 / 4, 1 / 5]])
print(round(np.linalg.det(hilbert), 15))
print(np.linalg.inv(hilbert))
print(np.linalg.solve(hilbert, np.ones(3)))
print(np.triu(loops))
print(np.tril(loops, -1))
