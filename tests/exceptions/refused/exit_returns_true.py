# refuses: This would hide every error in the `with` block
class Quiet:
    def __enter__(self):
        return self

    def __exit__(self, kind, value, trace):
        return True

with Quiet() as q:
    print(int("x"))
