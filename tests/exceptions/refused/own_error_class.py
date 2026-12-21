# refuses: isn't one of Python's built-in errors
class Jammed(Exception):
    pass

try:
    print(int("x"))
except Jammed:
    print("jammed")
