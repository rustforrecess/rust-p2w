# The first program most students write with `try`: ask again until it works.
answers = ["fast", "", "4.5", "12", "99"]
asked = 0

def ask():
    global asked
    answer = answers[asked]
    asked = asked + 1
    return answer

while True:
    try:
        speed = int(ask())
        break
    except ValueError:
        print("Please type a whole number.")
print("speed", speed, "after", asked)
