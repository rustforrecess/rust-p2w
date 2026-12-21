# refuses: would hide any error that is on its way out
def f():
    try:
        return int("x")
    finally:
        return 0

print(f())
