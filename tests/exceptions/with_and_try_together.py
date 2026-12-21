# Rules 11, 19 and 21 at once: `with` and `try` inside each other, and errors
# that start on the way out.
class Gate:
    def __init__(self, name, sticks):
        self.name = name
        self.sticks = sticks

    def __enter__(self):
        print("open", self.name)
        return self

    def __exit__(self, kind, value, trace):
        if kind is None:
            print("close", self.name)
        else:
            print("slam", self.name)
        if self.sticks:
            raise OSError(self.name + " sticks")

def bad_cleanup():
    # The error starts in the `finally`, after `return` was reached.
    with Gate("outer", False) as a:
        try:
            return "never returned"
        finally:
            print(10 // 0)

def inner_sticks():
    # The inner __exit__ raises, so the outer one is told of an error.
    with Gate("outer", False) as a:
        with Gate("inner", True) as b:
            return "never returned"

def again():
    try:
        raise ValueError("first")
    except ValueError:
        with Gate("inside a clause", False) as g:
            raise

def handled_inside():
    with Gate("calm", False) as g:
        for n in [2, 0, 5]:
            try:
                print(10 // n)
            except ZeroDivisionError:
                print("skipped", n)
                continue
            if n == 5:
                return n
    return "not reached"

for f in range(4):
    try:
        if f == 0:
            print(bad_cleanup())
        elif f == 1:
            print(inner_sticks())
        elif f == 2:
            print(again())
        else:
            print(handled_inside())
    except ZeroDivisionError:
        print("caught ZeroDivisionError")
    except OSError as e:
        print("caught", e)
    except ValueError as e:
        print("caught", e)
