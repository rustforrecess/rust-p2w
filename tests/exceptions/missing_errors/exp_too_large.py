import math

x = 1000.0
try:
    print(math.exp(x))
except OverflowError:
    print("OverflowError")
