key = [2]
ports = {}
try:
    ports[key] = 1
    print("accepted")
except TypeError:
    print("TypeError")
