# The class of each runtime error, caught by name and not by its words.
class Box:
    def __init__(self, full):
        if full:
            self.item = "key"

def fail(which, thing):
    if which == 0:
        return [1, 2][which + 5]
    if which == 1:
        return {"a": 1}["b"]
    if which == 2:
        return int("x1")
    if which == 3:
        return 1 // which - 1 // (which - 3)
    if which == 4:
        return len(thing)
    if which == 5:
        return Box(False).item
    if which == 6:
        return next(iter([1][1:]))
    if which == 7:
        return thing - 1
    if which == 8:
        return max([1][1:])
    return round(1.7976931348623157e308, -308)

for i in range(10):
    thing = [5, "text"][i == 7]
    try:
        fail(i, thing)
        print(i, "no error")
    except IndexError:
        print(i, "IndexError")
    except KeyError:
        print(i, "KeyError")
    except ValueError:
        print(i, "ValueError")
    except ZeroDivisionError:
        print(i, "ZeroDivisionError")
    except OverflowError:
        print(i, "OverflowError")
    except TypeError:
        print(i, "TypeError")
    except AttributeError:
        print(i, "AttributeError")
    except StopIteration:
        print(i, "StopIteration")
