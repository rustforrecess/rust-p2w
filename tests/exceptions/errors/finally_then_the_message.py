# Rule 15: every `finally` runs, then the message prints once.
def drive():
    try:
        raise ValueError("wheel slipped")
    finally:
        print("drive: motors off")

try:
    drive()
except KeyError:
    print("wrong kind")
finally:
    print("program: lights off")
