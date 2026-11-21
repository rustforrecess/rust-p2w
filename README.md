# rust-p2w

A teaching subset of **Python that compiles ahead-of-time to native code with
no garbage collector** — Rust-class memory management (Perceus-style reference
counting + reuse, type-driven monomorphization, escape analysis) for a
kid-friendly language, targeting a **$7 microcontroller** (Raspberry Pi Pico 2 W /
RP2350) as well as the browser.

One front-end (lexer → parser → spanned AST) drives two **compiled** backends:

- **Browser:** AST → WAT / **WASM-GC** (~26 KB `.wasm`, ~9 KB gzipped per program).
- **Native (Pico):** AST → textual **LLVM IR** → `clang`/`lld`, with a small
  `no_std` runtime (`p2w-rt`). We compile — we don't ship an interpreter.

The headline, shipped and measured — the **Perceus drop-reuse tier**: values are
released at their last mention, and a death right before a matching allocation
becomes an **in-place update** ("functional but in-place", FBIP), always guarded
by a runtime `rc == 1` check so aliased data keeps copy semantics:

```python
a = [1, 2, 3]                  # a 3-stage pipeline runs in ONE buffer:
b = [x + 1 for x in a]         # b is built inside a's dying buffer
c = [y * 2 for y in b]         # c inside b's — 10 allocs naive → 3
```

| program shape | naive RC | reuse tier |
|---|---|---|
| 3-stage comprehension pipeline | 10 allocs | **3** |
| 3× list reassignment | 6 | **2** |
| 8× string-append loop | 17 | **4** (in-place growth + interned literals) |

Plus a **Component-Model proof**: the same compiled Python builds as a
linear-memory WASM **component** (no WASM-GC) that runs correct and leak-free
in a real component host (`tools/wasm_poc.sh`) — the guest shape a
sandboxed-activity standard (PXC) needs.

## Status

The native value model is **complete** — typed code lowers to register/buffer code
with no boxing and no refcount traffic:

- typed scalars `: int`/`: float` — native `add`/`mul`/`fdiv`/`icmp`/`fcmp`, int↔
  float promotion, params/returns/locals, `for` and `while` loops
- packed `list[int]`/`list[float]` — flat i32/f64 buffers, bounds-checked
- list & dict comprehensions (dynamic or packed, `if` filters, `range` sources)
- **the drop-reuse tier**: last-mention liveness + precise drops
  (`src/reuse.rs`), dying-source map reuse, literal-reassignment reuse,
  `x = x + e` in-place growth (2× slack, amortized), per-site interned
  literals, slice-steal (`s = s[1:]` peel loops compact in place), and reuse
  across `if`/`else` join points; full-`i32` ints (no silent truncation)
- **type inference (no annotations needed)**: typed-call comprehension
  elements steal dying buffers, and unannotated scalars (`x = 5`, `t = t + i`)
  get raw i32/f64 slots via a demote-on-conflict join — type churn
  (`x = 1` then `x = "hi"`) keeps the dynamic path, output CPython-identical
- precise, validated RC (transfer-ownership insertion, borrow-on-read, borrowed
  params for read-only Boxed/array params)
- the broader subset too — slices, f-strings (incl. format specs), default +
  keyword arguments, `input()`, `lambda`, **classes** (v1: attrs, methods,
  single inheritance, `super()`, `__repr__`/`__str__`, operator dunders,
  class variables, and class-name access like `Counter.limit` — compile-time
  switch dispatch, no vtables), **sets** (set theory + methods, sorted
  display) and **real immutable tuples** (so sets reject mutable members, like
  CPython) — consistent across the WASM, native, and step-debugger paths (the
  debugger steps *into* constructors, methods, and dunders)

Unannotated code stays a dynamic tagged-`i32` path — the typed paths are opt-in.

**Validated without hardware, three ways.** Because values are i32 arena
*offsets* (not machine pointers), the emitted IR + runtime compile with `clang`
and run on the host. `tools/native_run.sh` is a mechanical oracle: real LLVM,
stdout diffed against CPython, `p2w_live() == 0` asserted at exit — **195 cases
green**, including adversaries that attack each reuse guard.
`tools/reuse_bench.sh` measures allocs/peak so wins are numbers, not claims.
`tools/fuzz_native.sh` differential-fuzzes generated programs against CPython
(dependency-free, seeded, reuse-shape-weighted incl. slices — 200 seeds green).

**Compiles to the board's CPU.** That same IR cross-compiles to **Cortex-M33**
(`clang --target=thumbv8m.main-none-eabi`), the runtime builds for the target, and
they link into a complete ~8–9 KB Cortex-M33 ELF — `tools/pico_build.sh`, no board
needed (a typed `n * n` becomes a single `mul r0, r0, r0`). On-device flash/run
(`.uf2` + bootrom block) + the temperature sensor is the next, hardware-gated step.

## Quick start

```sh
cargo test                          # front-end + both emitters (lib + integration)
cargo run --example demo            # compile a sample program to WAT
bash tools/native_run.sh            # the host run-oracle (needs clang); GATE_LEAKS=1
bash tools/pico_build.sh            # cross-compile+link to a Cortex-M33 ELF (clang/lld)
(cd runtime && cargo test)          # the native runtime (p2w-rt)
```

## Layout

**A third of this crate is not a compiler**, and the name does not say so.
Roughly **20k lines compile Python** and roughly **12k are analysis built on
the same AST**. The organising principle is not "Python to WASM" — it is
**"shares the AST"**: every analysis below breaks if the AST changes, which is
why they live together rather than in five crates version-locked to one moving
definition.

| | what it is |
|---|---|
| **compiles** | `lexer` `parser` `ast` `hoist` `codegen` (WASM) `llvm` (native) `component` `emit` `reuse` `floatfmt` `messages` (every diagnostic, keyed, one table for all three surfaces) |
| **analyses the AST** | `debug` (interpreter + stepper), `lint` (+ fix ladders), `roles` (variable roles for assessment), `blockly` (blocks ⇄ code), `evidence` (concepts), `builtins` |
| **hosts** | `hostmod` (host modules such as `robot`: one table for every surface), `sim` (the deterministic robot arena: physics, arbiter, timers, subscriptions) |
| **analyses the OUTPUT** | `harness` (runs a program under a fuel budget), `capabilities()` — these need no AST, and are the parts with the weakest claim to being here |

- `src/` — as above.
- `runtime/` — `p2w-rt`, the `no_std` native runtime (value rep, arena, RC,
  strings/lists/dicts/packed-arrays).
- `tools/native_run.sh` — the host correctness + alloc-count oracle.
- `examples/` — `demo` (→ WAT), `emit_ll` (→ LLVM IR, drives the oracle).

## Docs

- `docs/PYTHON_COMPAT.md` — the supported Python subset and where it differs from
  CPython (sets, integers, cycles, current gaps).
- `docs/COMPILER_FRONTIER.md` — the pitch + scoped open tasks for a PL/compilers
  contributor (each with an interface and an executable acceptance gate).
- `docs/REUSE_PLAN.md` — the Perceus staging, invariants, and the three
  acceptance nets (oracle / bench / fuzzer).
- `docs/INTERACTIVE_WEB.md` / `docs/RICH_OUTPUT.md` — the browser capability
  palette (DOM/SVG/audio/timers) and the `emit_html`/`show()` rich-output
  channel.
- `VALUE_MODEL.md` — the boxed↔unboxed representation contract.
- `MEMORY_MANAGEMENT.md` — the memory model and the PL research it draws on.
- `PICO_BACKEND.md` — native backend design and status.
- `docs/CLASS_LAYOUT.md` — fixed attribute sets (built) and the path to
  fixed layouts, unboxed fields and method tables.
- `docs/TS2PY.md` — proposal: deterministic TypeScript-subset to Python
  conversion, checked by running both; exceptions and async left open.
- `ERROR_CODES.md` — generated: every diagnostic code with its stable number
  and how it relates to CPython (from `src/codes.rs`).
- `docs/AUTOMATION.md` — proposal: programs that react to data and time;
  PXC's sandbox API, one event model, `json` and dates, `try`/`except`,
  WASI 0.3, Pico networking and display, a stable embedding API.
- `docs/DYNAMISM.md` — proposal: dynamism at no speed cost; specialization
  (overloads the compiler writes), blue code via the interpreter or sequent,
  closed-world resolution, tags only where values vary.
- `docs/STAGE3D.md` — proposal: one 3D stage for scenes, robots, blocks and
  phone AR; REP 103 frame in mm, turtle verbs, grid/smooth rotation, a glTF
  subset, scalar-first host commands.
- `docs/SHELVES.md` — proposal: the compiler places proven-local values in
  per-call regions ("shelves") freed in one store, heap as the fallback;
  IDE shows where values live; opt-in strict level for the Pico.
- `docs/LOCALIZATION.md` — proposal: where the robot is; base-plus-offset
  coordinates, ROS conventions, sources and sensor fusion, phones as sensors.
- `docs/COMPUTE.md` — proposal: heterogeneous compute (CPU, GPU, NPU) through
  `compute.map` and a device-neutral graph; WebNN status as of 2026-11.
- `docs/UNITS.md` — proposal: units as casts (`inches(12)`, `feet(d)`) and
  angle-valued robot states.
- `docs/ROBOT.md` — the `robot` module: callbacks not loops, the API, the
  arbiter, and what each host (simulator, board) does.
- `HOST_INTERFACE.md` — what crosses the host boundary, and when to adopt WASI
  instead of a bespoke import.

## License

MIT (see `LICENSE`). This is a Rust reimplementation of the MIT-licensed **p2w**
Python-subset compiler; attribution is in `NOTICE`.
