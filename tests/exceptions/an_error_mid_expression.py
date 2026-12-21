# Values already worked out when a later part raises. On native each must
# still be released.
def words(n):
    if n == 0:
        raise ValueError("no words")
    return ["word"] * n

def join(a, b, c):
    return len(a) + len(b) + len(c)

for n in [2, 0]:
    try:
        print(words(1) + words(n) + words(3))
    except ValueError as e:
        print(e)
    try:
        print(join(words(4), words(n), words(1)))
    except ValueError as e:
        print(e)
    try:
        print({"a": words(1), "b": words(n)})
    except ValueError as e:
        print(e)
    try:
        print(str(words(1)) + "/" + str(words(n)))
    except ValueError as e:
        print(e)
