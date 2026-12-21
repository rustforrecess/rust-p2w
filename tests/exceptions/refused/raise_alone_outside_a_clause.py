# refuses: repeats the error being handled
def again():
    raise

try:
    print(int("x"))
except ValueError:
    again()
