# Ask again until it works, with no input at all. Without EOFError this
# would never end.
while True:
    try:
        speed = int(input())
        break
    except ValueError:
        print("Please type a whole number.")
    except EOFError:
        print("no more input")
        speed = 0
        break
print(speed)
