# The 3D stage — design

**Status: PROPOSAL, not built (2026-11-20).** Nothing here is implemented.
§ What needs compiler work lists the codegen each part depends on. The
frame, the names and the scene model below are decided; the open questions
at the end are not.

## What it is for

One 3D stage that student Python drives through host commands, shared by
everything in the kit that has a position and a facing:

- **3D scenes:** a binary tree drawn as boxes and branches, a solar system,
  a data plot you can walk around.
- **Robots, simulated and real.** The simulator's robot and the real robot
  (its pose from `docs/LOCALIZATION.md`) are nodes on the same stage.
- **Blocks:** falling-block and voxel games on an exact grid.
- **Phone AR:** the same scene standing on an AprilTag on a desk, seen
  through a phone.

One frame, one set of names and one scene model means a lesson learned in
one of these carries to the others: "forward 200, left 90" means the same
thing to a turtle, a simulated robot, a voxel piece and a real robot. The
target is what school maths teaches and what industry uses, simple enough
for a beginner and never something to unlearn later.

Scope: "websites" here means anything with a canvas or a scene (games,
simulations, data drawings). Page content (text, buttons) stays with the
existing web commands (`set_text`, `on(...)`, `docs/INTERACTIVE_WEB.md`); a
paragraph is not a thing with a position and a facing.

## One frame for everything

| Choice | Value | Same as |
|---|---|---|
| Axes | x forward, y left, z up, right-handed | ROS REP 103; `ROBOT.md`, `LOCALIZATION.md` |
| Distances | millimetres, whole numbers | `LOCALIZATION.md` offsets |
| Angles | degrees; positive = anticlockwise looking down the axis from its positive end (right-hand rule) | `robot.heading()`, `sim.rs` `heading_deg` |
| Yaw 0 | facing +x | `robot.heading()` |

Why this frame and not a graphics one:

- **Robots and maps already use it.** ROS, the localization proposal and the
  simulator are z-up; a student moving from the stage to a robot keeps every
  number. Floors are the x–y plane, which is how people draw maps.
- **Whole millimetres** are readable (`z=1200`, not `1.2`), exact (no float
  drift when a piece moves 100 mm forty times), and fit an `i32`
  (±2,147 km). Sub-millimetre placement isn't needed by anything in the kit.
- **Y-up engines convert inside the host** (§ How each host converts). Three.js,
  Godot and glTF are y-up; that is a rendering detail, so it never reaches
  student code. One conversion in each host beats every student learning two
  frames.

### 2D is the floor seen from above

A 2D stage (a game, a turtle drawing, a robot's map, a canvas on a web
page) is the stage's x–y plane seen from above: **x right, y up, heading 0
facing right, anticlockwise positive**. That one choice is at once the
coordinate plane of school maths, Python's `turtle` in its standard mode,
and a robot's map in ROS, so a turtle lesson, a 2D game and a robot map
share every number, and a 2D program becomes a 3D one by adding `z`.

Screens count y downward from the top-left corner (CSS, canvas); the host
converts, as the y-up engines do. Students never meet screen coordinates.

The same unit holds in 2D: millimetres, with the host's zoom deciding how
big a millimetre looks (default on a 2D stage: one pixel). A game written
in millimetres moves onto a robot or into AR without changing a number.

### Two angle conventions: maths and compass

| Convention | 0° points | Positive turns | Used by |
|---|---|---|---|
| **Maths** (the stage's) | +x: right on a graph, east on a map | anticlockwise | Common Core (5.G.A.1, the coordinate plane; HSF-TF.A.2, angles counterclockwise around the unit circle), trigonometry, physics, ROS, every engine's maths |
| **Compass bearing** | north, up | clockwise | maps, ships, aviation, phone compasses, and Scratch's `direction` |

The stage uses the maths convention, because the goal is the maths
students are taught and the tools industry uses; every `sin`/`cos` a
student writes then works without adjustment. The compass convention is
real too, so it appears where it is genuinely used (GPS and maps,
`docs/LOCALIZATION.md`) as its own reading, `bearing()`, never as a second
meaning of `heading`:

```text
bearing = (90 − heading) mod 360
```

Students arriving from Scratch get that as a bridge, not a contradiction:
Scratch's direction is a compass bearing.

One word overlaps: on ships and aircraft "heading" means the compass
value. Here it means what ROS means, yaw in the maths convention, and the
compass value is always called `bearing`. A lesson that meets a pilot's
heading converts it with the formula above.

## Names for orientation

**roll, pitch, yaw**, about x, y and z. These are the names shared by ROS,
drone firmware, aircraft, iOS CoreMotion's attitude, and Android's
orientation API (which calls yaw "azimuth"). **heading** is an alias for yaw,
as in `robot.heading()`.

**`tilt` keeps its robot meaning:** the angle from upright, whichever way
(`robot.tilt()`, derived from roll and pitch). It is never a name for
pitch. If stage objects later get a `tilt()`, it means the same thing.

In the frame, signs follow the right-hand rule (thumb along the axis,
fingers curl the positive way), which gives two results worth teaching
rather than hiding:

| Turn | Positive means |
|---|---|
| yaw | turn left (anticlockwise seen from above) |
| pitch | **nose down** (rotating about +y, the left axis, takes +x toward −z) |
| roll | **right side down** (rotating about +x takes the left side up) |

**The minus sign is geometry, not a choice.** With z up, a right-handed
frame and heading anticlockwise (school maths), x forward forces y to point
left, and the right-hand rule about a left-pointing axis makes positive
pitch nose-down. No frame gets all of those and nose-up positive; someone
always carries a minus sign. Aircraft move it into the frame itself (z
down, so altitude is negative and heading turns clockwise); a left-handed
frame breaks every engine's maths. Here it goes in **one named, visible
reading** (§ Readings), with a formula and the reason, so the frame stays
the one robots, maths class and engines share.

Beginners therefore read the facing as `heading()`, `nose()` and `lean()`,
each positive the way its verbs say; ROS's `pitch()` and `roll()` are the
same two measures in the frame's convention, reached as a lesson.

## Verbs and readings

Two kinds of name, never mixed:

- **Action verbs change something _by_ an amount**, relative to where the
  object is now. They come in pairs of opposites, and the name says which
  way, so there is no sign to remember.
- **Accessors read a value, and some also set it _to_ a value**: one name,
  read with no argument, set with one, as Python's own `turtle` does
  (`pencolor()` reads, `pencolor("red")` sets). Both forms are about the same
  thing, which is what makes the overload honest. Turtle draws the same line
  between `left(30)` (turn by) and `setheading(30)` (turn to).

One verb per action: `rotate90(axis, n)` is not in the API, because a
quarter turn is `left(90)`, and a second verb doing nearly the same thing
(about a different axis) would be two names for one idea.

### Action verbs

The turtle/Logo vocabulary, extended to three dimensions. Every verb acts in
the object's **own** frame, as a turtle does: `forward` goes the way the
object faces, wherever that is.

| Verbs | Do |
|---|---|
| `forward(mm)` / `back(mm)` | move along its own x |
| `left(deg)` / `right(deg)` | yaw about its own z |
| `nose_up(deg)` / `nose_down(deg)` | pitch about its own y |
| `lean_left(deg)` / `lean_right(deg)` | roll about its own x |

**Verbs name the motion you see**: the front turns, the nose rises, the
body leans. They make no claim about which way a number goes; the readings
below do that, one per pair.
| `move_to(x, y, z)` | jump to a stage position, keeping its facing |
| `look_at(thing)` | turn to face another object, keeping its top as level as possible |

**Each kind of thing does the verbs it physically can.** The names are
universal; the abilities aren't. A ground robot can't `nose_up`, and a real
robot can't `move_to` (that would be teleporting). Calling one is a
compile-time error that names the reason ("a ground robot can't pitch its
nose: it has wheels, not wings"), never a silent no-op, in the same spirit
as a capability the host doesn't grant.

**Every object shows its front** by default, a small marker on its forward
face, as the turtle showed its arrowhead, so `forward` and `nose_up` mean
something on a cube. A student turns it off once they know (`b.front = False`).

`up` and `down` are deliberately not verbs: `up(100)` could mean "raise the
nose" or "rise 100 mm". They stay free for vertical movement if drones ever
need it. A negative argument (`nose_up(-10)`) works, and a lint can suggest
the opposite verb (`nose_down(10)`).

### Readings (accessors)

**Each pair of verbs has one reading, named for the same thing the verbs
move, and positive in the direction of the pair's first verb.** So
`nose_up(30)` makes `nose()` 30 more, and nothing contradicts.

| Verbs | Reading | Positive when | Sets? | In the frame (ROS) |
|---|---|---|---|---|
| `forward` / `back`, `move_to` | `x`, `y`, `z` (mm) | — | yes (`b.z = 300`), as `move_to` | the same |
| `left` / `right` | `heading()` / `heading(deg)` | turned left | yes: face that way, keeping nose and lean | yaw, the same |
| `nose_up` / `nose_down` | `nose()`: degrees the nose points above level | nose up | no | `pitch = −nose` |
| `lean_left` / `lean_right` | `lean()`: degrees leaning left | leaning left | no | `roll = −lean` |

**Six measures**, the six degrees of freedom: `x`, `y`, `z`, `heading`,
`nose`, `lean`. Everything else is one of them written another way, or
computed from them:

- `pitch()` and `roll()`: the nose and lean in the frame's (ROS) convention,
  available for robotics lessons, which meet them with the right-hand rule
  as the reason for the minus sign. That lesson pays twice: the same rule
  gives the direction of torque and angular velocity, the magnetic force on
  a current, and the vector cross product in physics and maths, so
  `pitch = −nose` is a student's first, hands-on meeting with an idea they
  keep using;
- `bearing()`: the heading as a compass bearing (§ Two angle conventions);
- `robot.tilt()`: how far from upright, from nose and lean;
- latitude, longitude, altitude: where on the globe, through the base point
  (`LOCALIZATION.md`).

This is the same structure as `heading` and `bearing`: one measure, two
conventions, one formula between them.

**i, j, k are display, not names.** In physics a vector is written
`3i + 4j + 5k`, and Hamilton's quaternion, the facing stored inside, is
`w + xi + yj + zk`. When vectors arrive, they print that way, and the glass
box shows a quaternion that way, so the letters match the physics book. They
are never names a student types: `i`, `j` and `k` are the loop variables of
beginner code, and Python already uses `j` for complex numbers (`3 + 4j`).
A typed direction is `vec(3, 4, 5)` or uses the axis constants `X`, `Y`, `Z`
(`b.move_by(3 * X + 4 * Y)`). Nor are they names for the three angles,
which would clash with both meanings. `heading()` and `robot.heading()`
are the same reading.

### Why beginners don't set three Euler angles

Setting roll, pitch and yaw as three numbers is held back for a later
level, for five reasons:

1. **Three numbers aren't an orientation until the order is stated**: twelve
   standard orders, each about the object's own axes or the stage's, all
   giving different results. Nothing in `set_angles(0, 90, 90)` shows which.
   Verbs one per line make the order visible.
2. **One orientation has many triples**: roll 180, pitch 180, yaw 180 (yaw,
   then pitch, then roll) is no turn at all, and a student who sets
   (30, 90, 0) can read back (0, 90, −30), the same pose with different
   numbers.
3. **Gimbal lock**: at pitch ±90° yaw and roll become the same motion and one
   direction of turning is lost. That's why the readback above changes.
4. **Animating three angles wobbles**; turning smoothly from one orientation to
   another (what a quaternion does, and what every engine does) takes the
   short, natural path.
5. **It isn't how people think about turning**: "face the door, then lean
   forward" is one turn after another, which is what the verbs are.

Reading the angles is fine (near pitch ±90° they can jump, and the IDE says
so), and setting one, `heading(90)`, is the 2D case with none of these
problems. A later level can offer all three with the order in the name, say
`set_yaw_pitch_roll(...)`, and make reasons 1–3 the lesson: a flight unit
sets pitch to 90, tries to yaw, and watches it roll.

## The student API

A first sketch. Keyword arguments with defaults everywhere, so the shortest
call works.

```python
from stage3d import box, sphere, cylinder, cone, plane, label, line

b = box()                                   # 100 mm grey cube at the origin
b = box(x=0, y=0, z=600, size=120, color="gold", label="1")
s = sphere(z=300, size=80, color="#3080ff", opacity=0.5)
p = plane(size=(2000, 2000, 0), color="green")   # the floor
```

- **Shapes:** `box`, `sphere`, `cylinder`, `cone`, `plane`, all **centred** on
  their position. `size` is one number (a cube, a ball, a cylinder as wide
  as it is tall) or `(x, y, z)` in millimetres. Cylinders and cones stand
  along their own z.
- **Appearance:** `color` (a name such as `"gold"`, or hex `"#ff8800"`),
  `opacity` from 0.0 to 1.0, `label` (text shown on the object).
- **Reading back:** the readings above: `b.x`, `b.heading()`, `b.nose()`,
  `b.lean()`.
- **Changing:** the action verbs and `heading(deg)` above, plus
  `b.color = "red"`, `b.opacity = 0.3`, `b.label = "done"`,
  `b.visible = False`.
- **Our own extras, not in glTF** (marked as such in export, § Scene model):
  `label(text, x, y, z)` floating text; `line(a, b)` a thin line between two
  points or objects; `cylinder.between(a, b, diameter=20)` a cylinder
  from one object's centre to another's, for graph edges and tree branches.
- **`pos=(x, y, z)`** is accepted as an alias for `x=, y=, z=`, for students
  arriving from VPython.

Animation uses the existing timer, `every(ms, fn)` (`ROBOT.md`); the host
redraws after each callback returns. There is no separate animation loop.

```python
from stage3d import box

spinner = box(size=200, color="orange")

def spin():
    spinner.left(3)

every(20, spin)
```

### Example: a binary tree

Each node is a labelled box; each edge a cylinder between parent and child.
Labels are heap numbers (node `n` has children `2n` and `2n + 1`). The
default camera stands behind the origin looking along +x, so +y, the
stage's left, is on the left of the screen.

```python
from stage3d import box, cylinder

def tree(n: int, y: int, z: int, spread: int, depth: int):
    node = box(y=y, z=z, size=120, color="gold", label=str(n))
    if depth > 0:
        left = tree(2 * n, y + spread, z - 300, spread // 2, depth - 1)
        right = tree(2 * n + 1, y - spread, z - 300, spread // 2, depth - 1)
        cylinder.between(node, left, diameter=20, color="gray")
        cylinder.between(node, right, diameter=20, color="gray")
    return node

tree(1, 0, 1200, 800, 3)
```

Fifteen boxes, fourteen branches. The same function with `x=` instead of
`y=` draws the tree receding away from the camera; with a third coordinate
it becomes a 3D tree. That is the lesson the stage exists to make cheap.

## Rotation: grid mode and smooth mode

Two modes, because two kinds of program need two kinds of exactness.

### Grid mode: exact quarter turns

For falling blocks, voxels and grid robots. Grid is a **property of the
object**, set with `grid=True` (or by a grid-mode shape such as a voxel
block), not a different set of verbs. A grid object:

- turns with the same verbs as everything else, in quarter turns only,
  stored as an **exact integer matrix** (every entry −1, 0 or 1), so forty
  turns later it is still exactly aligned;
- refuses a turn that isn't a multiple of 90 with a kid message ("this
  block lives on the grid: turn it by 90, 180 or 270");
- accepts `heading(deg)` only at 0, 90, 180 or 270.

A falling-block board standing up, facing the camera, turns its pieces with
`lean_left` / `lean_right` (a piece's forward points into the board, along
the camera's line of sight); a board lying flat uses `left` / `right`. A lesson can pick
whichever reads better.

A cube can face **24** ways: its forward can point along any of the 6 axis
directions, and for each, its left can point along any of the 4
perpendicular ones; up then follows from the right-hand rule. (The other 24
of the 48 axis-aligned frames are mirror images, which a rotation can never
produce.)

**Order matters**, and grid mode makes it visible. Both blocks start facing
forward +x, with their left toward +y:

```python
a = box(grid=True)
a.left(90)        # facing +y, left toward -x
a.nose_up(90)     # facing +z (up), left toward -x

b = box(grid=True)
b.nose_up(90)     # facing +z (up), left toward +y
b.left(90)        # facing +y, left toward -z
```

Same two turns, different order, different result: `a` ends facing up, `b`
facing the stage's left with its top toward the camera. A student can check it with a
real block in their hand.

### Smooth mode: any angle

For scenes, simulated robots, drones and AR. Turns of any size, stored
inside as a **unit quaternion**, shown outside as degrees. Students never see
the quaternion. They see verbs going in and `heading()`, `nose()` and
`lean()` coming out. A quaternion is what every engine, glTF and the IMU fusion in
`LOCALIZATION.md` use, so the stage hands it on without conversion, and
it never suffers gimbal lock. It is also a later lesson in its own right
for students who want to look inside.

## Scene model: a subset of glTF 2.0

The stage's scene is a **subset of glTF 2.0**, the Khronos standard every
engine imports, so a student's scene can leave the stage.

| glTF | Stage |
|---|---|
| node: translation, rotation (quaternion), scale | each object; position in mm (metres on export), rotation as above. Scale stays 1: size is set per shape |
| node children | `group()` objects; children's positions are relative to the group |
| mesh | the shape. **glTF has no primitives:** export tessellates box, sphere, cylinder, cone and plane into triangles |
| material `pbrMetallicRoughness.baseColorFactor` | `color` and `opacity` (RGBA) |
| `alphaMode: BLEND` | set when `opacity < 1.0` |
| mesh primitive mode `LINES` | `line(a, b)` |
| `extras` (glTF's field for application data) | our additions, **marked as ours**: a node's `label` text, a shape's kind and size (so a re-import gets a box back, not a triangle soup), and `cylinder.between`'s two endpoints |

Export targets:

- **`.gltf`** (JSON plus buffers): opens in Blender, Godot, Three.js and most
  3D viewers.
- **`.usdz`** for iPhone and iPad **AR Quick Look**: tap the file in Safari
  and the scene stands on the table. Three.js ships a USDZ exporter that the
  web host can use.

Export is a host action (an IDE button), not a student function, so no
file capability is needed (open question 8).

## Friendliness, from VPython

VPython made 3D the easiest graphics in Python teaching, and its good ideas
carry over:

- keyword arguments with sensible defaults (`box()` alone draws something);
- colours by name or hex;
- a camera and lights already set up, so the first program shows something;
- `pos` accepted as an alias.

Two VPython choices deliberately **not** taken:

- **`axis`** (a vector that sets both direction and length). It mixes size
  and facing in one value, and facing here comes from the verbs.
- **End-anchored cylinders** (a cylinder's `pos` is one end). Every shape here
  is centred, so `move_to` means the same thing for all of them;
  `cylinder.between` covers the "from here to there" case explicitly.

Ideas only: VPython's code is MIT and its documentation CC BY 4.0; neither is
copied here. When this is built, VPython gets an entry in `NOTICE`'s ideas
section alongside the others.

## Host commands

Scalar-first, per `HOST_INTERFACE.md` Rule 1: every per-frame call is a few
`i32`s or `f64`s, never a record or a string. Defined once in the
`src/hostmod.rs` table, as the `robot` module is, so every surface (WASM
import, native symbol, debugger, stand-in) derives from one definition.

| Command | Arguments | Notes |
|---|---|---|
| `create_node(kind, parent) -> id` | `i32`, `i32` | kind: box, sphere, cylinder, cone, plane, line, label, group; parent 0 = the stage |
| `remove_node(id)` | `i32` | |
| `set_size3(id, sx, sy, sz)` | `i32` × 4, mm | sphere: diameter in `sx`; cylinder and cone: diameter `sx`, length `sz` |
| `set_position3(id, x, y, z)` | `i32` × 4, mm | relative to the parent |
| `set_rotation_q(id, w, x, y, z)` | `i32`, `f64` × 4 | smooth mode: unit quaternion in the stage frame |
| `set_grid_rotation(id, forward, left)` | `i32` × 3 | grid mode: axis codes ±1 (x), ±2 (y), ±3 (z); up follows. Exact, and readable in a command log |
| `set_color(id, rgba)` | `i32`, `i32` | `0xRRGGBBAA`; alpha from `opacity`. Colour names resolve to this before the call (Rule 4: no strings per frame) |
| `set_visible(id, on)` | `i32`, `i32` | |
| `set_line3(id, x1, y1, z1, x2, y2, z2)` | `i32` × 7, mm | |
| `set_label(id, text)` | `i32`, string | cold path: once per label change, never per frame |
| `set_camera(x, y, z, tx, ty, tz)` | `i32` × 6, mm | camera position and the point it looks at; the default preset is sent at start |

Where the orientation maths lives: the program's side (open question 1). The
host only ever receives a finished quaternion or grid rotation. That keeps
every host a thin renderer, makes the scene identical on all of them, and
lets the debugger and tests see the scene without any renderer.

The **stand-in host** (debugger, tests, any host without a renderer) records
the commands instead of drawing them. A program's scene is then a command
log that probes can print and compare across backends, as every other
feature is checked (`BACKEND_DIVERGENCE.md`). The glTF exporter can run off
the same log.

Frames: the host applies commands as they arrive and redraws after each
`every` callback (or the main program) returns. If per-call cost ever
matters, godot-p2w's design already names the next step: a pinned per-frame
command buffer read as one view (`DESIGN.md` there, "Pinned IO buffer").

## How each host converts axes

Every y-up host uses **one** mapping, glTF's: glTF is right-handed with +Y
up, +Z forward ("the front of an asset faces +Z") and +X left, in metres.

| Stage (REP 103) | glTF / y-up host |
|---|---|
| +x forward | +Z |
| +y left | +X |
| +z up | +Y |
| millimetres | metres (÷ 1000) |
| quaternion (w, x, y, z) | (x′, y′, z′, w) = (y, z, x, w); glTF stores `[x, y, z, w]` |

It is a cyclic permutation of the axes, so handedness and rotation sense are
preserved and quaternion parts permute the same way as positions.

| Host | Engine frame | What it does |
|---|---|---|
| **Three.js** (web IDE; phone AR) | y-up, right-handed, metres by convention | the glTF mapping above; the scene exports with Three.js's own glTF and USDZ exporters |
| **godot-p2w** (`C:\Code\CS Club\godot-p2w`, GDExtension + wasmtime) | y-up, right-handed, metres; Godot's own "forward" is −Z | the glTF mapping, so stage nodes face the way imported glTF assets do. Godot's −Z-forward helpers (`look_at`) aren't used; the program side computes facing |
| **Swift** (later: Apple TV, iPad; RealityKit/SceneKit) | y-up, right-handed, metres | the glTF mapping; USDZ is native |

### Phone AR on an AprilTag

The stage origin is placed on an AprilTag lying on the desk: the tag's
centre is (0, 0, 0), the stage's +z points up out of the tag, and the
stage's +x points toward the printed tag's top edge (an arrow on the printed
sheet shows which way). The tag's known printed size gives true scale, so a
100 mm box is 100 mm on the desk. The detector's own tag frame is converted
by the host, once.

Two routes, both reusing pieces that exist or are planned:

- **Live, on any phone with a browser:** the page opens the camera, a WASM
  AprilTag detector (the same detection the overhead-camera localization
  needs) finds the tag's pose every frame, and Three.js draws the scene over
  the camera image. This needs no WebXR, so it isn't limited to the
  browsers that support WebXR (iOS Safari doesn't, as of this writing).
- **Static, on iPhone or iPad:** export `.usdz` and open it in AR Quick
  Look. It shows the scene as it was at export, not a running program; a
  live iPhone route waits for the Swift host.

## Robots on the stage

A simulated robot is a stage node whose pose comes from the simulator; a
real robot is one whose pose comes from its fused estimate
(`LOCALIZATION.md`: `robot.position()`, `robot.heading()`). Either way the
stage only displays the pose; it never sets it. Moving a robot stays
`robot.set_motor(...)` and, later, robot verbs with **the same names** as the
stage's (`robot.forward(200)`, `robot.left(90)`), so the vocabulary is one
across both.

## What needs compiler work

None of this compiles today. In rough order:

| Needed | For | Now |
|---|---|---|
| `from <host module> import name` | `from stage3d import box` | `from` works for `math` and `random` only |
| keyword arguments and defaults on host functions | `box(z=600, color="gold")` | host functions take positional scalars |
| host objects: a handle (`i32` id) that is a typed value with methods and settable attributes | `b.left(30)`, `b.color = "red"`, returning a node from a function | godot-p2w's design names this `Repr::Handle`; not built |
| an attribute on a host function | `cylinder.between(a, b)` | not supported; fallback spelling `cylinder_between` |
| accessors resolved by argument count at compile time: `heading()` and `heading(90)` as two host entries keyed by (name, arity), so no run-time branch | the accessors | Python spells this one method with a default argument, which is how the library is written and how CPython runs it; the compiler can resolve it statically, as Java resolves an overload. Two `def`s with one name stay what they are in Python (the second replaces the first), never an overload |
| tuple arguments to host functions | `size=(200, 100, 50)`, `pos=(x, y, z)` | tuples exist in the language, not across host calls |
| colour names to `0xRRGGBBAA` | `color="gold"` | at compile time for literals; a runtime table otherwise |
| the orientation maths (quaternions, grid matrices, `look_at`) on the program side, identical on every backend | open question 1 | not built |

The frame, the names, the host command table and the stand-in host can be
written and tested before any of it: probes print the command log.

## Open questions

1. **Where the orientation maths lives.** Lean: a library module written in
   p2w Python itself, the same on every backend, and readable by a student
   who wants to see how a quaternion turns (glass box). That needs
   Python-written modules, a known gap (`UNITS.md`). The alternative is the
   Rust runtime plus a WAT version, which is two implementations to keep
   bit-identical.
2. **The module's name.** `stage3d` is a working name; it should sit beside
   whatever the 2D stage is called.
3. **Settled: signs when reading back.** Beginners read `nose()` and `lean()`,
   positive the way their verbs say; ROS's `pitch()` and `roll()` keep the
   frame's signs and are reached as a right-hand-rule lesson (§ Names for
   orientation, § Readings). The frame itself is unchanged.
4. **Setters for nose and lean.** This proposal has none (`nose()` and
   `lean()` only read), keeping Euler-angle traps out of beginner code. A
   later level adds `set_yaw_pitch_roll` with its order in the name. Is
   `heading(deg)` alone enough for every early lesson?
5. **Grid units.** Do grid objects take positions in cells (`x=3`) or in
   millimetres snapped to a cell size? Cells read better in a game;
   millimetres keep one unit everywhere.
6. **Labels:** always facing the camera (billboards), or fixed to the
   object's face?
7. **Colour names:** CSS's 148, or a short list a student can learn?
8. **Export from a program** (`stage3d.save("scene.gltf")`) would need the
   file capability; is the IDE button enough?
9. **Physics and collisions** are out of scope here. Falling-block games need
   collision on the grid, which is simple integer work; anything smooth
   needs a physics engine and is a separate proposal.
10. **Several AprilTags:** one tag is the origin; can more tags extend or
    steady the anchor (the same multi-tag fusion as the overhead camera)?

## Where the ideas come from

- **ROS REP 103 / REP 105**: the frame and the roll/pitch/yaw names.
- **Logo** (Papert and colleagues): turtle verbs in the object's own frame.
- **glTF 2.0** (Khronos): the scene model, its frame, `extras`.
- **VPython** (code MIT, documentation CC BY 4.0): the friendliness listed
  above; ideas only, nothing copied.
- **AR Quick Look / USDZ** (Apple) and Three.js's exporters: the iPhone route.
