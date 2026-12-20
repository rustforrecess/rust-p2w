# Two sets or two dicts, combined or compared, match the objects in them
# by __eq__, as a single key lookup does.


class Tag:
    def __init__(self, colour):
        self.colour = colour

    def __eq__(self, other):
        return self.colour == other.colour

    def __hash__(self):
        return len(self.colour)


red = Tag("red")
blue = Tag("blue")
red_again = Tag("red")
blue_again = Tag("blue")
green = Tag("green")

seen = {red, blue}
wanted = {red_again, green}
print(len(seen | wanted))
print(len(seen & wanted))
print(len(seen - wanted))
print(len(seen ^ wanted))
print(seen == {blue_again, red_again})
print(seen != {blue_again, red_again})
print(seen == wanted)
print(seen.union(wanted) == {red, blue, green})
print(len(seen.intersection(wanted)), len(seen.difference(wanted)))
print(len(seen.symmetric_difference(wanted)))
print(seen.issubset({red_again, blue_again, green}), seen.issuperset({red_again}))
print(len(seen.union([red_again, green, green])))

print({red: 1, blue: 2} == {blue_again: 2, red_again: 1})
print({red: 1} == {red_again: 2})
print({red: 1} != {red_again: 1})
print({1: [red]} == {1: [red_again]})

counts = {red: 1}
counts.update({red_again: 5, green: 7})
print(len(counts), counts[red], counts[green])
merged = {red: 1} | {red_again: 3, blue: 4}
print(len(merged), merged[red])
counts |= {blue_again: 9}
print(len(counts), counts[blue])

group = set([red, red_again, blue])
print(len(group))
group |= {blue_again, green}
print(len(group))
group &= {red_again}
print(len(group))
