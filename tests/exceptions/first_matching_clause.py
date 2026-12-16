# Rule 1: clauses are tried in order, and a parent class matches its children.
def look_up(kind):
    readings = {"left": 12}
    speeds = [3, 5]
    try:
        if kind == "key":
            return readings["right"]
        if kind == "index":
            return speeds[7]
        return 10 // (kind == "fine")
    except LookupError:
        print(kind, "caught as LookupError")
    except KeyError:
        print(kind, "never reached: LookupError came first")
    except (ValueError, ZeroDivisionError):
        print(kind, "caught by the tuple")
    return -1

print(look_up("key"))
print(look_up("index"))
print(look_up("zero"))
print(look_up("fine"))
