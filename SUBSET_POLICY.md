# What may be added to the subset

An admission test for new language features. The subset will grow — the point
of writing this down is that it grows *deliberately*, against stated criteria,
rather than one reasonable-looking feature at a time until the strengths are
gone.

Companion to `PRIOR-ART-TYPES.md` (what other Python compilers decided) and
`tests/oracle/` (what the type system must do).

## The invariant

> **Every p2w program is a valid Python program. Not the reverse.**

That asymmetry does most of the work here.

It is what makes this a teaching language rather than a toy: a student pastes
their code into CPython and it runs. What they learned transfers. The reverse
property — *every* Python program compiles — is impossible for anything that
targets bare metal, and we gave it up on purpose.

**The consequence is liberating.** Restricting costs nothing, and extending
*within* Python costs nothing, because in both cases the programs we accept
still run in CPython. We can forbid type-changing reassignment, require
homogeneous lists, demand that every path returns — none of it touches the
promise. Only one direction is dangerous, and it is a narrow one.

## Three tiers

### Tier 1 — completing Python

Features CPython has that we lack. Currently: exceptions, the iterator
protocol. (First-class functions — the monomorphic case — shipped; see the
worked example below. Multi-candidate dispatch, returning a function value,
and storing one in a container remain open.)

**No identity risk at all.** The only costs are implementation effort and the
memory model. Extend freely, subject to the gates below.

### Tier 2 — house style

Rules *stricter* than Python: the type system, "one type at each control flow
point", homogeneous lists, lints for legal-but-probably-wrong.

**Free by the asymmetry.** A program we accept still runs in CPython; we have
merely declined some programs CPython would have taken. This is where most of
the design energy should go, because it is the tier with no downside.

### Tier 3 — superset

Anything CPython does not have. **The only tier that can break the invariant** —
and it has a clean escape hatch:

> **A Tier 3 feature must be spelled in syntax CPython already parses and
> ignores.**

Annotations, decorators, `del`, comments, and ordinary-looking function calls
all survive a paste into CPython. **New keywords do not.**

This is why `del`-as-a-reuse-hint is the right shape and a `drop` keyword would
not have been — identical semantics, but only one of them keeps the promise.
Where a Tier 3 feature needs a name, give it a no-op CPython shim (a decorator
that returns its argument, a function that returns its input) and it stays
inside the invariant.

## The bright line

> **No dynamic name resolution. Ever.**
>
> No `eval`, no `exec`, no `getattr`/`setattr` with a computed string, no
> `__import__`, no monkeypatching, no constructing a call target at runtime.

This is not a performance rule and not a taste rule. It is the rule that keeps

    "this program's call graph reaches no host function outside the whitelist"

a **decidable question**. That property is what makes the subset an actual
security boundary for an agentic executor rather than a claim about one. Lose
it and the compiler stops being able to prove anything about what a generated
program can touch.

Every other restriction in this document is negotiable with a good argument.
**This one is permanent**, and it is written here so that nobody has to have
the argument again in year three.

## The gates

A proposed feature must pass all four.

**1. Both targets, or neither.**
A feature that works in the browser but not on the Pico means a student's
program compiles at school and fails on their board. For a teaching language
that is worse than not having the feature — it turns a language rule into
folklore about which machine you are on.

**2. It preserves the capability proof.**
See the bright line. A feature that makes the call graph undecidable is
rejected regardless of its other merits.

**3. You can write the error message.**
Specifically: what a twelve-year-old sees when they get this feature wrong, in
`lint::Scaffold` shape — question, hint, fix. **If the error message cannot be
written, the feature is not understood well enough to ship.** This gate does
more work than it looks like it does; it has caught more bad ideas than the
other three.

**4. A lesson is currently impossible without it.**
Not "would be nicer". Name the lesson. Features justified by completeness
rather than by teaching are how a subset stops being a subset.

## Worked examples

These are recorded as much for the *method* as for the conclusions. Two of
the three known Tier 1 gaps remain; first-class functions (the monomorphic
case) shipped — see below.

### Exceptions — `raise` SHIPPED; `try` blocked at gate 1 until the review's groundwork

Cheap in the browser: codegen emits WASM-GC, so unwinding needs no cleanup
paths, and WASM has native exception instructions. Expensive on the Pico for
precisely the reason no-GC was chosen — unwinding needs cleanup and unwind
tables on the target with least room.

**Fails gate 1, and that is why it has not shipped.** The tempting middle option
(try/except with no propagation, handler in the same function) fails a
different test: it looks like Python and means something else, which is the one
thing Tier 1 must never do.

Worth noting that gate 4 is also weak here. Uncaught errors already print a
clear message and stop — that is CPython's uncaught behaviour minus the
traceback. And the classic motivating cases (validating input, missing file,
failed network call) mostly do not exist in this subset. Types delete more of
the remaining category than exceptions would (see `tests/oracle/`).

**⭐ But `result<T,E>` clears gate 1, and gate 1 was the blocker.** WIT's
`result` is error handling as a **return value** — no unwinding, so no cleanup
paths and no unwind tables, identical on both targets, and compatible with
reuse analysis. It also gets the pedagogy right where `try/except` does not: a
`result` cannot be ignored silently, whereas a beginner's `except: pass` exists
precisely to make the error go away.

Not decided — a `result` needs somewhere to put the error, and Python has no
`Result`, so it would arrive as a Tier 3 feature spelled in annotations with a
CPython shim. But it is the first proposal that gets past the gate that has
been stopping this. See `PRIOR-ART-TYPES.md`.

#### Reopened 2026-11-21: the case for `try` / `except` — FOR REVIEW

**Status: an argument, not a decision. No compiler code until reviewed.**
`docs/AUTOMATION.md` (piece 4) proposes CPython-faithful `try` / `except`
and rejects a result-value convention, without engaging the verdict above.
This is the engagement. Two things changed since that verdict: a named
lesson now needs error handling, and there is a lowering for the board that
uses no unwinder.

**Gate 1, both targets.** The objection was unwinding on the Pico: cleanup
paths and unwind tables on the target with least room. The proposal
lowers differently per backend, with one meaning:

- **Browser (WASM-GC):** WebAssembly's own exceptions (`throw`,
  `try_table`, `exnref`; Wasm 3.0; Chrome 137, Firefox 131, Safari 18.4 per
  web-features data, recorded in `docs/COMPUTE.md`; wasmtime 50 has
  `Config::wasm_exceptions`). GC values need no cleanup, so unwinding is
  free here, as the verdict already said. Today each `$raise_*` helper
  prints and traps; it would `throw` instead.
- **Native and the Pico: no unwinder, no unwind tables.** An error is a
  *pending-error flag* plus a sentinel return, the pattern of CPython's own
  C API (NULL plus the thread's error indicator) and of PyMCU's error
  register. The runtime's trap calls (about 130 in `runtime/src/lib.rs`,
  through `trap` / `trap_msg` / `trap_fmt`) set the pending error and return the sentinel
  instead of halting; compiled code tests the flag after each call that can
  raise and, if set, jumps to the enclosing handler or **leaves the
  function through the same exit releases `return` already uses**
  (`emit_exit_releases` in `src/llvm.rs`). So the cleanup the verdict
  feared is code the native backend already emits for every early
  `return`. The cost is a compare-and-branch after each call that can
  raise. That is size on the Pico, and it must be **measured** (the
  `heading` and robot programs in `tools/pico_build.sh`, before and after)
  before this passes.
- **The Stepper** (`src/debug.rs`) interprets the AST, so a handler is a
  frame-unwinding loop in Rust.
- **Rejected for the board: `setjmp` / `longjmp`.** It needs no tables but
  skips the reference-count releases between the raise and the handler, so
  every caught error would leak. Error returns cost size; `longjmp` costs
  memory correctness.

It is not the rejected middle option: errors **propagate** through calls,
exactly as in CPython, on every target.

**Gate 2, the capability proof.** Unaffected: no name is resolved at
runtime. An `except` names a class the compiler knows.

**Gate 3, the error message.** The verdict's pedagogy point stands: a
`result` cannot be silently ignored, and `except: pass` exists to make
errors vanish. So the subset **refuses** what CPython allows but students
misuse:

- a bare `except:` → "Which error do you expect here? Write `except
  OSError:` (or the error you mean), so other mistakes still show up."
- an `except` whose whole body is `pass` → "If this goes wrong, your
  program will carry on as if it worked. Show a message, or retry."

Both are refusals of valid Python, so the invariant holds (every p2w
program is still valid Python).

**Gate 4, a lesson impossible without it.** The verdict found this weak,
since "failed network call mostly does not exist in this subset". The
automation hub makes it exist: a classroom display that fetches JSON every
ten minutes must show "offline" instead of stopping when the Wi-Fi drops,
and must survive a broken reply. Without `try`, the only alternatives are
a `result` convention no Python student meets again, or a host API that
never fails (which hides the lesson).

**Why `try` / `except` rather than `result<T, E>`:** it is the Python every
student meets later, it runs unchanged in CPython with no shim, and JSON
parsing (`json.loads` raising `json.JSONDecodeError`) is defined in those
terms. `result` stays possible later as a Tier 3 addition; it does not
compete with this.

**The first slice** (smallest that serves the hub):

- `try` / `except Name [as e]` (one or several clauses, and a tuple of
  classes) / `else` / `finally`; `raise Name(message)` and bare `raise`
  inside a handler.
- Built-in exception classes only, with CPython's hierarchy so `except
  ValueError` catches `json.JSONDecodeError` and `except OSError` catches
  `ConnectionError` and `TimeoutError`. No user-defined exception classes.
- Every runtime error in the **Python layer** of `ERROR_CODES.md` becomes
  catchable as the CPython class that layer already records. Errors in the
  p2w layer (`int-overflow`: CPython's integers do not overflow) and
  internal errors stay uncatchable, since no CPython program could catch
  them; see question 6.
- An uncaught error behaves exactly as today: the kid message and code,
  then stop.

**Questions for the reviewer:**

1. Is the pending-error flag right for the board, or does a cheaper scheme
   exist (a reserved `Value` tag as the sentinel, checking only after calls
   the compiler cannot prove infallible)?
2. Can the type checker prove calls infallible, to remove most checks?
   Arithmetic on proven `int`s still overflows (`int-overflow`), so few
   calls are free.
3. `finally` with a `return` inside it, and `return` inside `try`: CPython's
   rules are subtle. Include `finally` in the first slice, or defer?
4. Wasm exceptions in the GC backend: `exnref` everywhere, or only inside
   `try` regions?
5. The interaction with reuse analysis (`reuse.rs`) and shelves
   (`docs/SHELVES.md`) when an error leaves a region early.
6. Should `int-overflow` stay uncatchable (it is the subset's limit, not
   the program's mistake), or be catchable as `OverflowError`, which
   CPython raises for floats but never for `int`?

#### Reviewed 2026-12-07: `raise` first, `try` after groundwork

**Verdict:** gate 1 is passable on both targets, but this case has not yet
shown it, so the work is split in two.

**Step A, SHIPPED: `raise` with no `try`.** An uncaught raise needs no
unwinding on any target: it prints the last line of CPython's traceback and
stops, like every runtime error here. On all three surfaces:

- `raise Name`, `raise Name()` and `raise Name(argument)`, where `Name` is
  a built-in error class (`BUILTIN_ERRORS` in `src/parser.rs`). It prints
  `Name: text`, with text `str(argument)`, or `repr()` for `KeyError`, and
  just `Name` when the text is empty, as CPython does.
- Refused, each as "not supported", never as a syntax error: a bare
  `raise`, `raise ... from ...`, an error class that isn't built in (your
  own classes included), more than one argument, a named argument, and
  `try`.
- A `raise` ends its path for the checker (a function may end in one) and
  for the "unreachable code" lint.

The first user is the NumPy subset, which now stops with NumPy's own
words. Not yet decided: how to name errors from the standard library, such
as NumPy's `LinAlgError`: a table of standard-library errors, or allowing
the one form `class LinAlgError(Exception): pass`.

**Step B, `try` / `except`: SHIPPED 2026-12-17 on native, in the browser and in the Stepper.** The review found the cleanup
cost understated and named what must come before any compiler code:

1. Write the semantics down: the catchable classes and their hierarchy,
   which error layers are catchable (`int-overflow`, out of memory,
   internal errors and the subset refusals stay uncatchable), what
   `except ... as e` shows, and what an uncaught error in a callback does.
   Refuse `except Exception:` as well as a bare `except:`.
   **Written 2026-12-15: `docs/EXCEPTIONS.md`**, including how errors cross
   a WASI 0.3 boundary.
2. Write the CPython oracle programs first: nesting, re-raise, `else`,
   `finally` ordering, `return` inside `try`, `with` plus raise.
   **Written 2026-12-15: `tests/exceptions/`.**
3. A Wasm exceptions spike: one tag carrying the error, `try_table` only
   around `try` regions (no `exnref`, never `catch_all`, so fuel traps pass
   through), under wasmtime and in Chrome, Firefox and Safari.
   **Done 2026-12-15: it works** (`docs/EXCEPTIONS.md`, "The Wasm
   exceptions spike"); Safari's engine was tested, not Safari.
4. Measure the Pico's code size on a program that uses `try`. A program
   without one compiles exactly as today, so the robot programs would
   measure nothing. **Done 2026-12-17: 5.6 KB more on a robot program**
   (`docs/EXCEPTIONS.md`).
5. Audit the runtime's roughly 141 error sites and the five places it
   calls back into compiled code (a user `__repr__` that raises).
6. Native cleanup: a raise happens mid-expression, so live temporaries
   (in `f(a) + g(b)`, `f`'s result while `g` runs) need releasing too;
   `emit_exit_releases` alone is not enough.
7. Reuse: `try_reuse_literal` and `try_inplace_map` (`src/llvm.rs`)
   overwrite the old list before all fallible work is done, so a caught
   error would leave it half rewritten. Turn them off inside `try` (and for
   globals in a program with `try`).
8. `with` must run `__exit__` when its body raises. **Done 2026-12-17.**
9. The Stepper's errors become structured (class and message). **Done
   2026-12-17**, from the message's own class (`catchable_class`).

### First-class functions — passes, and is aligned; the monomorphic case SHIPPED

Passed all four gates. More usefully, it **pulled in the same direction as the
type work**: passing functions as values pushes toward monomorphising call
sites, which is the same mechanism as the answer to `open-question/
function-used-on-two-types.py`, which is the same mechanism as unboxed lists on
the Pico.

**Three separate goals wanting one piece of machinery is a strong signal about
sequencing.** Lambda lifting already existed (`hoist.rs`) and turned out not to
need any changes — see below.

Gate 2 needed care and turned out satisfiable: functions as *values* keep the
call graph decidable as long as they cannot be *constructed from names at
runtime*, which the bright line already forbids. **Landed as a shared
front-end desugaring pass (`src/fnval.rs`), run after `hoist` and before
`check::gate`, so every surface (WASM, native, the debug interpreter) inherits
it for free:** a function value may only ever come from directly naming a known
top-level `def`; wherever a binding (a variable or a parameter) provably
resolves to **exactly one** concrete function everywhere it is ever assigned
or called — the monomorphic case — every call through it is rewritten to a
direct call to that function before either backend ever sees the program.
Nothing downstream learned a new concept: by the time codegen/llvm/debug run,
the AST contains only ordinary direct calls, so there was **no new runtime
dispatch mechanism to add on any surface** — the "same mechanism as
monomorphising call sites" line above is not a metaphor, it is literally what
shipped. A binding that resolves to more than one function, or sometimes a
function and sometimes something else entirely (both are "can't pick just
one," and either would silently diverge from CPython's per-call-site duck
typing at a branch this analysis can't see), is a clean compile error, not a
guess: *"can't tell which function '{name}' refers to here…"*. Multi-candidate
closed sets are deliberately not built yet — tag + switch dispatch, mirroring
the native backend's existing `dyn_<name>_<n>` class-dispatch pattern, is the
explicitly sequenced follow-up. Also deliberately out of scope for now, so it
doesn't ride in by accident (same discipline as generators below): returning a
function value, storing one in a container, and first-class *bound methods*
(`f = d.speak` — a separately deferred, harder feature; see
`CLASSES_DESIGN.md`). `sorted(xs, key=...)` — the headline motivating case —
**SHIPPED** as the separable follow-up this section originally deferred it
to: decorate-sort-undecorate on both backends, with `key=` restricted to a
known top-level `def` (exactly one required argument) or one of the six
builtins that exist, arity-1, on BOTH backends (`len`, `str`, `abs`, `int`,
`bool`, `float` — `repr` stays out of the allowlist until it exists
natively, per "both targets or neither"). The decorate/undecorate loops are
synthesized Python AST (a list literal, `.append`, a `for` loop) run
through each backend's ordinary statement compiler, so the only genuinely
new runtime primitive is the sort-by-key step itself (`$py_sorted_by_key` /
`p2w_sorted_by_key`), which mutates and returns the *same* pairs list — no
new ownership bookkeeping needed around it on the native side, verified
`live == 0`.

### Iterator protocol — passes; generators do not ride along

`for` over a student-defined type is a real pedagogical win and gate 4 is easy
to satisfy.

But it is the doorway to generators, which need heap-allocated frames or a
state-machine transform — a gate 1 problem on the Pico. **The protocol passes;
generators are a separate decision and must not arrive on its coattails.**
Noting this in advance is the whole point of having a policy: the second
feature is the one that gets waved through.

## Proposing a feature

Answer the four gates, in writing, before writing code. Name the tier. If it is
Tier 3, show the CPython spelling that makes it a no-op. If gate 3 is the hard
one, that is the useful signal — write the error message first and the design
usually follows.
