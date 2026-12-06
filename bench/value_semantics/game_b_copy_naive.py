# Game loop, variant B: copy-on-assignment, naive. Every assignment or
# argument of a mutable value copies it, written out here as explicit
# copies. A second collection can no longer hold the entities themselves
# (it would hold stale copies), so lanes hold indices, as a programmer in a
# value-semantics language would write it.


class Entity:
    def __init__(self, x, y, vx, vy):
        self.x = x
        self.y = y
        self.vx = vx
        self.vy = vy

    def copy(self):
        return Entity(self.x, self.y, self.vx, self.vy)


def copy_entities(es):
    out = []
    for e in es:
        out.append(e.copy())
    return out


def copy_ints(xs):
    out = []
    for v in xs:
        out.append(v)
    return out


def make_world(n):
    entities = []
    lanes = [[], [], []]
    seed = 7
    for i in range(n):
        seed = (seed * 75 + 74) % 65537
        e = Entity(float(seed % 100), float((seed // 100) % 100), (seed % 7 - 3) * 0.5, (seed % 5 - 2) * 0.5)
        entities.append(e.copy())  # appending copies
        lanes[i % 3].append(i)  # an index, not the entity
    return entities, lanes


def step(entities, dt):
    # entities is the callee's own copy; it is returned to the caller
    for i in range(len(entities)):
        e = entities[i].copy()  # reading an element copies it
        e.x = e.x + e.vx * dt
        e.y = e.y + e.vy * dt
        if e.x < 0.0 or e.x > 100.0:
            e.vx = -e.vx
        if e.y < 0.0 or e.y > 100.0:
            e.vy = -e.vy
        entities[i] = e.copy()  # writing it back copies again
    return entities


def lane_score(entities, lane):
    total = 0.0
    for i in lane:
        total = total + entities[i].copy().x
    return total


entities, lanes = make_world(60)
check = 0.0
for frame in range(3000):
    entities = step(copy_entities(entities), 0.1)  # the argument is a copy
    check = check + lane_score(copy_entities(entities), copy_ints(lanes[frame % 3]))
print(round(check, 4))
