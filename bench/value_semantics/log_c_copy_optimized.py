# Sensor logger, variant C: copy-on-assignment with borrowing. summary()
# only reads its argument, so the compiler borrows the log instead of
# copying it: the code is variant A's.


def summary(log):
    lo = log[0]
    hi = log[0]
    total = 0.0
    for v in log:
        if v < lo:
            lo = v
        if v > hi:
            hi = v
        total = total + v
    return lo, hi, total / len(log)


def run():
    log = []
    seed = 3
    report = 0.0
    for i in range(200):
        seed = (seed * 75 + 74) % 65537
        log.append(20.0 + (seed % 1000) / 100.0)
        if i % 50 == 49:
            lo, hi, mean = summary(log)  # borrowed: read only
            report = report + hi - lo + mean
    return report


total = 0.0
for rep in range(40):
    total = total + run()
print(round(total, 4))
