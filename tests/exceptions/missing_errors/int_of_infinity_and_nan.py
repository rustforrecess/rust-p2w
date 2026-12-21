big = 1e308 * 10
try:
    print(int(big))
except OverflowError:
    print("OverflowError")
try:
    print(int(big - big))
except ValueError:
    print("ValueError")
