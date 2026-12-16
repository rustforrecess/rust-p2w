# The `robot` module — design

Status (2026-11-08): steps 1–3 of the order of work are built: the API
below on every backend, the browser simulator, `every` and the `on_`
subscriptions on the board scheduler. No motors or sensors yet: on the board
they are stand-ins. Originally written 2026-11-07; supersedes the June draft in
`acornstem/stdlib/robot/`, which was written for a compiler layout that was
never built (`__hal_call__`, an embassy HAL). Its function names are kept
where they still fit.

## What it is for

One 150 g robot design for a whole class, under $90, programmed in p2w. The
first games are sumo with judo-style scoring, tag, and human/code handover.
Every program runs in the browser simulator and on a Raspberry Pi Pico 2 W
unchanged: **both targets or neither**, as for the rest of the language.

## Programs are callbacks, not loops

A robot program registers callbacks and returns. The host — the browser
simulator or the board firmware — then calls them. There is no `while True`
loop and no blocking delay.

```python
import robot
from units import mm, ms

def drive():                      # a timer callback
    if robot.read_line(0):        # ring edge: most important rule first
        robot.set_motor(-60, -60)
    elif robot.distance(0) < mm(300):
        robot.set_motor(100, 100)
    else:
        robot.set_motor(40, -40)

def tilt_changed():               # an event callback
    if robot.tilt_state() == robot.Tilt.FLIPPED:
        print("help!")

every(ms(50), drive)
robot.on_tilt(tilt_changed)
```

Why:

- **The browser cannot block.** Run calls the program's start function
  directly; a `while True` loop would hold the tab. Callbacks need no worker,
  no special headers and no interpreter.
- **It is how industry robots work.** A ROS 2 node registers timer and
  subscription callbacks and an executor calls them. `every` is what ROS calls
  a timer; `robot.on_tilt` is a subscription. Lessons name ROS's names when
  the concept is taught (see `ROS.md`); nothing here depends on ROS.
- **It already half exists.** `every(ms, handler)` and the `on_` handlers are
  existing builtins in the browser. `every` is reused as-is rather than adding
  a second `robot.every`.

## Design patterns, named for lessons and lints

| Pattern | Where | Kid version |
|---|---|---|
| Observer (publish/subscribe) | `robot.on_tilt`, `robot.on_tag` | "Tell me when this changes" |
| Reactor / event loop | the host calling callbacks | "Don't call us, we'll call you" |
| Timer | `every(50, drive)` | "Do this every 50 ms" |
| State machine | `tilt_state()`, `tag_state()` (enum members); a game's hunting, fleeing, frozen, immune | "What mode am I in?" |
| Strategy | human/code handover | "Who is driving right now?" |
| Subsumption (layered behaviours) | edge check before attack before search | "Most important rule wins" |
| Arbiter / guard | firmware rules over student commands | "Rules your code can't break" |

Subsumption order is checkable. A lint can notice that an edge check comes
after an attack rule, so the attack always wins and the robot drives off the
ring, and say so about the student's own code.

## API

Measurements carry their units (`docs/UNITS.md`, built 2026-12-10): a
distance or an angle, which the student compares with a distance or an angle
in a unit they name. Speed is a percentage, −100..100, not a unit.

| Call | Returns | Notes |
|---|---|---|
| `robot.set_motor(left, right)` | — | −100..100 each; the arbiter may limit or zero it |
| `robot.stop()` | — | both motors to 0 |
| `robot.distance(n)` | a distance | distance sensor `n` (time-of-flight): `robot.distance(0) < mm(300)` |
| `robot.read_line(n)` | `bool` | line sensor `n` sees the ring edge |
| `robot.tilt()` | an angle | between the robot's up and real up: 0 level, 180 upside down |
| `robot.tilt_state()` | a `robot.Tilt` | `Tilt.LEVEL`, `Tilt.TILTED` or `Tilt.FLIPPED`, each the angle where it begins |
| `robot.tag_state()` | a `robot.Tag` | `Tag.FREE`, `Tag.TAGGED` (pinned by an IR beam) or `Tag.IMMUNE` |
| `robot.on_tilt(fn)` | — | `fn` runs whenever `tilt_state()` changes |
| `robot.on_tag(fn)` | — | `fn` runs whenever `tag_state()` changes |
| `every(duration, fn)` | — | e.g. `every(ms(50), drive)`; a bare number is a compile error asking for the unit; minimum interval 10 ms |

`read_ir` from the June draft is renamed `read_line`: "IR" now also means IR
tag.

**How it is built.** `stdlib/robot.py` is one file for two worlds, like
`units.py`. The host crosses only scalars: `robot._distance_mm(n)`,
`_tilt_deg()`, and the state codes `_tilt_code()` and `_tag_code()` (0, 1,
2). The file wraps them in `distance()`, `tilt()`, `tilt_state()` and
`tag_state()`, and defines `Tilt` (an `AngleEnum`, `units.py`) and `Tag` (an
`Enum`). Under CPython the `_` functions are stand-ins for a robot alone on a
flat floor; under p2w they are the host table's (`src/hostmod.rs`), and a
program can't call them itself (`robot._tilt_deg` is refused, naming what it
can use). Only what a program reaches is spliced in, so `capabilities()`
still lists exactly the sensors it reads. Replaced on 2026-12-10:
`read_distance` (an int of mm), the float `tilt()`, the int states
`robot.LEVEL`, `robot.FLIPPED`, `robot.TAGGED` and their kin, and the
thresholds `TILTED_DEG` and `FLIPPED_DEG`.

### Measurements and states

A sensor a game cares about has two faces. `tilt()` is the **measurement**,
an angle; `tilt_state()` is the **state** the host classified it as, a
`Tilt`. A `Tilt` is itself an angle, the one where that state begins, so the
two read alike:

```python
if robot.tilt_state() == robot.Tilt.FLIPPED:
    print("help!")
elif robot.tilt_state() == robot.Tilt.TILTED:
    robot.set_motor(100, 100)        # push back while lifted

if robot.tilt() >= robot.Tilt.FLIPPED:   # the same question, asked of the angle
    print("help!")
```

The thresholds are ranges, not exact angles: a flipped robot reads 179.4 or
176.8, almost never 180.0. The firmware's scoring uses the same states, so a
student's code and the referee agree on what "flipped" means.

A state is entered at its threshold and left only 10 degrees below it
(hysteresis), so a reading wobbling around 150 is one flip, not a state
change every 10 ms. Between 140 and 150 on the way down,
`robot.tilt() >= robot.Tilt.FLIPPED` is already `False` while
`robot.tilt_state() == robot.Tilt.FLIPPED` is still `True`: one asks about
the angle now, the other about the state. States are what the host last
classified, not a fresh reading: inside a handler, `tilt_state()` is the
state the handler was called for.

**The floating-point lint.** `robot.tilt() == degrees(180)` is almost never
true, the same trap as comparing any float with `== 0.0`. A lint flags `==`
and `!=` on a measurement and says so about the student's own line: a
robot's angle is almost never exactly 180; `>=` means "at least this far
over", and `tilt_state() == robot.Tilt.FLIPPED` is the exact question. The
same lint covers floats generally, so the lesson is "measurements are never
exact, states are", not a robot special case.

`Tag` is a plain `Enum`, not an angle, so `robot.Tag.IMMUNE ==
robot.Tilt.FLIPPED` is `False`; before 2026-12-10 both were the int 2 and
compared equal.

Later slices (designed in `docs/LOCALIZATION.md`): `robot.position(id)` and `robot.heading()` from the overhead
camera, `robot.mode()` for handover, a servo for flippers.

### Subscriptions: when an `on_` handler runs

One rule for every `on_` handler: it runs **whenever its state changes**,
and reads the new state itself. `on_tilt` runs on LEVEL to TILTED, TILTED to
FLIPPED, FLIPPED back to LEVEL and every other change; `on_tag` runs on each
change of `tag_state()`. A state that lasts runs nothing more: a robot lying
upside down for three seconds is one call. Several handlers on one state all
run, in the order they were registered.

```python
def tag_changed():
    if robot.tag_state() == robot.Tag.TAGGED:
        print("frozen")
    elif robot.tag_state() == robot.Tag.IMMUNE:
        print("safe for 3 s")

robot.on_tag(tag_changed)
```

A new sensor adds a measurement, a state, and an `on_` subscription of the
same shape, rather than one subscription per interesting event.

Hosts classify every 10 ms, after the `every` timers due at that moment. The
rule lives once per host kind: `rust_p2w::sim::Subscriptions` in the
simulator and `poll_subscriptions` in `device/boot.c` on the board. A test
keeps the board's thresholds, hysteresis and state numbers equal to
`src/hostmod.rs`.

The handler must be the name of a function with no arguments, as for
`every`; it crosses the host boundary as the same dispatch id. Hosts
without hardware (the debugger, test runners) accept the subscription and
never fire it, since their stand-ins never tip or tag. The flat simulator
does not tip a robot and has no IR tag yet, and the board's tilt is a
stand-in until the IMU is wired, so for now no host changes a state.
`TAGGED` and `IMMUNE` arrive with the IR tag, when the arbiter's tag rules
(below) produce them.

## The arbiter: rules the student's code cannot break

The arbiter sits between `set_motor` and the motors, in the browser simulator
and in the board firmware. Student code keeps running; only motion is
overridden. Every number is a setting, tuned in play.

| Rule | Starting value |
|---|---|
| Motor power cap (a full 2S battery on 6 V motors) | 70% |
| IR tag freezes motion while the beam is received | up to 10 s |
| Gap in the beam still counted as tagged | none: one missed frame releases (a setting; see "IR") |
| Immunity after a tag releases | 3 s |
| Signal or power loss | stop |
| The program stops on an error | motors off before the message is sent; stays off until reset |
| The program is silent too long | motors off, then as above; starting value 250 ms |

The last two must work before a real motor is connected (step 4):

- **On an error** the runtime calls `p2w_host_make_safe` (device/boot.c,
  device/esp32s3). It is built, and calls `robot_stop`, which does nothing
  until there is a motor driver. The driver turns the motors off there.
- **A limit on silence** covers what raises no error: `while True: pass`. The
  real-time layer (docs/TIMING.md, part 2) sees that the program has stopped
  answering, turns the motors off and says so. Behind it, a hardware
  watchdog resets the board if that layer itself stops. Neither is built. After a
  watchdog reset the board must not run the program again by itself: it reports, and waits for
  a person, as after an error.
- **Motors are off at power-up**, from the first instruction and in
  hardware (a resistor holding the driver's enable pin off), so no reset
  can start them.

Tilt is measured by the firmware, not reported by student code, so a
program cannot claim to be upright. Scoring for lifts and flips is the game
layer's job and reads these states.

## IR: a Shuttle transport, and the tag above it

Infrared is a transport, not a tag sensor: a robot's emitter sends short
frames, and whatever its beam reaches receives them, the way the relay
carries bytes to a key in Shuttle (its design notes list IR among the
transports, for boards). The tag is a game rule on top of that stream, and
`tag_state()` is that rule's answer:

| Layer | What it knows | Where |
|---|---|---|
| IR link | frames, and who could receive them: a cone from the emitter, within range, in line of sight | `sim::IrLink` / board firmware |
| Tag rules | frames from another robot keep arriving: TAGGED; an expected one missing, or the cap reached: released into IMMUNE | `sim::TagRules` / board firmware |
| Arbiter | TAGGED: the motors stay at zero; the program keeps running | as above |

The same link can carry other things later (a beacon, a referee's command,
robot-to-robot messages) without being about tagging.

**Frames are short because IR is slow** (about 1 to 4 kbps). A Shuttle
signed message is over 100 bytes, near half a second per frame: far too slow
to notice a beam slipping off a moving robot. The plan is about six bytes: a
sender id, a counter for the replay window, and a 4-byte MAC under a key the
robots get over the network, sent every few tens of milliseconds. The
simulator models delivery only: "a frame from robot N arrived".

**A pin lasts while the beam stays on.** Holding a beam on one robot among
several moving ones is hard, and catching it right is the skill (2026-12-10).
With no gap tolerance, one missed frame releases; the frame interval is the
only grace, and it is how a receiver tells "still on target" from "between
frames".

| Setting | Starting value |
|---|---|
| Frame interval | 30 ms |
| Beam half-angle | 10 degrees |
| Beam range | 1000 mm |
| Gap tolerance beyond one frame | 0 (a setting) |
| Longest pin | 10 s |
| Immunity after release | 3 s |

A tagged robot's own emitter keeps sending: whether a pinned robot may pin
back is a game choice, made above this layer. Every `Tagged` and `Released`
event names who pinned whom and for how long, so a game can score a pin by
its hold time.

### What a program sees: one shape for every link (design, 2026-12-10)

Not built. A program reaches a transport as a **link**: an object with the
same three members whatever carries it, so a class written for one link
works with any (`Team(robot.ir)`, later `Team(robot.ble)`):

```python
link.send(data)            # put a message on this link
link.on_message(handler)   # handler runs when a message arrives
link.message()             # the latest message, read inside the handler
```

- **`robot.ir`** is the first link: the beam, to whoever is in front. IR
  gets its own link because its physics is the point: a beam is directional
  and line-of-sight, so "who is in front of me" is why a game uses it.
- **Later links** keep the shape: `robot.ble`, and named channels such as
  `robot.link("team")`, where the system picks how a message travels
  (Shuttle's "one session, many transports"). A named channel is ROS's
  topic; it is another link, not a second API.
- **The handler takes no arguments** and reads the new value itself, the
  rule every `on_` handler follows (`on_tilt` and `tilt_state()`).
- **The tag stays the referee's.** `tag_state()` is computed by the tag
  rules in the firmware and the simulator, on top of the same IR link. A
  program can read the link but not run the rule, or it could decide it
  was never tagged.

**Why these names.** Across industries the noun is *message* (ROS, MQTT, the
web's `message` event, CAN, Kafka, Erlang) and the verb where you hold a
link is *send* (sockets, CAN, WebSocket, WebRTC data channels, ZeroMQ).
Topic systems say *publish/subscribe* (ROS, MQTT, NATS) for the same act
addressed to a topic. A program can't block (the browser can't), so
receiving is a callback, and the common callback name is `on_message`
(MQTT's paho client, the web's `onmessage`). One shape, not one per domain.

**Overlays, not a second API.** A domain's own words are shown over the one
shape: a ROS lesson says publishing is `send` on a topic link, an MQTT or
web lesson maps `on_message` straight across. That can be lesson text or an
IDE projection, the way `∩∪` set notation is shown over plain ASCII; the
code underneath stays `send` / `on_message`.

**Open, for the group discussion:** whether student code controls its own
emitter (`robot.ir.send` waits on it; a receive-only `robot.ir` with
`on_message` and `message()` can come first), and the frame length (short
MAC frames or longer signed ones), which decides what `send()` accepts.

## Two hosts

**Browser simulator.** A 2D arena with robots, the same arbiter, and its own
clock. The simulator advances time in fixed steps and calls due callbacks,
rather than using `setInterval`, so a run replays exactly and a test can step
time without waiting. Sensors read the simulated world.

**Board firmware.** `boot.c` is the executor: after `main` registers
callbacks it runs a scheduler forever, calling due timers and the `on_`
handlers whose state changed (built 2026-11-08; `every` measured on the
board at 99.1 ms for a 100 ms timer). The arbiter, the IR link and the tag
rules are still to come there: today `set_motor` does nothing and
`tag_state()` stays `Tag.FREE`.

Pin plan (provisional, checked against the RP2350 datasheet before any
wiring):

| Use | Pins |
|---|---|
| UART debug (keep free) | GP0, GP1 |
| Motor driver (DRV8833, PWM) | GP6–GP9 |
| I2C: IMU and distance sensor | GP4 (SDA), GP5 (SCL) |
| Line sensors | GP26, GP27 |
| IR tag receiver | GP10 |

## Safety

From `robot-magnet-safety` in the design notes: plain enclosed N20 motors, no
magnetic encoders, no exposed or loose magnets, no magnets as a build part.
Motor and battery voltage stay off any breadboard. Robots stay out of pockets
and away from chests and heads, taught to everyone so nobody is singled out.

## Order of work

1. The language surface: `import robot` accepted, types known to the checker,
   the names known to lints and the blocks toolbox, stubs on every backend.
2. The browser simulator with the arbiter, deterministic clock and one arena.
3. Native callbacks and the firmware scheduler; `every` on the board, checked
   over UART timestamps on the existing Pico.
4. Real motors, sensors and the IMU once parts arrive.
5. IR tag, the overhead camera and radio.

## Open questions

- How a program running on a board without a given sensor reports it (an
  error at startup is the current lean).
- Tag rules, scoring thresholds and the spinner rule: decided in play.
- `import robot` under CPython: the stub in `acornstem/stdlib/robot` must
  match this API so programs stay valid Python.
