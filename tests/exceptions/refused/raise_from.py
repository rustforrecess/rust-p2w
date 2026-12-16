# refuses: raise the error on its own
try:
    print(int("x"))
except ValueError as e:
    raise RuntimeError("damaged") from e
