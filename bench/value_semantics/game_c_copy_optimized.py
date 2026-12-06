# Game loop, variant C: copy-on-assignment with the standard compiler
# optimizations: a value is MOVED (not copied) at its last use, read-only
# arguments are BORROWED, and an element is updated in place. Here that
# removes every copy, so the code is variant A's, except that lanes hold
# indices: the one change copy-on-assignment forces on the programmer.


class Entity:
    def __init__(self, x, y, vx, vy):
        self.x = x
        self.y = y
        self.vx = vx
        self.vy = vy


def make_world(n):
    entities = []
    lanes = [[], [], []]
    seed = 7
    for i in range(n):
        seed = (seed * 75 + 74) % 65537
        e = Entity(float(seed % 100), float((seed // 100) % 100), (seed % 7 - 3) * 0.5, (seed % 5 - 2) * 0.5)
        entities.append(e)  # last use of e: moved
        lanes[i % 3].append(i)  # an index, not the entity
    return entities, lanes


def step(entities, dt):
    for e in entities:  # updated in place
        e.x = e.x + e.vx * dt
        e.y = e.y + e.vy * dt
        if e.x < 0.0 or e.x > 100.0:
            e.vx = -e.vx
        if e.y < 0.0 or e.y > 100.0:
            e.vy = -e.vy
    return entities


def lane_score(entities, lane):
    total = 0.0
    for i in lane:  # borrowed: read only
        total = total + entities[i].x
    return total


entities, lanes = make_world(60)
check = 0.0
for frame in range(3000):
    entities = step(entities, 0.1)  # moved in, moved back out
    check = check + lane_score(entities, lanes[frame % 3])
print(round(check, 4))
