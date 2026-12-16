# Rule 2: `else` runs only if the body reached its end.
def check(text, leave_early):
    try:
        speed = int(text)
        if leave_early:
            return "left early"
    except ValueError:
        return "not a number"
    else:
        print("else", speed)
    return "reached the end"

print(check("40", False))
print(check("40", True))
print(check("fast", False))
for text in ["1", "2", "3"]:
    try:
        if text == "1":
            continue
        if text == "3":
            break
    except ValueError:
        print("no error here")
    else:
        print("else after", text)
