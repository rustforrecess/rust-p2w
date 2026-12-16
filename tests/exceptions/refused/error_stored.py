# refuses: To use its message, write `str(e)`
last = []
try:
    print(int("x"))
except ValueError as e:
    last.append(e)
