# FileNotFoundError is an OSError.
try:
    f = open("no_such_file.txt")
    print(f.read())
except OSError:
    print("no settings, using the usual ones")
try:
    f = open("no_such_file.txt")
    print(f.read())
except FileNotFoundError:
    print("still missing")
