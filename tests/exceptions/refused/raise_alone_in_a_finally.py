# refuses: repeats the error being handled
try:
    print(int("x"))
except ValueError:
    try:
        print("stopping")
    finally:
        raise
