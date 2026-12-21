# A function called while a global is in use gives it a new value. The old one
# must stay until that use is over, and CPython says which of the two is seen.
def fresh(n):
    return [n, n, n]
xs = fresh(1)
def k():
    global xs
    xs = fresh(7)
    pad = fresh(99)
    return 1
print(xs[k()])
xs = fresh(2)
print(xs + [k()])
xs = fresh(3)
xs[k()] = 4
print(xs)
xs = fresh(4)
print(xs.index(7) if k() else 0, xs)
xs = fresh(5)
xs.append(k())
print(xs)
def both(a, b):
    return len(a) + b
xs = fresh(6)
print(both(xs, k()))
xs = fresh(8)
print(xs == [k()], xs)
xs = fresh(9)
for x in xs:
    k()
    print(x)
xs = fresh(10)
print(xs[k():])
xs = fresh(11)
print([k(), 11] in [xs], 7 in xs)
s = "a" + str(len(xs))
def t():
    global s
    s = "b" + str(k())
    return "c"
print(s + t())
print(s.replace("b", t()))
print(f"{s}{t()}{s}")
class P:
    def __init__(self, v):
        self.v = v
    def plus(self, n):
        return self.v[0] + n
p = P(fresh(1))
def swap():
    global p
    p = P(fresh(5))
    return 1
print(p.plus(swap()))
p.v[swap()] = 3
print(p.v)
p.v = fresh(swap())
print(p.v)
xs = fresh(1)
xs[0] = k()
print(xs)
for i in range(2):
    s += t()
print(s)
