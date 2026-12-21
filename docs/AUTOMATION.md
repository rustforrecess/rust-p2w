# Automation: programs that react to data and time — proposal

**Status: PROPOSAL, not built (2026-11-21).** Seven pieces of work that let
a p2w program run as an automation: a classroom hub that fetches a small
JSON summary and shows it on a Pico's display, and an activity running
inside PXC's sandbox. Each piece below says what exists today (checked
against the code the same day) and what is decided.

## What students see

```python
import json
import http
import display
from units import minutes

URL = "http://hub.local/today.json"

def refresh():
    try:
        today = json.loads(http.get(URL))
    except OSError:
        display.text(0, "offline, trying again soon")
        return
    display.clear()
    display.text(0, today["lunch"])

refresh()
every(minutes(10), refresh)
```

- **Things happen on a schedule or when data changes**: `every`, `at`,
  `on_change`, the same callback shape the robot already uses.
- **Data arrives as JSON** and is read with Python's own `json` module.
- **Failures are normal, and handled with `try` / `except`**, exactly as in
  Python: the network drops, a reply isn't valid JSON, a key is missing.
- **A program can only reach what it was granted**: the hosts on its
  allow-list, nothing else, and the IDE shows that list.
- Durations carry units (`minutes(10)`), as everywhere (`docs/UNITS.md`).

## Decisions this rests on

| Decision | Where |
|---|---|
| SI underneath; units required and written by the student; casts in a `units` module | `docs/UNITS.md` (2026-11-21) |
| New standard interfaces target **WASI 0.3**; `wit-bindgen` arrives with the first one | `HOST_INTERFACE.md` (2026-11-21); the component build already targets the 0.3 canonical ABI (Jul 2026) |
| PXC: align the **contract**, defer the transport; the PXC build is a **linear-memory component** (LLVM + `p2w-rt`), proven end to end through jco (rust-p2w 30e8665) | `acornstem/ACTIVITY_INTERFACE.md`, "PXC fit-test + decisions" |
| The compiler never emits xAPI: activities report through PXC capabilities, the host adapts outward | the same document, standards layering |
| Diagnostics have stable codes and numbers | `ERROR_CODES.md` (from `src/codes.rs`) |

## 1. PXC's sandbox API

**Today:** `component.rs` grants `get_field` / `set_field` with plain strings.

**PXC's real shape** (from the June fit-test against `edly-io/pxc`, which is
Apache-2.0): fields are **JSON values with manifest scopes** (activity,
user+activity, course, user+course); `sendEvent`; the grading calls
`reportCompleted`, `reportPassed`, `reportFailed`, `reportProgressed`,
`reportScored`; an append-only `logAppend`; `storageRead` / `storageWrite`;
`httpRequest`; and the activity exports `get-state` / `on-action`.

**Proposal:** an `activity` module spelling PXC's calls in Python style
(`activity.get(name, scope=...)` returning a JSON value,
`activity.set(...)`, `activity.send_event(...)`, `activity.report_scored(0.8)`),
lowered to PXC's WIT in the component build and to the existing `env.*`
transport in the live IDE (decision 1 above).

**Milestone:** one p2w-written activity running in PXC's demo server. The
chain to a running component exists; what remains is mapping to PXC's real
WIT (`get-state` / `on-action`, scoped fields, `logAppend`) and JSON values
(piece 3). Adopting PXC's WIT is code-derived, so it goes in `NOTICE` as
such, keeping the record that our activity contract was designed
independently first.

## 2. One event model

**Today:** `every(duration, fn)` (a duration from `units` since 2026-11-21:
`every(minutes(10), refresh)` works), the robot's `on_tilt` / `on_tag`, and the
web's `on(selector, event, fn)`.

**Proposal**, host-neutral:

| Call | Runs `fn` |
|---|---|
| `every(duration, fn)` | repeatedly: `every(minutes(10), refresh)` |
| `at(time_of_day, fn)` | once a day at that time |
| `on_change(key, fn)` | when a watched value changes (a field, a sensor state) |

- **Handlers take no arguments and read the value**, as `on_tilt` already
  does ("fires on any change; the handler reads the state"), so no new
  calling convention is needed.
- **`every` takes a duration** (decided): `every(50, ...)` becomes a
  compile error asking for a unit. Existing robot programs migrate
  (`docs/ROBOT.md`, planned change). `ms`, `seconds`, `minutes` and
  `hours` exist in `stdlib/units.py` (2026-11-21); `every` accepting a
  duration is the remaining compiler step.
- `on(selector, event, fn)` stays the web page's own event call; the
  robot's `on_tilt` / `on_tag` stay as named shortcuts.
- **Deterministic in the simulator**: a simulated clock, so a test or a
  grader runs a day of `at()` calls instantly and the same way every time.

## 3. Data modules

**Today:** `math`, `random` and the host module `robot` can be imported.

- **`json`**: `json.loads` / `json.dumps`, Python's own names and
  behaviour, so the code runs in CPython unchanged. A parsed value is
  whatever the JSON holds (dicts, lists, strings, numbers, booleans,
  `None`), which is exactly the "tags only where values vary" case of
  `docs/DYNAMISM.md`. Bad input raises `json.JSONDecodeError` (a
  `ValueError`, as in CPython).
- **Date and time**: the hour, the day, comparing dates, and the
  time-of-day value `at()` takes. Two candidates, open: a subset of
  Python's `datetime` (authentic, transfers to every Python a student meets
  later; leaning this way, by the "school maths and industry decide" rule)
  or a small `clock` host module (simpler). Either is backed by
  `wasi:clocks` (piece 5) and the board's clock.

## 4. Error handling

**Today:** no exceptions (a known gap). For an automation, network and JSON
failures are the normal case, so this comes before anything networked.

**Status: reviewed 2026-12-07** (`SUBSET_POLICY.md`): `raise` shipped;
`try` follows its groundwork. What `try` / `except` means is written down in
`docs/EXCEPTIONS.md`, which replaces the details below where they differ.

**Proposal: `try` / `except`**, a CPython-faithful subset, not a
result-value convention (which would teach a pattern students never see in
Python):

- First slice: `try` / `except ExceptionType [as e]` / `else` / `finally`,
  and `raise` of the built-in exceptions. No user-defined exception classes
  yet.
- The exceptions automations meet: `OSError` (and `ConnectionError`,
  `TimeoutError`) from the network, `json.JSONDecodeError` / `ValueError`,
  `KeyError` for a missing key, plus the ones the runtime already raises.
- **Lowering**: WebAssembly's native exceptions (`try_table` / `exnref`,
  part of Wasm 3.0) on the browser backend, as `docs/COMPUTE.md` sketches;
  on native and the Pico, compiler-generated error returns checked at each
  call, with no unwinder (PyMCU carries its runtime error code in a CPU
  register in the same spirit; credited in `NOTICE`).
- An uncaught exception in a callback prints its existing message, in kid
  words, and stops the program (`docs/EXCEPTIONS.md`, "An error in a
  callback").

## 5. Component glue and WASI 0.3

Per `HOST_INTERFACE.md`: `wit-bindgen` is adopted with the first 0.3
interface. **The spike is done (2026-11-21):** its C generator supports
component-model async under wasmtime 50 and jco. Student code stays
synchronous: an export whose call graph reaches an async import is
declared `async` and calls the import as a blocking call. The browser path
needs JSPI (open: which classroom browsers ship it). Then, in order:

1. **`wasi:clocks`** for date and time (the wall clock is a plain call;
   monotonic waits are async).
2. **A narrow, allow-listed outgoing HTTP client** (`http.get(url)`),
   aligned with PXC's `httpRequest` shape. A capability: `capabilities()`
   lists it together with the hosts it may reach, and a URL outside the
   list is refused before any request is made.
3. `wasi:cli/stdout` if a foreign host needs it.

## 6. Pico 2 W host modules

Written as Rust `hostmod` modules like `robot`, so one table defines each
function for every surface:

| Module | Calls | Browser stand-in |
|---|---|---|
| `wifi` | connect status only: **credentials are never in student code**; the teacher provisions them on the device | always connected |
| `http` | `http.get(url)` returning a small body, with a size cap and the same allow-list | the host's `fetch`, same allow-list |
| `display` | `display.text(row, text)`, `display.clear()`, for an e-ink or LCD text panel | drawn in the IDE |

The "both targets or neither" rule holds through the stand-ins. Open: HTTPS
on the board (TLS costs flash and RAM on an RP2350); the first slice may
talk plain HTTP to a classroom hub on the local network only.

## 7. A stable embedding API

**Today:** `harness::run` (fuel only) and `capabilities()`, used by
`p2w check` / `p2w run`, but not a stable library interface.

**Proposal:** one documented, versioned interface that the hub, the PXC
host and the CLI all call:

```text
compile(source, profile) -> Compiled { component, capabilities, diagnostics }
run(compiled, Limits { fuel, memory, wall_time }, host) -> Outcome
Outcome = finished(output) | trapped(code) | out_of_fuel | out_of_time | out_of_memory
```

- **Both kinds of limit, for different reasons.** Fuel (wasmtime's
  instruction budget) gives the same answer on every machine, which is why
  `harness.rs` chose it for grading. It does not measure **waiting**, and
  automations wait on the network, so wall time is added (wasmtime's epoch
  interruption), and memory (store limits). The harness's "why fuel and not
  a timeout" note gains its counterpart: fuel for computation, wall time
  for I/O.
- Diagnostics carry `ERROR_CODES.md` codes; capabilities come from
  `capabilities()`.
- Running stays behind the `run` feature, so the default build keeps its
  single runtime dependency.

## Order of work

| Step | Work | Why here |
|---|---|---|
| 0 | ~~The `wit-bindgen` async spike~~ done 2026-11-21 (`HOST_INTERFACE.md`) | gated piece 5 |
| 1 | Error handling (4) and `json` (3) | failures are normal for a hub |
| 2 | Events with durations (2) and `minutes` / `hours` in `units` | schedules |
| 3 | The embedding API with both limits (7) | what hosts call |
| 4 | `wasi:clocks`, then the HTTP client (5) | date and time, then data |
| 5 | Pico `wifi` / `http` / `display` (6) | the hub on the board |
| — | PXC mapping (1) | in parallel once `json` exists: the demonstrable milestone |

## How does this work? (for a student who asks)

| Question | The short answer | The real thing |
|---|---|---|
| Why does my program need `try`? | Networks drop and websites send broken replies. `try` says "attempt this"; `except` says "and if it goes wrong, do this instead", so the display shows "offline" instead of crashing. | exceptions |
| What is JSON? | A way of writing lists and labelled values as text, so one computer can send data another can read. `json.loads` turns the text back into lists and dicts. | JSON, parsing |
| Why can't my program fetch any website it likes? | It can only reach the addresses it was given, and the IDE shows that list, so you, your teacher and the computer all know what it can touch. | capabilities, allow-lists |
| Why isn't the Wi-Fi password in my code? | Code gets shared and copied; a password in it would go everywhere it does. The teacher sets it up on the device once. | secrets management |
| Why is `every(10, ...)` an error? | 10 what? Seconds, minutes, milliseconds? Saying `minutes(10)` makes it clear to the computer and to anyone reading your code. | units |
| What stops a stuck program running forever? | Two timers: one counts the steps the program takes (the same on every computer), one counts real time spent waiting for the network. Run out of either and it stops. | fuel, wall-time limits |

## Open questions

1. Date and time: a `datetime` subset or a `clock` module?
2. HTTPS on the Pico, or plain HTTP to a local hub first?
3. The `activity` module's exact names for PXC's scoped fields.
4. Which `except` forms the first slice needs (is `finally` worth it
   before user-defined exceptions?).
5. Does the embedding API ship as a separate crate, or as a module of this
   one behind `run`?
