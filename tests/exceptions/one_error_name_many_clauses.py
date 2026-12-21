# Rule 7: clauses may share an error name; each has its own error.
def convert(text, scale):
    try:
        return int(text) // scale
    except ValueError as e:
        print("text:", e)
    except ZeroDivisionError as e:
        print("scale:", str(e) != "")
    return 0

print(convert("12", 4))
print(convert("x", 4))
print(convert("12", 0))
