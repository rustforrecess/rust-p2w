# Rules 5 and 6: `e` is its text. A KeyError's text is the key's repr().
def show(which):
    try:
        if which == 0:
            raise ValueError("too fast")
        if which == 1:
            raise ValueError
        if which == 2:
            raise ValueError(42)
        if which == 3:
            raise KeyError("lunch")
        menu = {"lunch": "soup"}
        return menu["dinner"]
    except ValueError as e:
        print("[" + str(e) + "]", len(str(e)))
    except KeyError as e:
        print(e)
        print(f"missing: {e}")
    return "none"

for i in range(5):
    show(i)
