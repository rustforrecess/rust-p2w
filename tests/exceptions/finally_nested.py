# Rules 11 and 13: inner first, and an error in `finally` replaces the one on
# its way out.
def inner():
    try:
        try:
            raise ValueError("first")
        finally:
            print("inner finally")
    finally:
        print("outer finally")

def replaces():
    try:
        raise ValueError("first")
    finally:
        raise KeyError("second")

try:
    inner()
except ValueError as e:
    print("caught", e)
try:
    replaces()
except ValueError:
    print("wrong: replaced")
except KeyError as e:
    print("caught", e)
