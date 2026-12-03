# The 3D stage — design

**Status: PROPOSAL, not built (2026-11-20). Thinking, not settled:** this is
the most likely direction, and any of it can change once it meets real
lessons and real hosts. § Compiler work lists what each part needs.

One 3D stage, driven by student Python through host commands, shared by
3D scenes, simulated and real robots, block and voxel games, and phone AR on
an AprilTag. One frame, one set of names: "forward 200, left 90" means the
same to a turtle, a robot, a block and an AR scene. The goal is simple for a
beginner, true to school maths and industry, and never something to unlearn.

## The frame

ROS REP 103, as in `ROBOT.md` and `LOCALIZATION.md`:

- **x forward, y left, z up**, right-handed;
- **SI underneath** (metres, radians, seconds, as ROS does), with **the
  student writing each value's unit**: `mm(600)`, `degrees(90)`, `ms(50)`
  (`docs/UNITS.md`, decided 2026-11-21). A bare number where a distance or
  angle is expected is a compile error ("`left(90)`: 90 what?");
- **positive anticlockwise** looking down an axis from its positive end (the
  right-hand rule: thumb along the axis, fingers curl positive).

**2D is the floor seen from above:** x right, y up, angles anticlockwise
from +x. That is the school coordinate plane (Common Core 5.G.A.1), the unit
circle (HSF-TF.A.2), Python's `turtle` and a robot's map, all at once.

**Page layout counts y up too (decided 2026-12-02).** `set_position(sel,
x, y)` places an element's bottom-left corner, measured from the bottom-left
of what holds it, and `pointer_y()` counts up from the element's bottom
edge. Plots (`docs/PLOTTING.md`) use the same plane. No student-facing
number anywhere is y-down.

Y-up engines (Three.js, Godot, glTF) and y-down screens convert inside the
host; students never see another frame. Units hold everywhere; a host's
zoom decides how big a millimetre looks.

**The starting pose is all zeros:** at the origin, facing +x, level. Every
object starts there and every angle is measured from it.

## Six verbs, six measures

A pose is six numbers: where (x, y, z) and which way it faces (a turn about
each axis). Each axis has one move verb, one turn verb, and readings:

| Axis | Move along it | Turn about it | Reading |
|---|---|---|---|
| **x** (forward) | `move_x(distance)` = `forward` / `back` | `rotate_x(angle)`: lean, right side down positive | `x`; `lean()` |
| **y** (left) | `move_y(distance)` = `slide_left` / `slide_right` | `rotate_y(angle)`: nose **down** positive = `nose_down` / `nose_up` | `y`; `nose()` (up positive) |
| **z** (up) | `move_z(distance)` = `up` / `down` | `rotate_z(angle)`: turn left positive = `left` / `right` | `z`; `heading()` |

- **Verbs act on the object's own axes**, as a turtle's do: `move_x` goes
  the way it faces. At the starting pose its axes and the stage's coincide.
- **`move_*` and `rotate_*` are canonical. The beginner words are declared
  synonyms**, each exactly one canonical call with a fixed sign
  (`left(d)` = `rotate_z(d)`, `nose_up(d)` = `rotate_y(-d)`). One table holds
  them; the IDE shows the canonical form on hover. Beginners write the words,
  older students the axis verbs.
- **`rotate_x/y/z` are the textbook rotation matrices** `Rx`, `Ry`, `Rz`
  (right-handed, active, column vectors), and the names CSS (`rotateX`) and
  every engine (`rotation.x`) use. A turn about the object's own axis is
  `R ← R · Rz(θ)`. On a 2D stage only `rotate_z` exists: the 2×2 rotation
  matrix (Common Core N-VM.C.12).
- Plus `move_to(x, y, z)` (stage position) and `look_at(thing)`.

### Readings

Read with no argument; some also set, as `turtle`'s `pencolor()` /
`pencolor("red")` do. A reading means the same thing in both forms:

| Reading | Means | Sets? |
|---|---|---|
| `x`, `y`, `z` | position in the stage, distances | yes, like `move_to` |
| `heading()` / `heading(angle)` | direction, anticlockwise from +x | yes |
| `nose()` | how far the nose points above level, an angle | no |
| `lean()` / `lean(angle)` | how far it leans right, an angle | yes |

**Why `nose()` is up-positive when `rotate_y` is nose-down-positive.** With z
up, right-handed and anticlockwise heading, y must point left, and the
right-hand rule about a left-pointing axis tips the nose down. No frame
avoids a minus sign somewhere (aircraft and drones put z down instead, which
makes heading clockwise). Here it lives in one reading, so `nose_up(30)`
raises `nose()` by 30 and nothing contradicts.

**Other names for the same six**, so lessons match each industry exactly:

| | Direction | Nose | Lean |
|---|---|---|---|
| Robots (ROS) | `heading()` / `yaw()` | `pitch()` = −nose | `roll()` = lean |
| Drones, aircraft, compasses | `compass()` = (90 − heading) mod 360 | `nose()` | `lean()` |

`compass()` is where I point, clockwise from north (+y); Scratch's
`direction` is a compass value. `bearing_to(thing)` is the compass direction
to another object, as navigators use "bearing". `robot.tilt()` is how far
from upright, from nose and lean.

**Beginners never set three angles at once.** Three angles mean nothing until
their order is stated, the same pose has many triples, and at nose ±90° two
of them become the same turn (gimbal lock). Verbs one per line make the order
visible. A later level can offer `set_yaw_pitch_roll(...)` and make those
traps the lesson.

**Each kind of thing does the verbs it physically can.** A ground robot
can't `nose_up` or `move_z`; a real robot can't `move_to`. Calling one is a
compile-time error naming the reason. Every object shows a small front
marker, as the turtle showed its arrowhead.

## Two rotation modes

- **Grid mode** (`grid=True`), for blocks, voxels and grid robots: quarter
  turns only, stored as exact integer matrices (`Rz(90°)` has rows
  `(0,−1,0)`, `(1,0,0)`, `(0,0,1)`), so forty turns later it is still exact.
  A cube can face 24 ways. Any other angle is refused with a kid message.
  Order matters, and students can check it with a real block:

  ```python
  a = box(grid=True)
  a.left(degrees(90))
  a.nose_up(degrees(90))     # a ends facing up
  b = box(grid=True)
  b.nose_up(degrees(90))
  b.left(degrees(90))        # b ends facing left, top toward the camera
  ```

- **Smooth mode**, everything else: any angle, stored as a quaternion,
  shown as degrees. No gimbal lock; it is what engines, glTF and IMU fusion
  use. Students only see verbs in and readings out.

## The student API

```python
from stage3d import box, sphere, cylinder, cone, plane, label, line
from units import mm, degrees, ms

b = box(z=mm(600), size=mm(120), color="gold", label="1")
s = sphere(z=mm(300), size=mm(80), color="#3080ff", opacity=0.5)
```

Every position, size and angle carries its unit; the casts come from the
`units` module (`docs/UNITS.md`). A position left out defaults to the
origin.

- Shapes are centred; `size` is a distance or `(x, y, z)` of distances; cylinders and
  cones stand along their own z.
- `color` by name or hex, `opacity` 0.0–1.0, `label`, `visible`, `front`.
- `line(a, b)`, `label(text, x, y, z)`, and `cylinder.between(a, b)` for
  graph edges and tree branches.
- `pos=(x, y, z)` is accepted as an alias for students arriving from VPython,
  whose friendliness (keyword arguments, defaults, a camera already set up)
  this borrows; not its `axis` or end-anchored cylinders.
- Animation uses `every(duration, fn)`, e.g. `every(ms(20), spin)`; the
  host redraws after each callback.

A binary tree, labelled with heap numbers. The default camera stands behind
the origin looking along +x, so +y is on the left of the screen:

```python
from stage3d import box, cylinder
from units import mm, Distance

def tree(n: int, y: Distance, z: Distance, spread: Distance, depth: int):
    node = box(y=y, z=z, size=mm(120), color="gold", label=str(n))
    if depth > 0:
        left = tree(2 * n, y + spread, z - mm(300), spread / 2, depth - 1)
        right = tree(2 * n + 1, y - spread, z - mm(300), spread / 2, depth - 1)
        cylinder.between(node, left, diameter=mm(20), color="gray")
        cylinder.between(node, right, diameter=mm(20), color="gray")
    return node

tree(1, mm(0), mm(1200), mm(800), 3)
```

## Scene model: a glTF 2.0 subset

Nodes with position, rotation (quaternion) and scale; children for
`group()`; base colour and opacity (`alphaMode: BLEND` below 1.0); lines as
`LINES` primitives. glTF has no primitive shapes, so export tessellates them
and records the shape, label and `between` endpoints in `extras`, marked as
ours. Exports `.gltf` (Blender, Godot, Three.js), `.usdz` (iPhone AR Quick
Look) and `.3mf` / `.stl` (3D printing; lines and labels left out, since a
printer needs closed solids), from an IDE button, so no file capability is
needed.

## Host commands

Scalar-first (`HOST_INTERFACE.md` Rule 1), defined once in `src/hostmod.rs`
like `robot`. Distances cross as **integer millimetres** and angles inside
finished rotations: an exact wire format, converted from the student's SI
values at the boundary, so hosts never see units and students never see
the wire format. The orientation maths runs on the program side; hosts only
render.

| Command | Arguments |
|---|---|
| `create_node(kind, parent) -> id` | `i32`, `i32` |
| `remove_node(id)` | `i32` |
| `set_position3(id, x, y, z)` | `i32` × 4, mm |
| `set_rotation_q(id, w, x, y, z)` | `i32`, `f64` × 4 |
| `set_grid_rotation(id, forward, left)` | `i32` × 3; axis codes ±1, ±2, ±3 |
| `set_size3(id, sx, sy, sz)` | `i32` × 4, mm |
| `set_color(id, rgba)` | `i32`, `i32` (`0xRRGGBBAA`) |
| `set_visible(id, on)` | `i32`, `i32` |
| `set_line3(id, x1, y1, z1, x2, y2, z2)` | `i32` × 7 |
| `set_label(id, text)` | `i32`, string (cold path) |
| `set_camera(x, y, z, tx, ty, tz)` | `i32` × 6 |

The stand-in host records commands instead of drawing, so a scene is a
command log that probes compare across backends.

### One frame, every host

Students see one frame everywhere: robots, games, AR, VR, 3D modelling and
3D printing. Every engine, device and file format sits behind a host that
converts once, with one of only two tables:

| Host | Native frame | Conversion |
|---|---|---|
| Real and simulated robots (ROS, Gazebo, Isaac Sim), the Pico's IMU | REP 103 (z up, x forward) | none |
| 3D printing (`.3mf`, `.stl`, slicers), Blender | z up, front toward you (−Y) | **the making table** below |
| Three.js (web IDE), Godot (`godot-p2w`), WebXR and OpenXR (VR/AR), ARKit, `.gltf` and `.usdz` export | y up | **the glTF table** below |

**The making table** (z up, front −Y, millimetres): stage x → −Y, y → X,
z → Z, a quarter turn about the vertical. It puts a model's front toward the
person at the printer, matches 3MF's frame (right-handed; origin at the
bed's bottom-front-left; X right, Y back, Z up; the bed at z = 0; 3MF Core
1.4.0 §3) and is exactly what Blender produces when it imports our glTF, so
the two routes agree (checked: glTF table then Blender's importer equals
this table).

**3D printing export:** **`.3mf`** first, because it declares its units
(`unit="millimeter"`, the default), so a 50 mm part prints at 50 mm.
`.stl` stores no units at all and every slicer assumes millimetres, so STL
export always writes millimetres. Either way the export lifts the model so
its lowest point sits on the bed (z = 0) and it lies in the positive octant,
as 3MF asks. Units on the stage are SI, so this is the one place
(with the host wire format) where metres become millimetres.

**The glTF table**, the only conversion any host carries (y up, +Z front,
+X left, metres): stage x → Z, y → X, z → Y; mm ÷ 1000 on the wire;
quaternion (w, x, y, z) → glTF `[y, z, x, w]`. It is a proper rotation (no
mirroring), so turns convert exactly. Every y-up host uses this same table,
so the live view, an exported `.gltf` and an AR scene agree.

**Godot has two "fronts".** Models face +Z (glTF's front, and this table);
cameras and `look_at` face −Z by default. A Godot host that calls `look_at`
passes `use_model_front = true` (Godot 4); one that sets transforms from
the table needs nothing. (rclgd, the ROS 2 bridge for Godot, maps ROS
forward to −Z instead: a half-turn about the vertical from this table,
equally valid, but not ours.)

**Conformance test** (for the stand-in host when it is built, and every real
host): from the starting pose,
`forward(mm(200))`, `left(degrees(90))`, `nose_up(degrees(30))` must give
`heading()` 90°, `nose()` 30°, and:

| Frame | Position (m) | Forward | Up |
|---|---|---|---|
| Stage = robot | (0.2, 0, 0) | (0, 0.866, 0.5) | (0, −0.5, 0.866) |
| Every y-up host (glTF table) | (0, 0, 0.2) | (0.866, 0.5, 0) | (−0.5, 0.866, 0) |
| 3D printing and Blender (making table), before lifting onto the bed | (0, −200, 0) mm | (0.866, 0, 0.5) | (−0.5, 0, 0.866) |

A host that gets the table wrong fails here instead of showing a sideways
robot. Numbers computed from the textbook `Rz`, `Ry` with own-axis turns
(`R ← R · Rz(θ)`), as above.

**Phone AR:** the stage origin sits on an AprilTag on the desk, +z up out of
it; the tag's printed size gives true scale. Live on any phone browser via
camera + WASM AprilTag detection + Three.js (no WebXR needed); static on
iPhone via `.usdz` in AR Quick Look.

**Robots** appear as nodes whose pose comes from the simulator or the fused
estimate (`LOCALIZATION.md`); robot motion uses the same verb names.

## Compiler work

`from <host module> import`; keyword arguments and defaults on host
functions; host objects (an `i32` handle with methods and attributes,
godot-p2w's `Repr::Handle`); `cylinder.between` (fallback
`cylinder_between`); tuples across host calls; colour names to RGBA;
accessors resolved by argument count at compile time (written in Python as
one method with a default argument); the orientation maths on the program
side, ideally as a p2w Python module (needs Python-written modules).

## Open questions

1. Where the orientation maths lives: a p2w Python module (readable, one
   implementation) or the runtime plus WAT.
2. The module's name, beside the 2D stage's.
3. Does any early lesson need a `nose(angle)` setter?
4. Grid positions in cells or snapped millimetres?
5. Labels facing the camera, or fixed to a face?
6. Colour names: CSS's 148, or a short list?
7. Collisions: integer grid collisions for block games; smooth physics is a
   separate proposal.
8. Several AprilTags to steady the AR anchor?

## Sources

ROS REP 103/105; Logo's turtle; glTF 2.0; PX4/MAVLink attitude conventions;
VPython (ideas only; credit goes in `NOTICE` when built); Apple AR Quick Look.
