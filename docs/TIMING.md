# Timing: `every()`, overruns, and guaranteed timers — proposal

**Status (2026-12-13): PROPOSAL, nothing built.** Facts about today's
behaviour are from the code (file and line given) or measured on a board
(said so); the plan's first step measures what is only read here.

## Today

`every(ms(200), tick)` registers a handler; after the program's main code
finishes, a scheduler calls each handler when it is due. It is
**cooperative**: one handler runs at a time, to completion, and nothing
interrupts student code.

Three schedulers implement it with one rule: the earliest due runs first,
ties in registration order, at least 10 ms apart, up to 16 timers (the
Pico; docs/ROBOT.md):

- the simulator and step debugger, `Timers::next_due` in `src/sim.rs`;
- the Pico 2 W and XIAO RP2350, `run_scheduler` in `device/boot.c`;
- the XIAO ESP32-S3, the scheduler loop in `device/esp32s3/src/main.rs`.

**Measured 2026-12-13 on the XIAO ESP32-S3** (`every(ms(200), tick)`,
console read with host timestamps): ticks 200 ms apart, within the few
milliseconds the host's reading adds. The first time `every()` ran on that
board.

**After a late handler**, all three move the next due time on by exactly
one period (`next += period`; `device/boot.c` `run_scheduler`, the same in
the ESP32-S3 loop and `next_due`). So a handler that overruns is followed
by the missed ticks back to back until the timer catches up: a burst.
Consistent across surfaces, but surprising ("why did my counter jump by
three?"), and invisible: nothing tells the student a tick was late.

## Proposal

Four parts, in the order they can be built.

### 1. One overrun rule, said out loud

A late tick runs once; the ticks it missed are **skipped**, and the next
is due at the first period boundary after now. No bursts. The same rule
in all three schedulers, with simulator tests that every board must match.

When ticks are skipped, the program says so in the student's terms:
"`tick` took 310 ms but runs every 200 ms, so 1 tick was skipped". A
budget is a real lesson, and this one costs nothing to teach.

### 2. Guaranteed work belongs in the board layer

Timing-critical work runs in hardware peripherals and interrupts, written
in Rust or C, and the student sets targets: motor speed as hardware PWM,
wheel encoders counted by hardware, the IR link's carrier and framing
(docs/ROBOT.md, `send` / `on_message`). Each is a capability
(HOST_INTERFACE.md), so `capabilities()` still says what a program can
reach. This is the split industry uses: the control loop in firmware, the
logic on top.

**The real-time layer (starting point, 2026-12-16; not final, nothing
built).** The board's software is in two parts, so that a student's program
never has to be real-time:

| | Real-time layer | The program |
|---|---|---|
| Runs | from a hardware timer, every few milliseconds | in between |
| Owns | motors, the arbiter's rules, sensor readings, wheel counts | decisions |
| If it is late | must not happen | reported to the student (part 1) |

They exchange only latest values. `robot.set_motor(60, 60)` records what the
program wants; the next tick reads it, applies the rules and drives the
motors. Sensor readings come back the same way. Neither side waits for the
other, so a slow or stuck program can't delay safety.

How heavy should it be? Three weights:

| | 1. Timer interrupt | 2. Interrupts with priorities | 3. Real-time operating system |
|---|---|---|---|
| What it is | one tick runs a fixed list of jobs | urgent jobs interrupt others; the chip schedules them | a kernel switches between tasks |
| Memory | almost none | almost none | a stack for every task |
| Good for | motors, safety, sensors | also wheel counts, IR framing | radio, many jobs that each wait |
| Main risk | one slow job delays the rest | shared data needs care | timing bugs that are hard to repeat |

The starting choice is 1, arranged so that 2 is only "give this job its own
interrupt". Flash is not the reason (a robot program is about 120 KB, and the
Pico 2 has 4 MB); complexity is.

| Budget | Limit, to be measured |
|---|---|
| Tick | every 5 ms |
| Time in a tick | under 100 µs: 2% of the processor, and 1,200 cycles at the Pico's present 12 MHz |
| Flash, memory | under 8 KB, under 1 KB fixed at build time |
| In a tick | no allocation, printing, waiting or student code |
| Program silent for | 250 ms, then motors off; a robot call or a finished handler is a sign of life |

What would change the choice:

- **Lighter:** PWM and encoder hardware may do enough by themselves that the
  tick is needed only for the silence limit and the arbiter.
- **Heavier, 2:** IR framing or wheel counts miss edges at a 5 ms tick.
- **Heavier, 3:** a radio whose software needs a task scheduler (check this
  for Wi-Fi on the ESP32). Then it goes on the second core, so that motor
  safety doesn't depend on it.
- **Different numbers:** 100 µs is tight at 12 MHz and easy at 150 MHz. 250 ms
  may stop a robot that is only working out something long.

The arbiter's rules should be written once, in a Rust library the simulator
and every board use. Today `src/sim.rs` has them in Rust and `device/boot.c`
repeats some of them in C. A page can be split the same way: the program in a
worker, the page in control, so a stuck program can be ended without
freezing the tab.

### 3. A checked timer for student control loops

A guarantee needs every handler to have a known worst case. Arbitrary
Python cannot give one, but p2w compiles it, so it can check a handler
and accept it only if it has one:

- no loop whose length depends on data (`for i in range(4)` is fine; a
  `while` waiting for a sensor is not);
- no allocation (so no building lists or strings, and no printing);
- calls only to other checked functions and to bounded hardware reads and
  writes.

A handler that passes runs from a hardware timer interrupt with a real
period, even while the main program is busy. One that fails is refused
with the line and the reason ("this `while` could run forever, so it
can't run on a guaranteed timer"). It is a second, explicit kind of timer:
`every()` stays the easy one, and is never upgraded silently when a
handler happens to qualify. Its name is open; it must be a plain function
call, valid Python (SUBSET_POLICY.md).

### 4. Bounds ahead of time (worst-case execution time)

For a checked handler, the compiler can say "this always finishes within
38 µs; your budget is 1000 µs" before the program runs: static WCET
analysis, as in aircraft and car controllers. Three ingredients:

1. **Cycles per instruction**, from the chip's reference manual.
2. **Every path**: the slowest branch of each `if`, and a bound on each
   loop. The bound comes from the source (`range(4)` runs 4 times), which
   is where a compiler that knows the program has the edge.
3. **The runtime's own work**: each runtime call a line becomes
   (overflow checks, reference counts) needs its own bound. Freeing a
   large list cascades, which is one reason part 3 excludes allocation.

What spoils exact timings, and the usual answers:

- **Caches.** Both boards run code from external flash through a cache.
  Place checked handlers in on-chip RAM (both chips allow it), or count
  every access as a miss (safe and pessimistic).
- **Interrupts and radio.** On the ESP32-S3, Wi-Fi and Bluetooth take
  cycles. The bound covers the handler, not other interrupts, unless it
  runs at a higher priority.
- **The optimizer.** The analysis reads the final machine code, not the
  Python, because LLVM reshapes it; p2w keeps the map back to the
  student's lines for messages.

**The oracle is the cycle counter.** Both chips count cycles (DWT CYCCNT
on the Cortex-M33, CCOUNT on Xtensa). A computed bound is run on the board
many times, and the largest measured time must never exceed it, as CPython
is the oracle for output and Lean for proofs (docs/VERIFY.md). A
measurement above the bound is a bug in the analysis.

**Loops without a fixed bound** can get one the way Lean proves a function
terminates: the student names a quantity that shrinks on every pass
(docs/VERIFY.md, "Totality"). One idea, a loop that must end, then carries
termination, a proof, and a time budget.

## Plan

Each step's gate is a run, not a review.

1. **Measure today's overrun behaviour** on the ESP32-S3 and a Pico: a
   handler that overruns once, and the times every tick arrives. Gate:
   the board output, written down here.
2. **The skip rule and its message** in all three schedulers. Gate:
   simulator tests, then the same program on both boards.
3. **A cycle-count harness on the RP2350** (Pico 2 W, XIAO RP2350): its
   Cortex-M33 is the most predictable core, and code can run from RAM.
   Gate: measured cycles for a set of straight-line handlers.
4. **Bounds for straight-line handlers**, checked against step 3. Gate:
   no measurement above its bound.
5. **Loops with fixed bounds**, then a student-named shrinking measure.
6. **The checked timer** in the RP2350 board layer, then the ESP32-S3
   (caches and radio make it the harder chip).

Part 2 (PWM, encoders, IR framing) runs alongside, as each robot
capability is built.

## Open questions

- The checked timer's name.
- Durations below a millisecond: `units` has `ms` as its smallest unit; a
  control loop wants microseconds.
- What the browser shows for a guaranteed timer: it can simulate the
  period exactly, but cannot provide the guarantee itself.
- Whether part 3 allows printing through a buffer drained later.

## Prior art

Ideas from published work, to be credited in NOTICE when built: static
worst-case execution time analysis (the WCET literature and tools such as
aiT and OTAWA, by their published descriptions only); static
priority-based scheduling of interrupt handlers, as in RTIC; the PLC scan
cycle; and the decreasing measure from termination proofs.
