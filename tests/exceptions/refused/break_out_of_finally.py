# refuses: would hide any error that is on its way out
for i in range(3):
    try:
        print(int("x"))
    finally:
        break
