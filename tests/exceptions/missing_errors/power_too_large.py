x = 10.0
n = 400
try:
    print(x ** n)
except OverflowError:
    print("OverflowError")
