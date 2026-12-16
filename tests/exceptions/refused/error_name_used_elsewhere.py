# refuses: Give the error a name you don't use anywhere else
e = 5
try:
    print(int("x"))
except ValueError as e:
    print(e)
print("done")
