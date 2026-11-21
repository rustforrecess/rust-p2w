# Where is the robot? Localization and sensor fusion — proposal

**Status: PROPOSAL, not built (2026-11-19).** Nothing here is implemented.
Accuracy figures are typical values from general knowledge, not
measurements, and are marked so; each should be checked against real parts
before anything depends on it. This extends `docs/ROBOT.md`, whose "later
slices" line lists `robot.position()` and `robot.heading()`.

## The proposal in one paragraph

A robot knows where it is by combining several imperfect sources, each
reporting a position **and how sure it is**, in one frame: a **base**
(where the arena or field is in the world) plus an **offset** (where the
robot is relative to it). Indoors the overhead camera gives millimetres;
outdoors a phone gives metres; nearby phones give a coarse fix good to tens
of metres; wheel odometry and the gyro fill in between. A filter blends
them, trusting each in proportion to its certainty. Students meet this as a
ladder, from a weighted average they write themselves to a library filter
they inspect, and the simulator can grade them because it knows the truth.

## Coordinates: base plus offset

Treat a world position like a memory address: a **base** plus an
**offset**.

- **Base:** the arena's or field's origin as latitude, longitude and
  altitude, set once: by the teacher, by a phone fix averaged over a few
  minutes, or by a coarse fix from nearby phones.
- **Offset:** where the robot is relative to the base, `x` and `y` in
  millimetres (and `z` where it matters), from the robot's own sensors.
- **Absolute position:** base plus offset, computed only when needed, for a
  world map or a field record.

Why this shape:

- **Programs are position-independent.** A robot program written in offsets
  runs unchanged in any classroom or field; moving the arena changes the
  base, not the code, as relocating a program does.
- **It fixes precision.** The base is stored once at full precision; offsets
  stay small, readable numbers (`(320, -150)`, not `41.6621734`), and fit in
  32-bit floats.
- **The base's error doesn't spoil the offsets.** A base 4 m off shifts the
  whole arena on the world map by 4 m; positions *within* the arena keep the
  camera's millimetres. One careful measurement serves everything.
- **Frames nest like address translation.** Robot in arena, arena in room,
  room on the globe: a chain of base-plus-offset steps, as ROS's frame tree
  and as virtual-to-physical address translation. A lesson that links
  robotics to how computers address memory.

Where the analogy bends, worth teaching too:

- **Converting isn't plain addition.** The offset is in millimetres and the
  base in degrees on a sphere; east-west millimetres are fewer degrees the
  further from the equator. A conversion function lives at the edge
  (`gps.to_global(base, offset)`, `gps.to_local(base, where)`), as ROS's
  `navsat_transform` does; students call it, not reimplement it.
- **One base covers a region, not the planet.** The flat-offset
  approximation holds over a classroom, a park or a few kilometres; beyond
  that a new base, the way a far address needs another page or segment.

Latitude, longitude and altitude are the right way to **record and share** a
location, because they are universal. They are the wrong way to **drive**:
they are angles on a sphere, not distances (a degree of longitude is about
85 km at Connecticut's latitude, 111 km at the equator), so even "how far is
the other robot" needs spherical maths; and at arena scale the numbers
differ in the eighth decimal place.

## Conventions: ROS's, in student units

ROS's REP 103 and REP 105 (from general knowledge; stable for years):

- SI units: metres, radians, seconds.
- Right-handed frames; on the robot x forward, y left, z up. Roll about x,
  pitch about y, yaw about z; positive yaw is counter-clockwise seen from
  above, so yaw 0 faces +x. Geographic frames are east-north-up.
- Frames `base_link` (the robot), `odom` (smooth, drifts), `map` (globally
  right, may jump when corrected), related by `tf2`.
- Orientation in messages is a quaternion; roll, pitch and yaw are for
  people.

**p2w uses the same axes and directions, and SI units underneath** (metres,
radians, seconds, as ROS does), with the student writing each value's unit
(`mm(200)`, `degrees(90)`; `docs/UNITS.md`, decided 2026-11-21). So
converting to ROS is no conversion at all. `sim.rs` already documents
`heading_deg` as turning anticlockwise from facing +x. Students see angles,
not quaternions (an advanced lesson later). The `odom`/`map` split is a
ready-made lesson: "your gyro says you're here, the camera says you're
there".

## The robot API this needs

| Call | What | Source |
|---|---|---|
| `robot.position()` | offset from the base: x, y as distances | the fused estimate |
| `robot.heading()` | yaw as an angle, counter-clockwise from +x | gyro, corrected by the camera or compass |
| `robot.tilt()` / `tilt_state()` | how far from upright; LEVEL/TILTED/FLIPPED | IMU (exists) |
| `robot.roll()`, `robot.pitch()` | lean direction, for lessons that need it | IMU |
| `robot.turn_rate()` | an angle per second (a rate; a later unit) | gyro |
| `robot.on_bump(fn)` | a collision: an acceleration spike | accelerometer |
| `robot.gyro_rate()`, `robot.accel_angle()` | the raw readings, so students can write their own filter | IMU |
| `robot.uncertainty()` | how sure `position()` is, as a distance | the fused estimate |

**Tilt is not a fourth angle**: it is derived from roll and pitch (how far
from upright, whichever way). It stays the right call for games; roll and
pitch are for lessons that care about direction. A separate `gps` module
holds latitude, longitude and altitude, and the base/offset conversion.

Units fit the units proposal (`docs/UNITS.md`): positions as `Distance`,
angles as `Angle`.

## Sources, and how good each is

Typical figures, not measured:

| Source | Gives | Typical accuracy | Drifts? | Cost |
|---|---|---|---|---|
| Wheel odometry + gyro (on the robot) | motion, ~100×/s | good short-term, error grows | yes | built in |
| Overhead camera + AprilTags | absolute x, y, heading in the arena | a few mm | no | a webcam |
| Phones around the arena as cameras | the same, from several angles | mm–cm | no | devices on hand |
| Phone on the robot: AR tracking (ARKit/ARCore) | its own motion | cm, slow drift | slowly | a phone |
| Phone on the robot: GPS, outdoors | absolute, on the globe | 3–5 m open sky | no | a phone |
| Cheap GPS module (u-blox NEO-6M/M8 class) | absolute, on the globe | 2–5 m open sky; 10 m+ near buildings; altitude about twice as bad | no | ~$10–20 |
| RTK GPS (u-blox ZED-F9P class) | absolute, on the globe | 1–2 cm, with a correction source | no | ~$200+ |
| UWB anchors (DWM3000 class) | absolute, indoors | 10–30 cm | no | ~$20–40 each |
| Nearby phones sharing their location | a coarse fix | ~5–30 m (phone GPS + radio range) | no | devices on hand |
| Wi-Fi fingerprints (the Pico 2 W can scan) | which room | room-level | no | built in |
| Wi-Fi geolocation (scan, look up in a map of access points) | absolute, on the globe | ~20–50 m | no | built in + a map |

**Resolution is not accuracy.** A cheap GPS prints coordinates to about
0.000001° (about 11 cm) but is right to metres. The digits look precise and
aren't: the "measurements are never exact" lesson from `tilt()`, again.

### Coarse to fine

The sources form layers, as most real robots do:

- **Coarse:** Wi-Fi geolocation or nearby phones (tens of metres), or Wi-Fi fingerprints (which
  room). Keeps the robot from being totally lost when nothing better is
  available.
- **Medium:** GPS on a phone or module (metres).
- **Fine:** camera, UWB, odometry (millimetres to centimetres).

Fusion weights each by its certainty, so a 20 m fix never overrides a 5 mm
one. Which accuracy a task needs:

| Task | Needs | Coarse (20 m) enough? |
|---|---|---|
| Which part of the park or field | tens of metres | yes |
| Head back toward the meeting point | tens of metres, then closer | to get close |
| A swarm spread over an area | tens of metres | yes |
| Roughly where a sample was taken | metres to tens | mostly |
| Stay out of the pond | a metre or two | **no** |
| The sumo ring | millimetres | no |

**Safety rule:** anything near a hazard (water, a drop, a road) relies on
the fine layers only, never the coarse one.

### Crowdsourced location the robot gets itself: Wi-Fi geolocation

Find My (below) crowdsources location, but the answer goes to an account,
never to the device. Wi-Fi geolocation is the crowdsourced source that
answers **the robot itself**:

- The Pico 2 W scans the access points it hears (their hardware addresses
  and signal strengths).
- A map of where access points are turns that list into "about here,
  ±20–50 m". No GPS, no phone, no account.
- It works wherever there is Wi-Fi: schools, towns, parks near buildings.

Where the map comes from:

| Map | Coverage | Catch |
|---|---|---|
| Google's Geolocation API | the best | API key and billing; Google sees every query |
| BeaconDB (community successor to Mozilla's Location Service, retired 2024) | thinner | current state and terms unverified |
| Commercial (Unwired Labs, Skyhook, …) | good | paid; the vendor sees every query |
| **Our own, class-built** (below) | where the class has been | has to be collected |

Every lookup tells the service where the robot is, and so where the child
is. For a school that means a service that doesn't log, or a local map.

### Class-built crowdsourcing: a Wi-Fi map, and phones as beacons

**A Wi-Fi map the class collects.** The robot is the scanner: a web page
can't scan Wi-Fi at all, iOS doesn't let apps scan, and Android allows only
a few scans per two minutes in a native app. So the pair works together:
the robot scans while the student's phone (our page, location permission)
supplies GPS, and each record is "at this latitude and longitude, these
access points at these strengths". Once a class has walked the school and
the park, any robot finds itself from Wi-Fi alone. The map lives on the
classroom host and never leaves; collecting it, finding the gaps and
testing it against GPS is a project in itself. Rules: school and public
access points only (a home router's address is effectively personal data),
and an access point whose network name ends in `_nomap` is never recorded,
as Google's convention asks.

**Phones as beacons, while the student is using the app.** Find My's design
in miniature, with the answer going to the robot:

- The phone broadcasts a session ID that changes every few minutes and
  means something only to the classroom host: never its coordinates, never
  a name, so a receiver that isn't ours learns nothing.
- The phone sends its GPS location privately to the host, tied to that ID.
- A robot reports which IDs it hears and how strongly; the host replies
  "near these phones, so about here, ±10–20 m". Several phones narrow it.

A web page can't broadcast Bluetooth, so this needs a native app: Android
can broadcast a custom beacon while open, an iPhone an iBeacon only while
the app is on screen. The no-app fallback inverts it: the robot runs its
own Wi-Fi network, phones join it through our page, the robot measures each
phone's signal strength and the page sends that phone's GPS.

Either way the fix is coarse: the phone's GPS error plus radio range
(signal strength is a poor ruler). Altitude is poor too (phone GPS altitude
is roughly twice as bad as its horizontal position), so height above the
base comes from the robot's own sensors (a barometer, or simply "the
ground"). It shines for a **swarm in the field**: cheap robots without
GPS, a few phones around the pond, each robot borrowing a coarse fix.

The simplest case needs neither: the student's phone tells the student's
own robot directly (§ Phones as sensors), over Web Bluetooth on Android or
the robot's own Wi-Fi network on an iPhone, and nothing goes anywhere else.

### Wi-Fi fingerprints

The Pico 2 W can scan the school's access points and their signal
strengths. A teacher walks the building once and records each room's
fingerprint; afterwards the robot matches what it hears, on its own, with no
phones, no GPS and no data leaving the room. Room-level only, but private
and phone-free. (The class-built map above is the same idea with
coordinates instead of room names.)

### Not used: Apple's and Google's tracker networks

Find My works by a tag broadcasting a rotating public key; passing Apple
devices attach **their own** location, encrypt it to that key and upload it;
only the owner can decrypt. Google's Find Hub works the same way. Elegant,
and a fine **lesson** in public-key cryptography, privacy by design and
crowdsourcing (simulable in p2w with toy keys). Not a source here:

- **The tag never knows where it is.** An AirTag has no GPS; the location
  exists only in the owner's account, and there is no official way for
  software to read it, even for your own tag. Taking the hardware apart
  doesn't help: there is no location inside.
- **Haystack-style firmware** (OpenHaystack, macless-haystack, FindMy.py on
  the server) would let the robot be its own tag and read reports back, but
  it logs in as an unofficial client with a real Apple ID: against Apple's
  terms, bannable, breakable by any update. Fine for a personal experiment;
  not something a school should depend on.
- Reports are minutes to an hour old, need passing iPhones, and are the
  passing phone's position plus Bluetooth range: too slow and coarse to
  drive by.
- **Certification** (Apple's MFi Find My program, Google's Find Hub
  accessory certification) is a company process (NDAs, lab testing,
  approval) that buys exactly what a $29 tag already gives: the owner sees
  the robot in an app. Not worth it unless kits sell at scale and "find my
  lost kit" becomes a customer request; even then, a pre-certified module.

**Finding a lost robot: the family's tag.** The robot has a tag-sized
pocket or clip (not a magnetic mount; see the magnet-safety rule). A family
that wants one puts in **their own** AirTag or Google tag, registered to
their own account, so the location goes only to them: the school never sees
it, stores nothing, discloses nothing. A school-registered tag on a robot
that goes home would send a child's route and home address to an
institution, so school tags stay on school-only robots. Anti-stalking
alerts behave exactly as for any family tag in a backpack.

## Phones as sensors: privacy requirements

A phone is an excellent sensor pack (GPS, compass, IMU, camera). Used
**directly, with permission**, not through a tracker network:

- A student or teacher opens a page; the browser's own prompt asks for
  location, motion or camera, in plain view, per session, with a visible
  "sharing" indicator.
- Readings go to the robot or the classroom host and are **discarded, never
  stored or sent to an outside service**.
- Sharing stops when the page closes.
- **School devices must work just as well**: not every child has a phone,
  and equity matters more than convenience.
- It is a **capability like any other**: the host grants "location" to a
  robot program the way it grants motors, so `capabilities()` lists it and
  a teacher can see it (the capability-broker design).

These are requirements, not suggestions.

## Sensor fusion: a ladder

1. **Weighted average.** Two readings of the same thing with uncertainties
   σa, σb: `fused = (a/σa² + b/σb²) / (1/σa² + 1/σb²)`. The result is more
   certain than either. Middle-school algebra; students write it.
2. **Complementary filter.** One sensor smooth but drifting (gyro), one
   honest but noisy (accelerometer, or the camera for heading):
   `angle = 0.98 * (angle + gyro_rate() * dt) + 0.02 * accel_angle()`.
   The board's `tilt()` will very likely be computed this way once the IMU
   is wired. Students write it.
3. **Kalman filter, 1D.** Predict (move by odometry, grow the uncertainty
   P), update (blend a measurement with weight `K = P / (P + R)`, shrink P).
   A few lines with floats; students print P and watch it grow and shrink.
4. **Extended Kalman filter** over x, y and heading, with camera, odometry
   and GPS: what ROS's `robot_localization` does. Library-level; students
   use and inspect it.

**Catching a sensor that lies.** Before blending a measurement, check it
against the prediction; one wildly off (a misread tag, a GPS jump) is
rejected. Verification literacy as a working mechanism.

Where each rung runs:

| Rung | Runs on |
|---|---|
| Complementary filter (tilt, heading) | the Pico; a few multiplies per tick, cheap with float fields |
| 1-D Kalman, student-written | anywhere; the browser simulator first |
| EKF over camera, odometry, GPS, nearby phones | laptop, phone or Pi |

## The simulator makes it gradable

`rust_p2w::sim` knows the true position. Add **sensor noise from a seeded
random generator**, so a run is reproducible and a test can check that a
student's filter beats the raw sensors; plot raw readings, the estimate and
the truth together. "How do we know it's better?" answered with evidence.

## Plan

| Step | Work |
|---|---|
| 1 | Raw IMU calls (`gyro_rate`, `accel_angle`) and noisy sensor models in `sim.rs`, seeded; ground truth exposed to tests |
| 2 | `robot.position()` / `heading()` from the overhead camera in the simulator and the IDE arena |
| 3 | The complementary filter on the board for tilt and heading, once the IMU is wired |
| 4 | Lessons for rungs 1–3, graded against ground truth |
| 5 | The `gps` module: base/offset conversion, latitude/longitude/altitude for records |
| 6 | Phones as sensors (camera around the arena; GPS and compass on the robot), with the privacy requirements above |
| 7 | The class-built Wi-Fi map: robot scans + phone GPS, stored on the classroom host; lookup on the robot or host |
| 8 | Phones as beacons (native app, rotating session IDs), if the Wi-Fi map leaves gaps |
| 9 | Host-side fusion (EKF) over camera, odometry, phone GPS, Wi-Fi geolocation and nearby-phone fixes |

## Open questions

1. Which IMU part, and does its driver compute orientation on the chip or
   leave fusion to us?
2. One overhead camera, or phones from several angles, for the classroom
   arena?
3. For field work, a phone strapped to each robot, or cheap GPS modules?
4. Does the nearby-phones scheme need a native app, or can the robot listen
   for the phones' Wi-Fi instead?
5. How is a field base set and shared: the teacher's phone, averaged, at
   the start of a session?
