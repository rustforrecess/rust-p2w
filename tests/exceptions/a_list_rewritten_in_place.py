# Native may reuse the old list's memory when a list is rebuilt. A caught
# error must never show a half-rebuilt list.
def halves(xs):
    ys = xs
    try:
        ys = [100 // y for y in ys]
        ys = [100 // y for y in ys]
    except ZeroDivisionError:
        print("stopped with", ys)
    return ys

print(halves([1, 2, 4]))
print(halves([1, 200, 4]))

def swap(pair):
    try:
        pair = [pair[1], pair[0] // pair[1]]
    except ZeroDivisionError:
        print("kept", pair)
    return pair

print(swap([6, 3]))
print(swap([6, 0]))
