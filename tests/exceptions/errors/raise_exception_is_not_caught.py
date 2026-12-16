# `Exception` can be raised, and no class `except` accepts here catches it.
try:
    raise Exception("anything")
except (ValueError, OSError, RuntimeError):
    print("wrong")
