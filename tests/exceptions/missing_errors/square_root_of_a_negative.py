import math

x = -1.0
try:
    print(math.sqrt(x))
except ValueError:
    print("ValueError")
