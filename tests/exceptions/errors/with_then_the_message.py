# Rules 15 and 19.
class Motor:
    def __enter__(self):
        print("on")
        return self

    def __exit__(self, kind, value, trace):
        print("off")

with Motor() as m:
    raise ValueError("jammed")
