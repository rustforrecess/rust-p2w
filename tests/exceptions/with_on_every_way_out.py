# Rule 19: __exit__ runs exactly once, whichever way the body ends.
class Motor:
    def __init__(self, name):
        self.name = name

    def __enter__(self):
        print("on", self.name)
        return self

    def __exit__(self, kind, value, trace):
        print("off", self.name)

def speed():
    print("working out the speed")
    return 7

def run(how):
    for lap in range(2):
        with Motor(how) as m:
            if how == "return":
                return speed()
            if how == "break":
                break
            if how == "continue":
                continue
            if how == "raise":
                raise ValueError("jammed")
        print("after the with")
    return 0

for how in ["end", "return", "break", "continue"]:
    print(run(how))
try:
    run("raise")
except ValueError as e:
    print("caught", e)
