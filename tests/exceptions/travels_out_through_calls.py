# Rule 4: an unmatched error goes outward through calls to the next `try`.
def read_sensor(n):
    ports = [4, 7]
    return ports[n]

def average(n):
    try:
        return read_sensor(n) + read_sensor(n + 1)
    except KeyError:
        print("wrong kind")
        return 0

def report(n):
    total = average(n)
    print("total", total)
    return total

try:
    report(0)
    report(1)
    print("not reached")
except IndexError as e:
    print("caught", e)
print("carried on")
