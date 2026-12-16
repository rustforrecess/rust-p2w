# An error leaving many calls at once, with a `finally` in each.
def descend(depth):
    marks = [depth]
    try:
        if depth == 0:
            raise ValueError("bottom")
        return descend(depth - 1) + marks[0]
    finally:
        if depth % 2 == 0:
            print("leaving", marks)

try:
    print(descend(5))
except ValueError as e:
    print(e)
