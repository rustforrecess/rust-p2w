# refuses: Which error do you expect here?
try:
    print(int("x"))
except (ValueError, Exception):
    print("something went wrong")
