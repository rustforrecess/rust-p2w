# A list, tuple, dict or set that meets the very same object again takes it
# as equal without calling its __eq__. `==` between two objects always asks.


class Stop:
    def __init__(self, name):
        self.name = name

    def __eq__(self, other):
        print("eq", self.name, other.name)
        return self.name == other.name

    def __hash__(self):
        return len(self.name)


dock = Stop("dock")
ramp = Stop("ramp")
other_ramp = Stop("ramp")
route = [dock, ramp]

print(dock in route)
print(ramp in route)
print(other_ramp in route)
print(ramp not in route)
print(route.index(ramp))
print(route.count(ramp))
print(route == [dock, ramp])
print((dock, ramp) == (dock, ramp))
print(route != [dock, other_ramp])
print(dock in (dock, ramp))
print(dock == dock)
print(dock != dock)

route.remove(ramp)
print(len(route))

visits = {dock: 2}
print(visits[dock])
visits[dock] = 3
print(len(visits))
print(dock in visits)

seen = {dock}
seen.add(dock)
print(len(seen), dock in seen)
