# Objects that say how to hash work as dict keys and set items.


class Tag:
    def __init__(self, number):
        self.number = number

    def __eq__(self, other):
        return self.number == other.number

    def __hash__(self):
        return self.number

    def __repr__(self):
        return "Tag(" + str(self.number) + ")"


class Shelf:
    def __init__(self):
        self.where = {Tag(1): "left"}
        self.seen = set()

    def note(self, tag):
        self.seen.add(tag)
        return self.where.get(tag, "nowhere")


where = {Tag(1): "dock", Tag(2): "ramp", Tag(1): "goal"}
print(where)
print(where.get(Tag(2)), where.get(Tag(5), "none"), where.pop(Tag(1)), len(where))
print(where.setdefault(Tag(2), "x"), where.setdefault(Tag(3), "new"), where)
pairs = {(Tag(2), 1): "pair"}
print((Tag(2), 1) in pairs, pairs[(Tag(2), 1)], (Tag(2), 2) in pairs)
tags = {Tag(n % 3) for n in range(7)}
print(len(tags), tags)
names = {Tag(n % 2): n for n in range(5)}
print(names)
found = set([Tag(4), Tag(4), Tag(5)])
found.add(Tag(5))
found.discard(Tag(4))
print(found)
found.remove(Tag(5))
print(found, len(set(iter([Tag(1), Tag(1)]))))
shelf = Shelf()
print(shelf.note(Tag(1)), shelf.note(Tag(1)), shelf.note(Tag(9)), len(shelf.seen))
try:
    print(where[Tag(77)])
except KeyError:
    print("no tag 77")
plain = {1: "a", "b": 2}
print(1 in plain, plain["b"], {3, 4} == {4, 3})
