# Retry, then give up with the last error: the hub's normal day.
attempts = 0

def fetch(works_on):
    global attempts
    attempts = attempts + 1
    if attempts < works_on:
        raise OSError("no reply")
    return "soup"

def lunch(works_on):
    global attempts
    attempts = 0
    for n in range(3):
        try:
            return fetch(works_on)
        except OSError as e:
            print("try", n + 1, "failed:", e)
            if n == 2:
                raise
    return "never"

print(lunch(1))
print(lunch(3))
try:
    print(lunch(9))
except OSError as e:
    print("offline:", e)
