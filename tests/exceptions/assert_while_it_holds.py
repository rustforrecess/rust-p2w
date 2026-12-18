# An `assert` that holds does nothing, and never works out its message.
calls = []

def words():
    calls.append("asked")
    return "never shown"

def average(marks):
    assert len(marks) > 0, words()
    return sum(marks) / len(marks)

turns = 0
while turns < 3:
    assert turns < 3
    turns += 1
print(average([4, 5]), turns, calls)

class Arm:
    def __init__(self, angle):
        assert 0 <= angle <= 180, "an arm bends from 0 to 180"
        self.angle = angle

print(Arm(90).angle)
for step in range(3):
    assert step >= 0, "steps count up"
print("done")
