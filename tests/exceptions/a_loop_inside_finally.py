# Rule 14 refuses jumps out of `finally`; a loop inside it is fine.
def park():
    try:
        raise ValueError("no space")
    finally:
        for step in range(5):
            if step == 1:
                continue
            if step == 3:
                break
            print("backing up", step)

try:
    park()
except ValueError as e:
    print(e)
