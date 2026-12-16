# refuses: write `raise` on its own
try:
    print(int("x"))
except ValueError as e:
    raise e
