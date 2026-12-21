# Rule 10.
def load(text):
    try:
        return int(text)
    except ValueError:
        raise RuntimeError("the settings are damaged")

try:
    print(load("7"))
    print(load("seven"))
except ValueError:
    print("wrong: that one was replaced")
except RuntimeError as e:
    print("caught", e)
