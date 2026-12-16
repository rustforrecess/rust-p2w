# Rule 16: print() has already written what came before the failing value.
class Gauge:
    def __init__(self, level):
        self.level = level

    def __repr__(self):
        if self.level < 0:
            raise ValueError("bad gauge")
        return "Gauge(" + str(self.level) + ")"

try:
    print("tank", Gauge(3), Gauge(-1), "never")
except ValueError as e:
    print("|", e)
try:
    print([Gauge(1), Gauge(-1)])
except ValueError as e:
    print("|", e)
