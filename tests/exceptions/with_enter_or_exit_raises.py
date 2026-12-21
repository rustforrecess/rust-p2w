# Rules 20 and 21.
class Door:
    def __init__(self, fails):
        self.fails = fails

    def __enter__(self):
        if self.fails == "enter":
            raise ValueError("stuck shut")
        return self

    def __exit__(self, kind, value, trace):
        print("exit")
        if self.fails == "exit":
            raise KeyError("stuck open")

def go(fails):
    with Door(fails) as d:
        print("inside")
        raise RuntimeError("tripped")

for fails in ["enter", "exit", "neither"]:
    try:
        go(fails)
    except ValueError as e:
        print("ValueError", e)
    except KeyError as e:
        print("KeyError", e)
    except RuntimeError as e:
        print("RuntimeError", e)
