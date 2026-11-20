# Shelves: where values live, chosen by the compiler — proposal

**Status: PROPOSAL, not built (2026-11-19).** Nothing here is implemented.
It depends on escape analysis, which doesn't exist yet (see § Order of
work). Design ideas are credited in § Where the ideas come from; no code
from any of those projects was read or used.

This is the concrete design for tier 2 ("RAII via escape analysis") of the
tiered strategy in `MEMORY_MANAGEMENT.md`.

## The proposal in one paragraph

Every function call (and, where it pays, every loop iteration) gets a
**shelf**: memory where new values go on the end and are never moved, and
which is cleared **all at once** when the call returns. The compiler puts a
value on a shelf whenever it can prove that nothing refers to the value
after the shelf is cleared; everything else goes on the heap with reference
counting, as today. **No program is rejected and no output changes**: the
same Python runs, faster and with less memory wherever the proof goes
through. The IDE can show where each value lives, and an opt-in strict level
(for the Pico) turns "fell back to the heap" into an error.

## The bookshelf picture

| Bookshelf | Memory |
|---|---|
| Each function call gets its own shelf | a region, made at call entry |
| New books go on the end; nothing is shuffled | bump allocation; a value's address never changes |
| Leaving the room clears the whole shelf at once | one store frees everything, however much there is |
| The book at the end can keep getting thicker | the one growable value on a shelf, growing in place |
| A note saying "red book, shelf 3, slot 5" | a reference |
| Several notes can point at the same book | Python's sharing, unchanged |
| **No note may outlive its shelf** | the one rule the compiler checks |
| Returning a book = building it on the caller's shelf | the caller's region is passed down; nothing is copied |

The picture is also the lesson: students meet "where does memory come from"
on their own programs, before they meet the word "heap".

## Three layers

### 1. Automatic, for everyone

The compiler decides per allocation site:

- **Shelf** when every reference to the value provably dies before the shelf
  is cleared: scratch lists inside a function, temporaries in a loop body,
  values built and returned to a caller that keeps them local.
- **Heap** (reference counting, as today) when a reference may escape: stored
  in a global, appended to a longer-lived list, captured somewhere that
  outlives the call, or part of a possible cycle.

Semantics are untouched by construction: the choice only changes *when*
memory is reclaimed, never what a program prints. That keeps the subset
invariant (every p2w program is valid Python, behaving as CPython does).

Details the design has to get right:

- **One growable value per shelf.** Only the value at the end can grow in
  place. A function growing two lists at once puts the second on another
  shelf (the compiler decides how many shelves a call needs) or on the heap.
- **Long-lived shelves can hold dead values.** A value placed on the shelf
  of a function that runs for a long time stays until that call returns,
  even if it died early (the known weakness of pure region allocation, below).
  The compiler should prefer the innermost shelf that is safe (a loop
  iteration's, not the function's), and a value that would sit dead on a
  long-lived shelf goes to the heap instead, where reference counting frees
  it promptly.
- **Whole-program analysis is available.** p2w always compiles a whole
  program, so the escape analysis sees every place a reference can go.

### 2. Glass box, in the IDE

The decisions are shown, never hidden, as hints rather than errors:

- "`scratch` lives on `update()`'s shelf, cleared when `update()` returns."
- "`enemy` goes on the heap: it's stored in `entities`, which outlives
  `spawn()`."

Go does the same for professionals: its compiler places values on the stack
or the heap by escape analysis, and `go build -gcflags=-m` prints why. Ours
is that, in kid words, next to the code.

### 3. Strict level, opt-in, for the Pico

The same analysis, with the heap fallback turned into an error, in the
bookshelf words: "your note `target` points at a book on `update()`'s shelf,
which is cleared when `update()` ends." A program that passes:

- uses no reference counting and no free list at all;
- has predictable memory and never fragments;
- never pauses a control loop to free things;
- for programs without unbounded growth, could get a worst-case memory
  figure from the compiler, a real embedded-systems lesson.

A level in the "levels = profiles" sense: chosen per project or per target,
never the default for beginners, who share objects freely (the same player
in `entities` and on `team`) long before they can act on an escape error.

## Inline nested data (a first step that needs no new analysis)

Independent of shelves: a list of slots-only objects whose fields are all
floats or ints (`list[Pose]`, from `docs/LOCALIZATION.md`) can be stored as
**one contiguous block** of fields, with no allocation per object, the way
`list[int]` is already a packed array. Students still write a list of
objects. The object layout work (`docs/CLASS_LAYOUT.md`: slots and float
fields) already fixes each such object's shape at compile time, so this is
the next step of that work, not of this proposal. It is listed here because
it is the same idea (keep nested data inline, without pointers) and because
it can ship first.

## What it does to the native runtime

A bump allocator is a pointer that only moves up and is reset at scope exit:
less `unsafe` code than the first-fit free list, and a simpler target for
the Kani proofs already in CI (monotonic within a scope, everything below
the reset point dead after it). It also sidesteps two problems recorded in
the memory-management notes: the fixed-size arena and the unchecked failed
allocation. The heap and reference counting stay for everything that
escapes.

On the WASM backend values are WasmGC objects collected by the engine;
shelves there would mean placing proven-local aggregates in linear memory
instead, a separate question measured separately (the linear-vs-GC
measurements found GC winning on allocation-heavy code).

## Shelves and parallelism

Flat values are what make message passing cheap: a value on a shelf, or
stored inline, is one contiguous pointer-free block, so sending it to
another worker, the Pico's other core or another device is one `memcpy`
or buffer transfer. `docs/COMPUTE.md` § Parallelism (for review) builds on
that, including child shelves merged at a join and monotonic shared shelves.

## Order of work

| Step | Work | Needs |
|---|---|---|
| 1 | `list[Pose]` stored inline: one block of fields | class layout (done) |
| 2 | Escape analysis: for each allocation site, may a reference outlive this call / iteration? Datalog-shaped, so its results are checkable by sequent | nothing new |
| 3 | Shelves on native for proven-local values, measured against reference counting on the existing benchmarks | step 2 |
| 4 | The IDE hint ("lives on `update()`'s shelf") | step 2 |
| 5 | The strict Pico level, with bookshelf error messages in `messages.rs` / `kid_messages.rs` | steps 2–3 |

Each step is useful alone; stopping after any of them leaves a working
compiler.

## Where the ideas come from

Region-based memory management is decades-old published work; this proposal
re-expresses it for p2w. Credited for ideas only (also in `NOTICE`):

- **Region inference**: Tofte and Talpin, "Implementation of the typed
  call-by-value λ-calculus using a stack of regions" (POPL 1994) and
  "Region-based memory management" (Information and Computation, 1997); the
  ML Kit compiler, which inferred regions for Standard ML.
- **Regions plus a collector**: Hallenberg, Elsman and Tofte, "Combining
  region inference and garbage collection" (PLDI 2002), the lesson that pure
  regions can hold dead values and need a fallback. Ours is reference
  counting.
- **Explicit regions with safety checks**: Cyclone (Grossman et al., PLDI
  2002).
- **Escape analysis deciding stack vs heap automatically**: Choi et al.,
  "Escape analysis for Java" (OOPSLA 1999); the Go compiler, including its
  printed explanations of each decision.
- **Goose** (Wouter van Oortmerssen, Apache-2.0,
  https://github.com/aardappel/goose): a recent language built entirely on
  compiler-managed data stacks with no heap, inferred roots instead of
  lifetime annotations, errors that name a reference's root, and nested data
  stored inline. Its public README was consulted; its source was not read.
- **Reuse of uniquely owned values**: Perceus / FBIP (Koka), already the
  basis of `src/reuse.rs`.
