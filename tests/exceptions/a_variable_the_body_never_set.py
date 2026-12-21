# A variable assigned only after the failing line has no value afterwards.
def read(text):
    try:
        speed = int(text)
    except ValueError:
        print("bad text")
    try:
        return speed
    except NameError:
        return -1

print(read("5"))
print(read("five"))
