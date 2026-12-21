# Rule 11: exactly once, whichever way the body ends.
def trip(how):
    for lap in range(3):
        try:
            print(how, lap)
            if how == "return":
                return "returned"
            if how == "break":
                break
            if how == "continue":
                continue
            if how == "handled":
                raise ValueError("bump")
            if how == "escapes":
                raise KeyError("map")
        except ValueError:
            print("handled")
        finally:
            print("finally", lap)
        print("after the statement", lap)
    return "finished"

for how in ["end", "return", "break", "continue", "handled"]:
    print(trip(how))
try:
    trip("escapes")
except KeyError as e:
    print("escaped", e)
