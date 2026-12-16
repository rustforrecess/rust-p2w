import math

x = 0.0
try:
    print(math.log(x))
except ValueError:
    print("ValueError")
