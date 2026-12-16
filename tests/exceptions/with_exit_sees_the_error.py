# Rules 22 and 23.
class Watch:
    def __enter__(self):
        return self

    def __exit__(self, kind, value, trace):
        if kind is None and value is None and trace is None:
            print("no error")
        elif value is not None:
            print("there was an error")
        return False

with Watch() as w:
    print("fine")
try:
    with Watch() as w:
        raise ValueError("oops")
except ValueError as e:
    print("still raised:", e)
