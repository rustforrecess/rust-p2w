# Rule 8: `raise` repeats its own clause's error, even after another was
# raised and handled inside the clause.
def stop_motors(ok):
    if not ok:
        raise OSError("motor board is off")

def drive():
    try:
        raise ValueError("wheel slipped")
    except ValueError as e:
        print("drive saw", e)
        try:
            stop_motors(False)
        except OSError as problem:
            print("while stopping:", problem)
        raise

try:
    drive()
except OSError:
    print("wrong error")
except ValueError as e:
    print("caught", e)
