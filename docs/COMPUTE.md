# Heterogeneous compute (CPU, GPU, NPU) — proposal

**Status: PROPOSAL, not built (2026-11-14).** Claims about p2w today were
checked against the code the same day. Claims about WebNN were checked
against the W3C draft and the WebNN project's tracker on 2026-11-14 (see
§ WebNN). Claims about sibling repos are from project notes and marked so.

## The proposal in one paragraph

Let a student hand numbers-only work to whatever accelerator the machine
has, through ordinary library calls — `compute.map(f, xs)`,
`compute.sum(xs)`, `compute.matmul(a, b)` — that are plain loops everywhere
no accelerator exists (CPython, the Pico, a test host). The compiler checks
that the work is eligible and turns it into a small **device-neutral compute
graph**; separate lowerings take that graph to a GPU (WGSL) or an NPU (ONNX
or WebNN). The program never names a device: the host picks one, as it
grants every other capability, and the same call can also run on CPU
workers or another computer (§ Parallelism). No new syntax, so every program stays valid
Python, and the CPU loop defines the right answer.

```python
import compute

def brighten(p: float) -> float:
    return min(p * 1.5, 1.0)

out = compute.map(brighten, pixels)   # pixels: list[float]
```

## Why an NPU forces two tiers

A GPU and an NPU are not the same kind of machine.

- **A GPU runs your function**: thousands of copies of arbitrary small
  code, with branches and loops.
- **An NPU (and TPUs, and most AI accelerators) runs operator graphs**:
  matrix multiply, convolution, element-wise arithmetic, activations and
  reductions, usually in low precision (int8, fp16, bf16). You don't send it
  code; you send a graph of known operations to a vendor runtime.

So eligibility has two tiers, and the checker places each function in one
and says why:

| Tier | What's allowed | Runs on |
|---|---|---|
| **Graph** | straight-line element-wise arithmetic (`+ - * /`, `min`, `max`, `abs`, `exp`, comparisons as selects), and whole-array operations (`sum`, `max`, `matmul`) | NPU, GPU, CPU |
| **Kernel** | the graph tier plus bounded loops and branches | GPU, CPU |

"`blur` has a loop on line 3, so it can run on a GPU but not an NPU."

Both tiers share the base rules: every value is a raw int or float or a
packed number array (p2w's typed tier, `repr.rs`, already infers exactly
these); no allocation, strings, objects, closures, `print`, `input`, host
calls, written globals or recursion. A function that fails both tiers still
runs: `compute.map` falls back to the CPU loop, and a lint says why.

## One graph, several lowerings

```
p2w source ──(kernel profile check)──> compute graph
                                         ├─ CPU loop        (always; the reference)
                                         ├─ WGSL            → WebGPU (browser), wgpu (native)
                                         └─ ONNX / WebNN    → NPU, GPU or CPU, via the platform
```

- **CPU loop.** The function compiled as today. Always available, and the
  definition of the right answer.
- **WGSL** for GPUs: a small emitter, since a kernel's syntax tree is tiny.
  WebGPU in the browser; `wgpu` natively (Vulkan, Metal, DX12; desktops and
  the Raspberry Pi 5). From project notes, not re-checked here:
  `acornstem/render-core` already uses `wgpu` and `sequent-gpu` runs WebGPU
  compute in the browser.
- **ONNX** natively, through a runtime's execution providers, which is how
  the NPUs are reached today: DirectML or QNN on Windows/Qualcomm machines,
  Core ML on Apple, OpenVINO on Intel. (From general knowledge; to be
  checked when this step is planned.)
- **WebNN** in the browser, when it ships (next section).

**The compiler stays a compiler.** rust-p2w emits the graph (and the WGSL)
as data. The device runtimes — `wgpu`, ONNX Runtime, the browser's WebGPU
and WebNN — live in the hosts (the IDE runner, a native host), never in the
crate. That keeps its one-runtime-dependency rule (`ryu`).

**Device choice is the host's.** In the capability-broker model, hardware
is granted by the host, not reached for by the program. A program may not
name a device, so its output can't depend on which one ran it — subject to
the precision rules below.

## WebNN, checked 2026-11-14

- **Spec:** the W3C Web Neural Network API is a Candidate Recommendation
  Draft, dated 21 October 2026.
- **No "npu" device option.** The spec dropped explicit device types for
  abstract selection: `MLContextOptions { MLPowerPreference powerPreference
  = "default"; boolean accelerated = true; }`; `accelerated: false` means
  "prefers CPU inference", and otherwise "the user agent selects and creates
  the underlying execution device". So a page can't ask for the NPU, only
  for acceleration, which fits "the host picks the device".
- **Not shipped.** Per the WebNN project tracker (issue #964, 20 October
  2026, written by a Microsoft engineer and not contradicted by the
  maintainer who replied): Chrome's origin trial for versions 147–149 and
  Edge's both closed on 11 August 2026; the trial had been disabled in
  March over "more release blocking issues"; the feature flag defaults to
  off on Chrome's M155 branch and on main; webnn.io lists Chrome 160–164 as
  "TBD". Firefox and Safari have no support. Secondary sources estimate
  default availability in 2027.
- **What people use instead today** (secondary sources): WebGPU, through
  ONNX Runtime Web's WebGPU execution provider.

**Consequence for this plan:** the browser NPU path waits for WebNN to ship.
The browser path to start with is WebGPU, which is shipped. Native NPU use,
through ONNX Runtime, doesn't depend on browsers and could come first if a
lesson needs it.

## The hard part: matching CPython

"Every program prints what CPython prints" is the promise this threatens,
and it threatens it differently per device.

| Issue | CPython / p2w today | GPU | NPU |
|---|---|---|---|
| Float width | 64-bit | 32-bit in WGSL (64-bit is not portable) | often fp16 or int8 |
| Rounding | deterministic | deterministic per operation | the runtime may fuse operations or reorder sums, so the same graph can round differently on different hardware |
| Int overflow | p2w raises OverflowError | wraps silently | wraps or saturates |
| Division by zero | ZeroDivisionError | no trap | no trap |

- **GPU: exact matching is achievable.** Make 32-bit floats a visible type
  (`f32`): the CPU fallback and the CPython stub round to 32 bits too, so
  all three agree bit for bit. Range-check kernel ints rather than let them
  wrap; collect errors during a launch and raise the first one after it,
  naming the element.
- **NPU: exact matching is generally not achievable for floats.** Two
  honest options:
  1. **Exact only.** NPU work is limited to what is exact, mainly integer
     arithmetic; float work runs on the GPU or CPU.
  2. **Declared precision.** The program spells the precision out (an `f16`
     type, say) and the promise becomes "equal to the CPU reference within a
     stated tolerance", tested that way.

  Option 2 changes what the language promises, so it is a decision, not a
  detail.

**Recommendation:** start exact. Ints and `f32` run on CPU and GPU and match
bit for bit. NPU use comes later as an explicit opt-in with declared
precision, when a lesson needs it.

## Waiting for results: async, one module, and errors

Recorded 2026-11-16 as the direction this proposal leans, not a decision.
Accelerator work is asynchronous by nature: the CPU submits a job and the
result arrives later (WebGPU's buffer read-back and WebNN's tensor reads
return promises; native runtimes return fences or futures). A browser tab
cannot simply block. Three forms, not mutually exclusive:

1. **Blocking: `out = compute.map(f, xs)`.** The program reads exactly as
   plain Python, and CPython runs it unchanged. Natively the host just
   waits. In the browser it needs WebAssembly to pause on a promise:
   **JSPI** (JavaScript Promise Integration), shipped in Chrome and Edge
   since Chrome 137 (May 2025), planned for Firefox 153, Safari unclear
   (checked 2026-11-15). Where JSPI is missing, the program runs in a
   Worker, or uses form 2.
2. **Observer: `compute.map(f, xs, on_done=show)`.** The host calls `show`
   when the job finishes, exactly as it calls `on_tilt` when the tilt state
   changes (`docs/ROBOT.md`): sensors, timers and accelerator jobs are all
   device events the host's scheduler delivers. No language change. It
   needs handlers that take arguments, which `__dispatch` cannot pass today;
   the same feature would give ROS-style message handlers. A long job with
   a result is what ROS calls an *action*.
3. **`async`/`await`, later if ever.** Underneath, `await` is "run the rest
   of my code when the result is ready", which is a callback. So async
   syntax could be sugar over the same host events, and nothing built on
   form 2 would need redoing.

**One module for every host.** With JSPI the compiled `.wasm` does not
change: the program calls an ordinary import; the browser host wraps that
import with `WebAssembly.Suspending` and the entry point with
`WebAssembly.promising`, while wasmtime hosts implement the same import as
a plain blocking function. The same bytes run everywhere. The alternative,
Asyncify, rewrites the module per host (bigger, slower, and no longer the
same bytes), so it is avoided. A reproducibility test is worth adding:
compile the same source twice and compare hashes.

**Delivery order.** Two jobs can finish in either order on real hardware.
To keep "prints what the CPU loop prints", the host delivers completions
in submission order, buffering early finishers — the rule robot
subscriptions already follow (registration order).

**Errors.** With JSPI, a rejected promise surfaces as an exception at the
paused call. If p2w gains exceptions (see `TS2PY.md`'s open questions),
lowered to WebAssembly's native exceptions (`try_table`/`throw`/`exnref`,
WebAssembly 3.0; shipped in Chrome 137, Firefox 131 and Safari 18.4 per
web-features data; wasmtime 50 has `Config::wasm_exceptions`), then an
accelerator failure is an ordinary exception at `out = compute.map(...)`,
catchable with `try`/`except`, exactly as CPython's loop would raise it.
Form 2 instead needs its own error channel (an `on_error` handler, or an
error passed to the callback). That is the main argument for form 1 as the
default for request-and-answer work (accelerator jobs, later files and
network), with form 2 kept for genuine events (sensors, timers).

## Parallelism: one pattern, share nothing underneath

**Status: likely direction, for review (2026-11-20). Not decided.** Written
up for a Fable review of the pattern before anything is built.

### What students see

Two ideas and three rules. Everything else in this section is how the
compiler keeps them true, and stays invisible unless a student asks (then
§ How does this work? answers in the same words).

**Idea 1: hand out the work.**

```python
results = compute.map(check_sample, samples)
```

Like handing out worksheets: each helper gets **their own copy** of one
item, works alone, and hands back an answer; the answers come back **in the
order you handed them out**. The student never chooses the helpers; the IDE
says afterwards where the work went ("ran on 4 helpers").

| Rule | In student words | What it is |
|---|---|---|
| 1 | **Helpers work quietly**: no `print`, no `input`, no changing shared things; just **return** the answer | a pure function |
| 2 | **Hand over data, not things**: numbers, words, lists of numbers; not objects that hold other objects | sendable types |
| 3 | **Answers come back in order** | a deterministic `map` |

Errors speak the same language: "`check_sample` can't be a helper's job: it
prints. Helpers work quietly, so return the answer and print it afterwards."

**Idea 2 (a later level): shared boards**, only two kinds, both safe by
construction:

- **A read-only board**: everyone can look, nobody can write (the maze's
  map, a lookup table).
- **A tick-only checklist**: anyone can tick a box, nobody can untick one,
  so it doesn't matter who got there first and the answer is always the
  same. Robots exploring a maze together share a checklist of visited
  squares: graph search, told as a story.

**The ladder:**

| Level | Idea | Students already know it from |
|---|---|---|
| 1 | Events: many things happening (`every`, `on_tilt`) | Scratch's "when I receive" |
| 2 | Hand out the work: `compute.map` and the three rules | worksheets and helpers |
| 3 | Shared boards: read-only and tick-only | a class map, a sign-up sheet |
| 4 | Explicit helpers and messages: pools, queues, where it ran, costs | older students, robotics clubs |

In one sentence: **hand out copies, helpers work quietly, answers come back
in order; share only boards you can read or tick.**

### How does this work? (for a student who asks)

Every mechanism below has a short version in the same picture (helpers,
shelves from `docs/SHELVES.md`, boards), so any part can be opened up
without changing the story. Not all of it is easy; all of it is
explainable.

| Question | The short answer | The real thing (below) |
|---|---|---|
| Who are the helpers? | Whatever the computer has: other cores in the chip, a graphics chip, an AI chip, or another computer in the room. Your program is the same either way. | workers, GPU, NPU, iroh |
| Why can't helpers print? | If four helpers printed at once, the lines would come out jumbled and in a different order every time. Returning answers keeps them tidy and in order. | pure functions, deterministic `map` |
| Why "data, not things"? | A number fits on a worksheet. A robot object holds links to other objects (its sensors, its team), and a link means nothing on another helper's desk. | sendable types |
| Isn't copying slow? | Not when the data sits together on one shelf: copying is one photocopy of the page. It's slow when things are scattered with notes pointing everywhere, so the compiler keeps data together. | flat values, shelves |
| Does it always copy? | No. If you never use something again after handing it out, the computer just gives it away instead of copying. | move when unique |
| What happens to a helper's scratch paper? | Each helper writes on their own shelf. When everyone's done, their shelves are added to yours in one go, so the answers don't need copying back. | child shelves, merged at the join |
| Why can't everyone write on one shared board? | Two helpers writing in the same spot at the same moment would scribble over each other, and the result would change from run to run. That mistake is called a **race**, and it's one of the hardest bugs in programming. | data races |
| Then why is the tick-only checklist allowed? | Ticking a box that's already ticked changes nothing, and nobody can untick. So whatever order helpers tick in, the finished checklist is the same. | monotonic (LVars) |
| How does the checklist go so fast? | A computer stores 64 checkboxes in one number and can check all 64 in a single step, like reading a whole row at a glance. | bit-parallel search |
| Why does the graph live in two lists? | Instead of every square holding notes about its neighbours, all neighbours are written in one long list, with a second list saying where each square's part starts. Reading straight down a list is much faster than following notes. | CSR layout |
| Why does where it ran matter? | A graphics chip is fast at the same maths on lots of numbers; another computer is far away but has its own cores. The computer picks; the IDE tells you what it picked and why. | tiers, glass box |
| Is the answer ever different on a GPU? | No. Your one-loop version is the right answer, and the others must match it exactly. (The only exception is AI chips, which round numbers, and you have to ask for them.) | reference loop, exactness |

### The problem

One standard for running work in parallel, the same for student programs on
every backend. Shared-memory threads can't be that standard today: the
browser backend is WasmGC, and WasmGC objects can't be shared between
threads at all. The proposal that would allow it,
[shared-everything-threads](https://github.com/WebAssembly/shared-everything-threads/blob/main/proposals/shared-everything-threads/Overview.md),
is still in development (Chromium prototyping; Wasmtime not implemented);
the older `wasi-threads` is legacy, WASI 0.1 only.

### One pattern for students: `compute.map`, wherever it runs

Students learn **one pattern** for "do this work somewhere else, faster":
`compute.map(f, xs)` (and `compute.sum`, `compute.matmul`), from the top of
this document. The program never names a device. The host picks where it
runs, and CPU workers and other computers are simply two more places, beside
the GPU and NPU:

| Where it runs | What `f` must be | Lowering |
|---|---|---|
| NPU | graph tier: straight-line element-wise arithmetic, whole-array operations | ONNX / WebNN |
| GPU | kernel tier: the graph tier plus bounded loops and branches | WGSL |
| **CPU workers** (Web Workers; the Pico's second core; the four cores of a Pi Zero 2 W, 4 or 5) | **worker tier**: any pure function with sendable inputs and outputs | the same program in each worker, values sent as copies |
| **Another computer** (a classroom laptop, a phone, the class server) | worker tier | the same program on each device, values over iroh |
| This CPU, one loop | anything | the reference: defines the right answer |

One rule runs through every row: **`f` is pure, and what goes in and out is
sendable** (no `print`, `input`, host calls or written globals; values are
flat). That single rule is what a GPU needs (flat numbers), what a network
needs (bytes) and what a worker needs (no shared objects), so a student
meets one constraint, not four. The tiers only narrow it: the worker tier
allows strings, tuples and fixed-layout objects, which a GPU can't take.

- **Where it ran is shown, never hidden** (glass box): "ran on 4 workers;
  not the GPU because `label` is a string".
- **The answer doesn't depend on where it ran.** The one-CPU loop is the
  reference; ints and `f32` match bit for bit everywhere, and NPU precision
  stays an explicit opt-in (§ The hard part).
- **Waiting is the same everywhere**: block (with JSPI in the browser) or
  `on_done=`, as § Waiting for results describes.
- **In CPython** (the subset rule), `compute` is a small module whose
  `map` runs the loop, or an `InterpreterPoolExecutor` on 3.14, so every
  program stays valid Python.

### Underneath: workers that share nothing

The worker and other-computer rows rest on **isolated workers that share
nothing and exchange copies of values through queues**, the model Python
itself standardised in 3.14:

- **`concurrent.interpreters`** (PEP 734): isolated interpreters in one
  process, each with its own objects, communicating through queues. Most
  values cross by copy (pickled); immutable built-ins are cheap; only a few
  types (`memoryview`, the queue itself) share data.
- **`concurrent.futures.InterpreterPoolExecutor`**: a parallel map in
  standard spelling.

```python
from concurrent.futures import InterpreterPoolExecutor

with InterpreterPoolExecutor() as pool:
    results = list(pool.map(analyse, samples))
```

p2w borrows the **spelling and the copy semantics**, not CPython's
implementation: p2w is the runtime, and the subset rule only needs the
program to be valid Python that CPython 3.14 would run the same way.
Students write `compute.map`; the explicit pool and its queues are the
advanced form, for long-running workers that talk to each other.

**Sendable types, checked at compile time.** Because p2w implements the
queue itself, there is no pickle and no "anything goes": a message must be
a sendable type (ints, floats, strings, tuples of sendables, packed arrays,
fixed-layout objects whose fields are sendable). **Copy is the meaning;
move is how it's done when it can be:** if the compiler proves the sender
never uses a value again (the uniqueness reasoning `src/reuse.rs` already
does), the value is moved instead of copied, with no copy at all, as Inko
moves unique values between processes. The compiler rejects
anything else with a kid message naming the value ("`enemy` can't be sent:
it holds a list of other objects"). Every program that passes is still
valid Python, since CPython accepts a superset of what the subset sends.

**The same model at three scales:**

| Scale | Workers | Queue |
|---|---|---|
| A page | Web Workers, each with its own instance | `postMessage`, transferring buffers (zero copy) |
| A board | the RP2350's two cores, each with its own memory | a copy into the other core's memory, or the inter-core FIFO |
| A Linux Pi | the four cores of a Pi Zero 2 W, 4 or 5, as threads in one process | none needed for `compute.map`: child shelves on shared RAM, results merged at the join |
| A classroom | phones, laptops, robots | iroh (`iroh-gossip`, the classroom server as relay, as the capability-broker plan has it) |

Python's other direction, free-threading (shared objects, no GIL), is
deliberately not taken: it is the model that needs shared GC objects, and
the one that teaches data races.

### Why it fits the rest of the stack

- **Flat values make the copy cheap.** A value on a shelf (`docs/SHELVES.md`)
  or stored inline (`list[Pose]` as one block) is contiguous and
  pointer-free, so sending it is one `memcpy`, or a buffer transfer. Goose
  takes the same approach (workers with no shared memory, typed queues,
  `memcpy` between them); credited in `NOTICE`.
- **The bytes are the wire format.** The same flat block crosses to a
  worker, the other core, another device over iroh, or a file.
- **No SharedArrayBuffer.** Message passing needs no cross-origin isolation,
  so it works inside an LMS iframe or behind a district proxy.
- **It matches the robot design.** Subscriptions and `every` are already
  events delivered to isolated handlers.

### Shared memory stays, hidden, for numeric kernels

Inside a numeric kernel (the AprilTag detector, the CPU path of
`compute.map`), shared-memory threads are a hidden, opt-in speed-up, never
a student feature. The pattern is the one `voxtral-encoder` already uses: rayon over
Web Workers (`wasm-bindgen-rayon`) behind a feature flag, one helper that
runs in parallel when threads exist and sequentially otherwise, GPU objects
kept on the main thread. It needs cross-origin isolation, which a page gets
from COOP/COEP or, in Chrome 137+ on desktop,
[Document-Isolation-Policy](https://developer.chrome.com/blog/document-isolation-policy)
(per frame, no requirements on subframes, so an embedded page can opt in
alone). Every kernel must also have a sequential build that is fast enough
on its own.

### A layered memory model

Each layer's safety comes from proven research:

| Layer | Safe because | From |
|---|---|---|
| Private heaps and shelves | isolation | Erlang, Pony, Python's interpreters |
| Child shelves, merged at the join | disentanglement | MaPLe (below) |
| Messages, copied, or moved when unique | sendable types, uniqueness | Swift, Inko, `src/reuse.rs` |
| Immutable shared shelves | nobody writes | PEP 795, Erlang's shared binaries |
| **Monotonic shared shelves** | values only grow, so the result is deterministic | **LVars** (below), Datalog, CRDTs |
| Other mutable sharing, opt-in | `when` blocks or atomics | Verona |

**Child shelves (in one process).** MaPLe, CMU's parallel ML compiler
(Westrick, Acar et al.), gives each parallel task its own heap, arranged as
a tree that mirrors the program's fork/join structure; at the join a task's
heap is merged into its parent's. They proved that race-free programs never
point from one sibling's heap into another's ("disentanglement", POPL 2020),
with space bounds (POPL 2021) and mutation (2023) following, at small
overhead over sequential runs. For `compute.map` inside one process (native:
a Linux Pi's four cores, a laptop, the Pico's two cores), each task gets a
child shelf: it reads its parent's
immutable data in place, writes into its own shelf, and at the join that
shelf becomes part of the parent's, so **results are not copied**. Browser
workers stay separate instances that copy; the meaning is the same.

**Monotonic shared shelves.** LVars (Kuper et al.) showed that shared state
which only grows (a set you add to, bits you turn on, a running maximum),
read only as "has it reached at least this?", gives **deterministic**
parallel programs: the same answer every run. A breadth-first search's
visited bitset that is only ever OR-ed into is exactly this, so graph search
can share one mutable visited set and stay deterministic. The same idea is
Datalog's monotonicity (sequent) and, across devices, CRDTs (replicated data
that merges), a natural fit for iroh: one idea from cores to a classroom.

### Shared shelves: a limited shared heap

Between "share the whole heap" (data races, and impossible on WasmGC) and
"share nothing" (copy everything) sits the arrangement most safe-concurrency
systems settle on: **each worker keeps a private heap, plus a limited shared
region for flat data**.

- **Private by default.** A worker's ordinary objects live in its own heap
  (the WasmGC heap in the browser, its own shelves natively).
- **Shared shelves hold flat data only**: sendable types, pointer-free, so
  nothing in a shared region points into anyone's private heap. That rule
  is what makes it safe and what makes it work beside WasmGC: GC objects
  stay private, and the shared shelf is a separate linear memory, which
  WebAssembly 3.0's multiple memories allow (one private memory, one shared,
  in the same module; Chrome and Firefox, Safari unverified).
- **Immutable shared shelves, automatically.** When the compiler proves that
  nobody writes a value after the workers start (a graph during a search, a
  lookup table, model weights), it places the value on an immutable shared
  shelf instead of copying it. With nobody writing, a copy and a shared
  read are indistinguishable, so students keep the rule "a sent value is a
  copy" and the program's meaning doesn't change. This is the same kind of
  proof `src/reuse.rs` already makes for reusing values nobody else holds.
- **Monotonic shared shelves**, safe and deterministic by construction (a
  bitset only OR-ed into, a maximum only raised); see § A layered memory
  model.
- **Other mutable shared shelves, by opt-in only**, inside kernels or at an
  advanced level, since that is where races live. Two ways to make them
  safe, for the review to choose between: atomics (a visited bitset updated
  with atomic OR), or **behaviour-oriented concurrency** from Microsoft's
  Project Verona, which has a Python package (`bocpy`): shared data lives in
  owners, and a `when(a, b):` block atomically acquires everything it names,
  runs and releases. It's deadlock-free with no locks to teach.
- **In Python spelling**, a shared shelf is a `memoryview` over a buffer,
  which is what `concurrent.interpreters` shares between interpreters; Python
  itself is moving the same way (PEP 795, deep immutability for sharing,
  pending).
- **Hosts.** On the Pico both cores see the same RAM, so a shared shelf is an
  agreed address range. In a browser a shared region needs cross-origin
  isolation (COOP/COEP or Document-Isolation-Policy); without it, each
  worker gets one copy of the shelf when it starts, correct and only costing
  memory.

### Worked example: fast graph search

Graph search is the hard case for share-nothing, and the memory layout is
what makes it work.

1. **Store the graph flat.** The standard CSR layout is two packed int
   arrays: where each node's neighbours start, and all neighbours in order.
   Even on one thread this is many times faster than the usual beginner
   graph (node objects holding lists of neighbour objects), because the
   processor reads straight through arrays instead of chasing pointers.
   For classroom-sized graphs, layout matters more than parallelism.
2. **Share the graph read-only.** It doesn't change during the search, so it
   goes on an immutable shared shelf: every worker reads the same arrays.
3. **Own the visited state.** Node `v` belongs to worker `v % N`. Each round,
   every worker expands the frontier nodes it owns and sends each discovered
   node to its owner in a batch (a flat int array, one `memcpy`); the owner
   checks its own visited bits and builds the next frontier. This
   level-synchronous shape is how graph search runs at supercomputer scale
   (the Graph500 benchmark) and how Google's Pregel ran graph algorithms.
4. **Process 64 nodes at a time.** Frontier and visited sets as bit rows (node
   `v` is bit `v`): a step is `next = neighbours(frontier) & ~visited` over
   whole words, 64 nodes per instruction, 128 with WebAssembly SIMD.
   Direction-optimizing BFS (Beamer, Asanović, Patterson, SC 2012) switches
   to this bottom-up bitmap step when the frontier grows. Multi-source BFS
   (Then et al., VLDB 2015) turns it around: each node holds a word whose
   bit `i` means "search `i` has reached it", advancing 64 searches in one
   pass; useful for "distance from every robot to everything". With one shared visited bitset that is only
   OR-ed into (a monotonic shelf), no ownership split is needed and the
   result is still deterministic. Underneath, both are GraphBLAS: a step is a sparse matrix times a vector with "or"
   and "and" for "+" and "×", the same semiring algebra as sequent's
   weighted reasoning.

Below a few hundred thousand edges, coordination costs more than it saves,
and single-threaded CSR with bitsets wins.

**A subset question this raises:** in Python an `int` is a bitset of any
size, so `visited |= 1 << node` works in CPython for a 10,000-node graph. In
p2w `int` is 64 bits, so the same code works to 64 nodes and then diverges.
Either a **`bitset` type** (a packed array of words with `|`, `&`, `~` and a
bit count; honest about the word size, and mapping straight onto SIMD and
GPUs) or arbitrary-precision ints.

### Compared with other models

| Compared with | Better than this | This model's disadvantage |
|---|---|---|
| Shared-memory threads (Java, C++, OpenMP, rayon, Python free-threading) | many workers read one big structure in place; tiny tasks are cheap | fine-grained tasks lose to message overhead; mutable shared structures must be owned or opted into |
| Go goroutines and channels | thousands of cheap tasks; one concept for waiting and computing; `select` | workers are heavy (about one per core); no `select`; events and workers are two concepts |
| Erlang / Elixir (also share-nothing) | millions of tiny processes; mailboxes; supervision trees restart failures | heavyweight workers; no built-in failure handling yet |
| async/await on one thread | waiting on I/O with no copies | none for computing, but waiting still needs the event side |
| Data-parallel GPU / SIMD | the same maths over a big array, far faster | complementary: `compute.map` / `pool.map` lower to either |
| Industry practice (locks, atomics) | what most professional code uses | students don't meet locks and data races, arguably good, a gap if a later course expects them |

Students see three tools with clear jobs: **events** (`every`, `on_`) for
many things happening, **workers** for making a big job faster, and
**`compute.map`** for the same maths over a big array.

### What others propose

- **Python, PEP 795** (deep immutability for efficient sharing and
  concurrency safety): freeze an object graph to share it across
  subinterpreters. Pending and debated; prototype on 3.15. Our immutable
  shared shelf, inferred instead of requested.
- **Project Verona and `bocpy`** (Microsoft Research): regions, concurrent
  owners and `when` blocks; deadlock-free. A candidate for the mutable
  shared tier.
- **Swift**: compile-time `Sendable`, region-based isolation (SE-0414) and
  `sending` (SE-0430). The closest to our compile-time sendable types, and
  a warning: its forums report soundness holes and false positives in
  region checking, which is why our rule is flat-only.
- **Pony**: reference capabilities `iso` (hand over whole), `val`
  (immutable, shared), `ref` (private), the same three-way split.
- **Rust**: `Send`/`Sync`, `Arc` for shared immutable data, through types and
  lifetimes, which p2w avoids.
- **Erlang**: share-nothing processes with large binaries shared by
  reference.
- **Goose**: workers with no shared memory exchanging flat values by
  `memcpy` (ideas only; credited in `NOTICE`).

p2w's position: Swift's compile-time sendability, plus the Pony and Verona
split into private, transferred and shared-immutable, plus PEP 795's
sharing of what is frozen, but **inferred rather than annotated**, with copy
semantics as the rule students see.

### What we don't know: teaching it

There is little evidence about teaching concurrency before university: a
recent survey chapter notes the lack of empirical evidence for realistic
pre-university goals; misconception studies are old (a 2001 high-school
study) or about undergraduates. Scratch already runs scripts concurrently (a
broadcast starts several at once), so students meet concurrency without the
word. Leading with events, then `compute.map`, then shared shelves is a
reasonable order that nobody has measured; the evidence instrumentation
(`acornstem/EVIDENCE_LOG.md`) could produce that data, a research gap like
the type-error one.

### Costs, for the review

1. **Big shared read-only data costs memory without isolation.** With
   cross-origin isolation (or on the Pico) it sits on an immutable shared
   shelf; without it, each worker gets one copy at start.
2. **Each worker is a whole instance**: its own module load and memory.
   Fine on a laptop, noticeable on a phone, tight on the Pico (520 KB split
   between two cores).
3. **Shared-mutable algorithms must be restructured** ("own a piece, send
   results") or use the opt-in mutable shared tier: a shared game board, a
   shared counter. Graph search is the worked example of restructuring
   well.
4. **The spelling is Python 3.14's.** p2w is the runtime, so schools don't
   need CPython 3.14; it matters only for checking a program against
   CPython. `multiprocessing.Pool.map` has the same copy semantics on
   older Pythons, if a second spelling is ever wanted.
5. **New and rare in teaching material.** Tutorials and AI-written code use
   `threading`, `multiprocessing` or `asyncio`.
6. **The GC backend copies at the queue**, and identity doesn't survive a
   copy (`is` differs), as in CPython. Sendable types keep that copy simple
   (no object graphs), but it still costs on the GC backend.
7. **The cheapest copies wait for shelves**: until values are proven to sit
   in one contiguous block, a send copies field by field.
8. **Message order can vary between runs**, which breaks "same seed, same
   output" unless the simulator and step debugger schedule
   deterministically. `compute.map` itself is deterministic (results come
   back in input order), and monotonic shelves are deterministic by
   construction; only explicit queues between long-running workers vary. (Also the prize: a deterministic distributed-systems
   curriculum, per the capability-broker plan.)
9. **`queue.get()` blocks**, which a browser's main thread can't: the same
   JSPI-or-callback question as § Waiting for results. **WASI 0.3**
   (released 2026-06-11: native async in the component model, `future`,
   `stream`, `async func`; Wasmtime 46+, jco) is now the standard form of
   that question and should be checked against it.
10. **Functions can't travel**; every worker loads the same program and
    names functions, as CPython's pool does.
11. **Sendable types are a restriction students will hit** ("why can't I
    send my player object?"). The compile-time message has to explain it
    in their terms, and lessons have to teach "send the data, not the
    object."

### Questions for the review

1. One standard, `concurrent.interpreters` / `InterpreterPoolExecutor`, or
   also accept `multiprocessing.Pool.map` for older Pythons?
2. Is "share nothing" right for students at every level, with shared memory
   only inside kernels?
3. Deterministic scheduling in the simulator: required for grading, or a
   mode?
4. The Pico: is the second core worth it before shelves exist?
5. The mutable shared tier: atomics, Verona-style `when` blocks, or both?
6. A `bitset` type, or arbitrary-precision `int`, for bit-parallel work?
7. Is inferring immutability (no annotation) enough, or should a student be
   able to say "this is shared, read-only" (PEP 795's explicit freeze)?
8. Is `compute.map` with the worker tier the right single student pattern,
   with the explicit pool and queues kept for advanced work?
9. Monotonic shelves: which shapes to offer first (a bitset only OR-ed, a
   maximum, a growing set)?
10. The student model (§ What students see): are two ideas and three rules
    the right surface, and does every row of § How does this work? hold up
    as the machinery is built?

## Plan

| Step | Work | Gate |
|---|---|---|
| 1 | The compute graph, the two-tier checker, and `compute.map` / `compute.sum` as loops on both backends and in a CPython stub | the tiers' accept/reject cases as tests; probes print the same on CPython, WASM and native |
| 2 | The `f32` type on every surface | f32 probes agree on all surfaces, including the CPython stub |
| 3 | WGSL lowering + WebGPU host in the IDE | the step 1 probes print the same on the GPU path in headless Chrome (the e2e harness) |
| 4 | Native `wgpu` host (desktop, Pi 5) | the same probes on a native GPU |
| 5 | The precision decision; then an ONNX lowering + native NPU host | probes within the declared tolerance on an NPU machine |
| 6 | WebNN host, once Chrome or Edge ship it on by default | the same probes in the browser |
| 7 | 2-D grids, matmul, convolution, shared memory | when a lesson needs them |

Rough sizes: step 1 is days (it reuses the typed-tier inference); step 3
about one to two weeks; step 4 about a week. Steps 5 and 6 wait on a
decision and on browsers respectively.

## Not in scope

- **The Pico.** No accelerator; `compute.*` stays a loop. Some newer
  microcontrollers have small NPUs (Arm Ethos-U), a possible later target
  through the same graph. The RP2350's second CPU core is a place
  `compute.map` can run as a worker (§ Parallelism), not an accelerator.
- **Arbitrary accelerator programming** by students: threads, barriers,
  shared memory. Map, reduce and whole-array operations first.
- **Existing Python accelerator libraries** (CuPy, Numba, PyTorch).
  Different languages and runtimes; not a p2w target.

## Open questions

1. **Precision promise for NPUs:** exact only, or declared precision with
   tolerances? (Decides step 5.)
2. **`f32` as a visible type**, or 64-bit kernels only where the hardware
   supports `f64`? This document leans `f32`.
3. Does `compute.map` choose the device by array size, or always use an
   accelerator when present? Choosing changes timing only, never output,
   but it makes "why was this slow" lessons harder to read.
4. How does the step debugger show accelerated work? Probably as the CPU
   loop it is, stepping one element.
5. Blocking (JSPI) as the default and observer callbacks for events, or
   observer only until JSPI is in every browser? See § Waiting for results.

## Sources (WebNN)

- W3C, Web Neural Network API, Candidate Recommendation Draft,
  21 October 2026: <https://www.w3.org/TR/webnn/>
- webmachinelearning/webnn issue #964, "What is the current testing/shipping
  status of WebNN in Chrome and Edge": <https://github.com/webmachinelearning/webnn/issues/964>
- Secondary: <https://www.utsubo.com/blog/frontier-web-apis-2026-production-ready>,
  <https://www.neowin.net/news/google-promotes-chrome-146-to-the-beta-channel-with-webnn-support-sanitizer-api-and-more/>
