# Methods the runtime calls by itself: an error must come back out of them.
class Part:
    def __init__(self, size):
        if size < 0:
            raise ValueError("a part can't have size " + str(size))
        self.size = size

    def __eq__(self, other):
        if self.size == 0:
            raise RuntimeError("can't compare an empty part")
        return self.size == other.size

    def __add__(self, other):
        return Part(self.size - other.size)

    def __len__(self):
        return 10 // self.size

def attempt(which):
    try:
        if which == 0:
            print(Part(-1).size)
        elif which == 1:
            print(Part(0) == Part(1))
        elif which == 2:
            print((Part(1) + Part(2)).size)
        elif which == 3:
            print(len(Part(0)))
        elif which == 4:
            print([Part(0)].index(Part(3)))
        else:
            print(Part(2) == Part(2), len(Part(2)))
    except ValueError as e:
        print("ValueError", e)
    except RuntimeError as e:
        print("RuntimeError", e)
    except ZeroDivisionError:
        print("ZeroDivisionError")

for i in range(6):
    attempt(i)
