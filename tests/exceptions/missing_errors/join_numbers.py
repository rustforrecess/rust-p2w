def glue(things):
    return ",".join(things)

try:
    print(glue(["a", "b"]))
    print(glue([1, 2]))
except TypeError:
    print("TypeError")
