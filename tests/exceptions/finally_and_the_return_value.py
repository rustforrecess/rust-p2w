# Rule 12: the value is worked out first; a list it names can still change.
def number():
    x = 1
    try:
        return x
    finally:
        x = 2
        print("x is now", x)

def a_list():
    xs = [1]
    try:
        return xs
    finally:
        xs.append(2)

def from_handler():
    log = ["start"]
    try:
        raise ValueError("bump")
    except ValueError:
        return len(log)
    finally:
        log.append("end")
        print(log)

print(number())
print(a_list())
print(from_handler())
