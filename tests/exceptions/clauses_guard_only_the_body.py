# Rule 3: an error in `else` or in a handler goes past the clauses beside it.
def in_else():
    try:
        print("body")
    except ValueError:
        print("wrong: the body did not fail")
    else:
        raise ValueError("from else")

def in_handler():
    try:
        raise KeyError("lidar")
    except KeyError:
        raise ValueError("from handler")
    except ValueError:
        print("wrong: a clause beside this one")

try:
    in_else()
except ValueError as e:
    print("outside caught", e)
try:
    in_handler()
except ValueError as e:
    print("outside caught", e)
