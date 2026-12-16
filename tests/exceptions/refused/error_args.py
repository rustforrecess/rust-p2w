# refuses: To use its message, write `str(e)`
try:
    print(int("x"))
except ValueError as e:
    print(e.args)
