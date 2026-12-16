# Host interface: adopt the standard, justify the bespoke

A decision record for the `env.*` / `acorn:component/host` imports. Companion
to `SUBSET_POLICY.md` (what may enter the language) — this is about what a
program may *reach*.

## The default

> **Use the standard WASI interface. Bespoke needs a stated reason, in writing,
> per capability.**

The burden of proof is on inventing, not on adopting. Reasons, in order of how
much they matter here:

- **Maintenance is the scarce resource.** One person across several projects
  cannot also maintain an interface definition, its host implementations, and
  its tooling. A standard is a thing someone else maintains.
- **Tooling comes free.** `wit-bindgen` generates the glue; `wasmtime` runs
  WASI components with **no custom host at all** — which is precisely what the
  fuel-metered agentic runner wants. Every bespoke import is a host we write
  again in every environment.
- **Recruitment.** A grad student already knows WASI. Nobody knows
  `acorn:component/host` but us, and the cost of teaching it lands on the one
  person who has least time ([`PRIOR-ART-TYPES.md`](PRIOR-ART-TYPES.md) is the
  package they read; this should not add vocabulary to it).
- **It ages better.** Bespoke interfaces rot quietly; standards get
  implementations we did not write.

## Two reasons that do justify bespoke

**1. No standard exists.** There is no `wasi:stage`, no `wasi:lesson-field`, no
`wasi:water-sample`. `get_field`, `set_field`, `seed`, `on_frame`,
`set_position` and the DOM capabilities have no WASI equivalent, so this is not
"not invented here" — it is the absence of an alternative. The obligation that
remains is to **shape them as proper WIT interfaces** (which `component.rs`
already does) so they are legible, replaceable, and could be standardised later
rather than being ad-hoc function names forever.

**2. A specific semantic mismatch**, written down, not assumed. Note that this
bar is *harder to clear than it looks* — see `wasi:random` below, where the
mismatch I asserted turned out not to exist.

Width — preferring `get_field("ph")` over `wasi:filesystem` — is an argument for
choosing the **narrowest capability available**, including among standard ones.
It is not an argument for inventing. A narrow capability is both safer and more
teachable, and it keeps `capabilities()` (see `lib.rs`) worth reading: a
manifest line saying `wasi:filesystem/types` tells a teacher nothing about what
a program does.

## Corrections — two things asserted here that were false

**"WASI would put clocks, random, filesystem and stdio in the import list."**
False, and it described Preview 1. **Preview 2 is capability-based**: a
component *"starts with no ambient authority"*, no global namespaces at runtime,
no global functions at link time, unforgeable handles. Nothing is imported that
the world does not declare.

**"`wasi:random` is cryptographically secure and non-deterministic by design."**
False. `wasi:random/insecure` explicitly states it is *not* cryptographically
secure and requires no unpredictability; `insecure-seed` says its value *"may
even be entirely deterministic."*

## Capability by capability

### `wasi:cli/stdout` — reopened; the blocker is our shim generation, not WASI

Today: `p2w-putc: func(byte: s32)` plus a hand-written three-line C shim.
WASI: `get-stdout: func() -> output-stream`, where `output-stream` is a
**resource** from `wasi:io/streams`. That means a resource handle with a
lifetime, writing through a method, buffering (`list<u8>` versus our
byte-at-a-time `p2w_putc`), and `wasi:io/streams` + `wasi:io/error` in every
world.

**That cost is real but it is mostly an artifact of `component.rs` generating
the C shim BY HAND.** `wit-bindgen` exists to emit exactly that glue. So the
honest question is not "is WASI too expensive" but **"should the component
chain generate its shims with `wit-bindgen` instead of by hand?"** — and if the
answer is yes, most of the objection evaporates.

Two things that remain true regardless, and should be tested rather than
assumed: the world **does** get bigger, which costs something in a manifest
whose value is being short and specific; and **buffering changes when output
appears** — not hypothetical, since block-buffered stdout made every native
trap look silent in `tests/backend_diff.rs` and faked a whole run of results.

**Status: open.** Not "keep bespoke". The next step is to cost `wit-bindgen`
in the component chain, because that decides this and several others at once.

### `wasi:random` — reopened, and the case for bespoke is weaker than claimed

What we need is a **seeded, per-attempt, assessment-controlled** value so
grading reproduces and `BACKEND_DIVERGENCE.md` has something stable to compare.

`wasi:random/insecure-seed` returns a 128-bit value and permits full
determinism, so the "WASI can't do deterministic" objection is dead. What it
does not offer is any way for the *assessment layer* to choose the value for a
given attempt — its stated purpose is one-shot hash-map DoS protection, and
using it as an attempt seed would be borrowing an interface for something it
does not mean.

**That is a real but narrow objection**, and worth revisiting: a bespoke
`seed` whose WIT shape mirrors `insecure-seed` costs nothing extra and keeps
the door open.

### `wasi:clocks` — adopt it if time is ever needed

Right width, standard, nothing to invent. Determinism is handled by **not
granting it in graded contexts**, which is the capability model working rather
than something to route around. Nothing needs it yet.

### `wasi:filesystem` — not for student code

Wrong width for the task: descriptors, preopens and streams where a lesson
wants "the water-sample reading". `get_field`/`set_field` matches the task and
grants less. A headless tool is a different question — and a headless tool is
not the sandbox.

This is also the answer to "should the file capability be backed by a
database (Postgres) instead of a real filesystem?" — it shouldn't be backed
by either, directly. `open`/`readline`/`read`/`write`/`close` is the same
width as `get_field`: one bespoke capability, same shape on both the browser
(host import) and native (host-provided `extern "C"` function, same
signature on the board's eventual flash-backed store) targets. Per-filename
capability checking (which names a program may open, and in which mode)
lives entirely on the host side of this boundary, never in the compiler's
own `capabilities()` manifest — same reason `get_field`'s key set isn't in
there either. What backs a given name (a real file, a browser OPFS entry, a
database row, a flash page) is the host's decision per deployment, invisible
to the compiled program.

### `read_temperature` — bespoke, one float, revisit with the second sensor

A lesson wants one number in degrees. It crosses as a single `f64` import on the
browser and an `extern "C"` function on the board, and `capabilities()` lists it
by a name a teacher can read. Any WASI sensor work needs checking before a second
sensor arrives: that is when a shared shape starts to pay for itself, and one
function is cheap to move. Only a board measures; every other host answers
`SIMULATED_TEMPERATURE_C`, so programs behave the same everywhere.

### The `robot` host module — bespoke, one table for every host

`import robot` (`docs/ROBOT.md`) is a host module: its functions are provided by
whichever host runs the program. One table, `src/hostmod.rs`, defines each
function once, and every surface derives from it: the WASM import, the native
symbol (`p2w_robot_<name>`), the debugger's answer, and the stand-in value every
host without hardware returns, so all hosts print the same thing for the same
program. Values cross as scalars (`i32` for ints and bools, `f64` for floats),
per Rule 1 below. The scalar functions are `robot`'s own (`_distance_mm`,
`_tilt_deg`, `_tilt_code`, `_tag_code`); `stdlib/robot.py` wraps them in what a
program reads: a distance, an angle, a `Tilt` or a `Tag` (2026-12-10; before,
the table also carried int states such as `robot.FLIPPED` and float
thresholds such as `robot.FLIPPED_DEG`).

A subscription (`robot.on_tilt(handler)`) takes a `Handler` parameter: the
name of a no-argument function, crossing as its dispatch id, the same id
`every` hands over. The host calls `__dispatch(id)` (WASM) or `p2w_dispatch(id)`
(native) when the event happens. No closure or function reference ever crosses
the boundary.

No standard covers motors, a tilt reading or an IR tag, so this is bespoke for
the same reason as the domain capabilities below.

### Float text — bespoke, five pure functions

`fmt_f64(f64) -> string`, `is_f64(string) -> i32` and
`parse_f64(string) -> f64`, imported from the module **`p2w:float`** (WASM-GC
backend only; the native runtime formats and parses for itself). Two more
are imported only by a program that uses them: `fmt_float(f64, kind: i32,
prec: i32) -> string` for a float format (`kind` is the type's character
code: `f F e E g G %`, or `n` for a precision with no type) and
`round_f64(f64, i32) -> f64` for `round(x, n)`. Both work from the float's
exact value, as CPython does (`rust_p2w::py_format_float` /
`py_round_float`, from `src/decimal.rs`), and
`round_f64` answers an infinity when the rounded value is too large for a
float, which the guest raises as OverflowError. They are
not capabilities, since they reach nothing outside the program, so they do
not import from `env` and do not appear in `capabilities()`; the
`wasm:js-string` builtins sit outside `env` for the same reason. They exist
because the
guest has no correctly rounded float formatter or parser, and a hand-rolled
one drifts (`float("0.3")` was `0.30000000000000004`). Every host answers
with `rust_p2w::py_float_repr` / `py_parse_float`, so the text is CPython's
exactly and the same everywhere.

"Not a number" is a separate yes/no call rather than a special value of
the result, for two reasons: every f64 is a possible parse
(`float("nan")`), and a NaN bit pattern used as a signal does not survive a
JavaScript host, which may canonicalize NaNs.

### Domain capabilities — bespoke by necessity

`seed`, `set_field`/`get_field`, `report`, `evidence`, `on_frame`, the DOM and
stage capabilities, and the file capability
(`open`/`readline`/`read`/`write`/`close`). No standard exists. Keep them
shaped as WIT interfaces.

## Why the component chain targets `wasm32-unknown-unknown`

To keep each component's world **exactly** the capabilities its def group uses,
which is what `component.rs` generates. This is a statement about world size,
not about WASI being unsafe. It is worth re-testing if the chain moves to
`wit-bindgen`.

## `wit-bindgen` in the component chain — costed

**Finding: it replaces about a third of the shim, cannot touch the rest, and is
worth adopting *with* the first resource-bearing interface rather than before
it.**

`shim_c` in `component.rs` is 226 lines of a 1402-line file. What it does, and
who could generate it:

| part | `wit-bindgen`? |
|---|---|
| `cabi_realloc` bump allocator | **yes** |
| `import_module`/`import_name` declarations and wrappers | **yes** |
| `mk_list_of_*`: canonical `(ptr,len)` → **p2w list** | **no** |
| p2w list → canonical `(ptr,len)` result | **no** |
| export wrappers honouring the **borrow mask** (release discipline) | **no** |

The three it cannot do are not an oversight — **`wit-bindgen` knows the
canonical ABI and knows nothing about p2w's value model**: tagged `Value`s that
are i32 offsets into an arena, reference counted, with borrowed parameters the
caller still owns. Marshalling between that and canonical types is ours by
construction, and it is the part that is actually hard. So adopting
`wit-bindgen` removes the boilerplate and leaves the interesting half.

**The real finding is about sequencing, not savings.** The current world is flat
functions over scalars, strings and lists, with **no resources** — which is
exactly why hand-writing the shim is tractable at all. `wasi:cli/stdout`
introduces a `resource` (`output-stream`), and resource glue is the genuinely
hard part of the canonical ABI: handle tables, ownership, `[method]` lowering.
That is where hand-writing stops being reasonable.

⇒ **`wit-bindgen` is not a debt to pay down now. It is the enabler for the first
standard interface that carries a resource, and should be adopted together with
it.** Adopting it speculatively buys deleted boilerplate and adds a build-tool
dependency to a chain that today needs only clang, wasm-ld and wasm-tools.

Tooling notes: `bytecodealliance/wit-bindgen` is **Apache-2.0**, actively
developed (pushed the same day this was written), and ships a maintained **`c`**
generator alongside rust/cpp/csharp/go/moonbit. It is **not currently
installed** here — `wasm-tools` is.

## WASI 0.3 (P3) for new standard interfaces — decided 2026-11-21

New standard interfaces target **WASI 0.3**, not 0.2. Driven by the
automation work (`docs/DYNAMISM.md`, the hub list): an HTTP GET for a JSON
summary, clocks, timers, all of which are "wait for a result".

- **Why 0.3:** released 2026-06-11 and declared stable. It rebases WASI on
  the component model's **native async** (`future<T>`, `stream<T>`,
  `async func`) and removes the whole `wasi:io` package. Waiting on the
  network is exactly what it is built for, and it is the standard form of
  the "waiting for results" question `docs/COMPUTE.md` worked out by hand.
  Wasmtime ships it on by default from 46 (this crate uses 50.0.1); jco
  supports it in the browser. Adopting 0.2 now would mean migrating later.
- **What it changes above:** the `wasi:io` resources that made
  `wasi:cli/stdout` expensive are gone, replaced by built-in streams and
  futures. That glue is async, which is *harder* to hand-write than
  resources, so the sequencing finding moves: **`wit-bindgen` is adopted
  together with the first 0.3 interface**, whichever it is.
- **Verified 2026-11-21 (spike, below):** `wit-bindgen`'s C generator
  supports component-model async at the level 0.3 needs, and p2w's
  synchronous code fits it without any change to how programs are compiled.

### The `wit-bindgen` async spike (2026-11-21)

`wit-bindgen-cli` 0.63.0 (`c` generator), clang/wasm-ld with `-nostdlib`
as `tools/componentize.sh` builds, `wasm-tools` 1.251. The world imports
`get: async func(url: string) -> result<string, u32>` (shaped like
`http.get`) and `body: async func() -> stream<u8>` (as `wasi:http` 0.3
delivers a body). The host functions really wait (a timer standing in for
the network). Each export was run under **wasmtime 50.0.1** (the crate's
version, `func_wrap_concurrent`) and **jco 1.42.0** on Node 24. Rerun it
with `bash tools/spikes/wit_async/run.sh`:

| Guest shape | wasmtime 50 | jco 1.42 |
|---|---|---|
| sync export → import lowered sync (`--sync`) | trap: *cannot block a synchronous task before returning* | error: *non async exports cannot synchronously call async functions* |
| sync export → async import + `waitable_set_wait` | same trap | same trap |
| **`async` export → import lowered sync**, straight-line C | **OK**, 153 ms | **OK**, 171 ms |
| `async` export → async import + `waitable_set_wait` | OK, 172 ms | OK, 173 ms |
| `async` export, callback ABI, async import then a `stream<u8>` read in 64-byte chunks | OK, all bytes | OK, all bytes |

What follows from it:

- **The rule is the component model's, not a tool's:** only a task whose
  export is declared `async` may block. Both hosts enforce it.
- **So p2w keeps its synchronous programs.** The shape that works
  everywhere is: the export is `async`, and the body is ordinary
  straight-line code calling the import lowered **sync**, whose generated C
  signature (`bool get(string *url, string *ret, uint32_t *err)`) is the
  same kind `shim_c` writes today. No continuation-passing transform, no
  state machine in the compiler.
- **What the compiler has to decide is which exports are `async`:**
  exactly those whose call graph reaches an async import. That is the
  reachability `capabilities()` already computes, so it is a flag on an
  analysis that exists.
- **The callback ABI** (several requests in flight, streams) works from C
  too, but needs a hand-held state machine. It is the later concurrency
  question (`docs/COMPUTE.md`), not something the first interface needs.
- **The generated C needs a small libc**: `<stdlib.h>` and `<string.h>`
  for `malloc`, `realloc`, `free`, `abort`, `strlen` and `memcpy`. The
  chain is `-nostdlib`, so `p2w-rt` supplies them (or the shim does). The
  generated `cabi_realloc` is weak, so the shim's own still wins.
- **The browser path depends on JSPI.** jco implements async with
  `WebAssembly.Suspending`: Node 22.13 fails (pre-standard API), Node 24
  runs it. Browser support (checked 2026-11-21): Chrome/Edge 137+ (May
  2025); Firefox 153 (July 2026, Mozilla bug 2044809 "Ship WebAssembly
  JS-Promise-Integration"); Safari 27 (Apple's Safari 27 release notes:
  "Added support for WebAssembly JavaScript Promise Integration"). iPadOS
  27 Safari is inferred from MDN's mirroring, not tested: **run the spike
  on a real iPad before relying on it.** Safari 26.x has no JSPI, so a
  school iPad held at iPadOS 26 cannot run a program that reaches an async
  import. The IDE detects `'Suspending' in WebAssembly` and, without it,
  refuses such programs with a message saying why; synchronous programs
  are unaffected.
- **A trap poisons a jco instance** (*cannot enter component instance*
  afterwards): a host re-instantiates after `trapped`, which the embedding
  API's `Outcome` (`docs/AUTOMATION.md` piece 7) should state.
- Not tested: real `wasi:clocks` / `wasi:http` 0.3 WIT (no 0.3 WIT package
  was on this machine), stackful lifting (the C generator emits the callback
  form only), cancellation.
- **Order:** `wasi:clocks` (the wall clock is a plain call; monotonic waits
  are async), then a **narrow, allow-listed outgoing `wasi:http` client**
  (a capability `capabilities()` lists, with the hosts it may reach), then
  stdout if a foreign host needs it.
- **The expiry this document predicted has arrived:** "the first time a
  component has to run somewhere we do not control" is the PXC demo server
  and the automation hub. That is the forcing reason the summary below
  waited for.
- **Failures cross as `result<T, error-code>`, never as an exception.** The
  component model traps on a Wasm exception that reaches a component's edge.
  `docs/EXCEPTIONS.md`, "Errors from the host", maps each code to the Python
  error a program can catch.
- **The Pico has no WASI.** Its host modules (Wi-Fi, HTTP GET, display)
  are bespoke `hostmod` modules with the same WIT shapes, so a program
  means the same thing on both targets.

## Where that leaves each capability

- **Domain caps** (`seed`, `get_field`, `report`, `on_frame`, DOM/stage,
  `open`/`read`/`write`, the `robot` module) — bespoke, because no standard
  exists. Keep them
  WIT-shaped. Unaffected by any of the above.
- **`wasi:clocks`** — flat functions, **no resources**, so it needs no
  `wit-bindgen` and no new machinery. **If time is ever wanted, this is the
  cheap standard to adopt, and it should be the first one.**
- **`wasi:cli/stdout`** — costs `wit-bindgen` plus the remaining bespoke
  marshalling. Real, bounded, and with no forcing reason today. The trigger
  stays: components needing to run in a host we do not write.

## The honest summary

We are not defending "we prefer our own" — we are defending "no standard exists
for most of what we grant, and the one that does costs a binding generator we
have no other reason to add yet." That is a position with an expiry date on it,
and the expiry is the first time a component has to run somewhere we do not
control.

## Marshalling: the memory decisions an interface author needs

Written for anyone putting a WIT boundary in front of p2w (the Godot embed is
the first consumer). The two backends made DIFFERENT zero-copy bets, and a
fast interface leans on the right one; all of this is measured, not assumed
(`docs/REPRESENTATION_REWORK.md`, MEMORY_MANAGEMENT.md).

**Rule 1 — scalars are free everywhere; design hot APIs scalar-first.** A
per-frame call is `set_position(i32, i32)`, never a record and never a
string. This has been the house rule since the first marshalling
measurements, and it is why the stage APIs look the way they do.

**Rule 2 — know which lane you are on.**

- **WASM-GC lane (browser IDE): reference sharing.** p2w strings ARE JS
  strings (`wasm:js-string` builtins), so a string crosses to a JS host by
  reference — zero copy in both directions. This lane exists only where the
  engine provides the builtins (browsers); it is NOT the lane an embedded
  host sees.
- **Linear-memory lane (native, component/jco, and a Godot embed): view
  sharing.** The runtime's packed arrays — `list[int]` / `list[float]`
  annotate to `T_IARRAY`/`T_FARRAY`, raw unboxed scalars contiguous in linear
  memory — are the bulk-data currency. The fast path is a `(ptr, len)` pair
  against the exported memory, which the host wraps as a view
  (`PackedInt32Array`/`PackedFloat64Array` on Godot's side, TypedArray in
  JS): zero copy, and exactly Pyodide's numpy trick. **The canonical ABI
  COPIES `list<T>` at every call** — so a WIT `list<f64>` in a per-frame
  signature is a per-frame memcpy. Use WIT records/lists for cold calls and
  configuration; use view-shaped accessors for anything hot.

**Rule 3 — views have two invalidation hazards, both by design.**
`memory.grow` moves the buffer (any held view dies — re-fetch the pointer
after any call that may allocate), and the arena's reset-per-run frees
everything (never hold a view across runs). A host that re-derives its views
each frame from a fresh `(ptr, len)` is immune to both and still pays no
copy.

**Rule 4 — strings and dicts across an embedded boundary are COPIES; budget
them as such.** The GC lane's string zero-copy does not exist off-browser.
Keep strings out of per-frame paths (Rule 1); pass enums/ids as ints and
resolve to names host-side.

**Rule 5 — everything the program can reach is still the import list.**
A Godot embed grants capabilities the same way every other host does: the
module's imports are the manifest (`capabilities()`), and the WIT world for
the embed should be shaped so that stays true — no ambient authority arrives
through the engine side door.

