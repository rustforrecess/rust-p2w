# refuses: your program will carry on as if it had worked
try:
    print(int("x"))
except ValueError:
    pass
