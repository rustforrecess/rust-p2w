# Rule 8, with nothing outside to catch it.
try:
    raise KeyError("lidar")
except KeyError as e:
    print("saw", e)
    raise
