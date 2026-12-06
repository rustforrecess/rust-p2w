# Game loop, variant A: Python sharing (what p2w and CPython do today).
# The same Entity objects sit in two collections: the list of all
# entities, and per-lane lists. Moving an entity is seen through both.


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
        entities.append(e)
        lanes[i % 3].append(e)  # the same object, in a second collection
    return entities, lanes


def step(entities, dt):
    for e in entities:
        e.x = e.x + e.vx * dt
        e.y = e.y + e.vy * dt
        if e.x < 0.0 or e.x > 100.0:
            e.vx = -e.vx
        if e.y < 0.0 or e.y > 100.0:
            e.vy = -e.vy


def lane_score(lane):
    total = 0.0
    for e in lane:
        total = total + e.x
    return total


entities, lanes = make_world(60)
check = 0.0
for frame in range(3000):
    step(entities, 0.1)
    check = check + lane_score(lanes[frame % 3])
print(round(check, 4))
