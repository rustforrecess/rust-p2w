# Each argument of a built-in method is evaluated exactly once.

def made(label, value):
    print("made", label)
    return value


xs = [1]
xs.insert(0, made("insert", 5))
xs.extend(made("extend", [7]))
xs.append(made("append", 8))
print(xs.count(made("count", 7)), xs.index(made("index", 7)))
s = {1}
s.add(made("add", 2))
s.discard(made("discard", 9))
print(len(s.union(made("union", [3]))))
d = {"a": 1}
d.update(made("update", {"b": 2}))
print(d.get(made("get", "a")), d.setdefault(made("setdefault", "c"), 3))
t = "a-b"
print(t.replace(made("replace", "-"), "+"), t.split(made("split", "-")), t.startswith(made("startswith", "a")))
print(",".join(made("join", ["x", "y"])), t.find(made("find", "b")), "7".zfill(made("zfill", 3)))
print(t.strip(made("strip", "a")), t.ljust(made("ljust", 5)) + "|")
stack = [3, 2, 1]
seen = set()
seen.add(stack.pop())
seen.add(stack.pop())
print(sorted(seen), stack)
print(d.pop(made("dict pop", "a")), stack.pop(made("list pop", 0)))
