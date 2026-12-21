# Dynamism at no cost in speed — proposal

**Status: PROPOSAL, not built (2026-11-21).** Builds on the upgrade path
already named in `docs/COMPILER_FRONTIER.md` (call-site monomorphization,
July 2026) and on the SPy evaluation's red/blue idea.

## The proposal in one paragraph

p2w knows the **whole program** before it runs: there is no `eval`, and the
permanent subset rule forbids looking names up from strings built at run
time. Java decides things at run time because classes can arrive at any
moment; we don't have that problem, so much of what looks dynamic can be
settled before the program starts, at no cost when it runs. Five ways to
gain dynamism: run setup code at compile time (**blue code**), let one
untyped function become many fast copies (**specialization**), resolve
dynamic-looking calls in the closed world, let genuinely varying values
carry a visible tag **only where they vary**, and accept small **bounded
snippets** at run time, checked on arrival to finish within known limits. One line stays: features that
would make *every* call slower stay out.

## What students see

- **Write one function; it works on any type that makes sense.** No
  annotations needed for speed.
- **Setup can be done before the program starts.** A table built from
  constants is built once, by the compiler.
- **Mixed-type values work, and the IDE shows what they cost**: "this list
  holds numbers and words, so each item carries a label: slower here."

## 1. Specialization: overloading the compiler writes

In Java a programmer writes `area(int)` and `area(double)`, and the compiler
picks one from the argument types at compile time. Here a student writes
`area` once, without types:

```python
def area(w, h):
    return w * h

print(area(3, 4))        # ints
print(area(2.5, 4.0))    # floats
```

The compiler finds every type combination that actually reaches `area` and
emits one copy for each (`area` for `(int, int)` and for `(float, float)`),
each as fast as hand-typed code, then picks among them at each call exactly
as Java picks an overload. C++ templates and Rust generics work the same way
(monomorphization); Julia gets its speed from the same idea with a JIT; we
do it ahead of time, which a closed world allows.

- **Which copies are needed** is a fixed-point over the call graph (a type
  flows into a call, which produces a type, which flows on), computed with
  the published Cartesian Product Algorithm (Agesen, ECOOP 1995; already
  cited in `NOTICE`). It is Datalog-shaped, so sequent can compute and
  certify it (§ 2).
- **When a type is only known at run time** (a value that is sometimes an
  int, sometimes a float), the choice among the generated copies happens at
  run time: multiple dispatch, as Julia does it, costing one check at that
  call only.
- **It closes a known gap**: multi-candidate function dispatch, and the
  unannotated-function case in `COMPILER_FRONTIER.md` task 3.
- **The same mechanism** resolves read/set accessors by argument count
  (`heading()` vs `heading(90)`, `docs/STAGE3D.md`).
- **Cost:** code size grows with the number of combinations; a cap (and a
  fall back to one boxed copy past it) keeps the Pico's flash in budget.

### The call model: every function is a generic function

Specialization is the visible half of one internal model, the one Julia
uses: **every function is a generic function, and a plain `def` is a
generic with exactly one method.** The student writes the same Python; the
change is in how the compiler resolves a call. Several mechanisms that are
separate code today become one:

| today, separate code | as one generic function |
|---|---|
| a plain `def` | one method, resolved at compile time |
| the copies of § 1 | more methods, keyed by argument types |
| `heading()` vs `heading(90)` (`docs/STAGE3D.md`) | two methods, keyed by argument count |
| default arguments (`func_defaults`) | shorter-arity methods that fill in the rest |
| `obj.m(x)` (`$call_method`) | dispatch on argument 0: single dispatch is the special case |
| `a + b` via `__add__` / `__radd__` | the generic `+`, dispatching on both operands |

- **Cost model.** A one-method generic costs nothing: the call is direct,
  as now. A check runs only at a call that can reach more than one method
  *and* whose argument types are not known until run time.
- **The surface does not change.** A student still cannot write two
  `def area` with different annotations: CPython keeps only the last one,
  so accepting it would break "every p2w program is valid Python"
  (`SUBSET_POLICY.md`). Today p2w refuses it ("function 'area' is defined
  twice"), and that stays. Methods are added by the compiler, by operator
  dunders, and by arity forms that CPython also accepts; a student-written
  overload, if a lesson ever wants one, needs a spelling CPython runs the
  same way (`functools.singledispatch`, or a Python-written decorator in
  `stdlib/` that p2w resolves statically).
- **Build it once.** The three surfaces (WASM codegen, native, the
  Stepper) each resolve calls their own way today. The § 1 copies should be
  built on this model, not beside it, so the refactor happens once.

**The lesson from Julia's correctness complaints.** Open multiple dispatch
lets any type reach any method, including methods written under an
assumption the type breaks. The best-known case is array offsets: generic
code that assumed indices `1:length(A)` was handed an array indexed from
another base (the OffsetArrays package) and, combined with unchecked
indexing (`@inbounds`), returned wrong answers silently; the 2022 essay
"Why I no longer recommend Julia" (Yuri Vishnevsky) made it the central
example. Three properties keep that out here:

1. **A closed world.** No library can add a method to someone else's
   generic after the fact. The compiler enumerates every method each call
   can reach, so every (method, argument types) pair is one it has seen
   and checked.
2. **One indexing convention.** Python's: from 0, negative from the end.
   There is no offset-array type, and `stdlib/numpy.py` follows the same
   rule.
3. **No unchecked indexing.** Bounds are always checked; there is no
   `@inbounds`-style escape for the programmer. If checks are ever removed
   for speed, the compiler does it, and only where it can prove the index
   is in range.

## 2. Blue code: run it before the program starts

SPy's redshift colours each expression **blue** (computable at compile
time) or **red** (must run at run time) and evaluates the blue part during
compilation. For p2w, two kinds of blue work, with two engines we already
own:

| Kind | Example | Engine | Guaranteed to finish because |
|---|---|---|---|
| **Computing a value** | a sine table for the robot; per-field methods for a fixed-layout class; a list of sizes | our own interpreter: the step debugger's `Vm`, or the compiled program under wasmtime fuel as `p2w run` does (`src/harness.rs`, `DEFAULT_FUEL`) | **a budget**: fuel exists in the harness; the `Vm` needs a step budget added |
| **Deriving facts** | which specialized copies to emit; which calls resolve statically; capabilities | **sequent** | **Datalog always terminates**, and sequent can emit a certificate for the result |

- **Same meaning at compile time as at run time**: the backends agree on 0
  of 205 probes, so a value the interpreter computes is the value the
  program would have computed.
- **The rule agreed in the SPy evaluation** (blue code must finish, so the
  compiler can't hang and its output can still be checked) is met by
  construction for facts and by budget for computation. Out of budget, the
  message is plain: "this setup work took too long to do before running;
  it will run when the program starts instead."
- **What is blue** is decided by the compiler, never written by the student:
  an expression whose inputs are all constants or other blue values, with
  no host calls (no sensors, no `input`, no time).
- **The glass box shows it**: hovering a blue value shows "worked out before
  running: 360 numbers".
- **The smallest blue step runs no code at all**: facts the compiler
  already has (a call's source text, line, enclosing function) handed to a
  standard-library function at its call. The contract rewrite does this
  (docs/CONTRACTS.md, "Call-site facts"); a general form waits for a
  second use.

## 3. Closed-world resolution

Things that read as dynamic but have a finite answer in a whole program
compile to direct calls or a table lookup:

- `getattr(obj, "speed")` with a constant name (a computed name stays out,
  under the permanent rule, § 5);
- `isinstance` chains;
- a dict that maps names to functions;
- first-class functions (the monomorphic case already ships, `src/fnval.rs`);
- method calls (the method tables, `docs/CLASS_LAYOUT.md` step 4).

## 4. Tags only where values vary

A list that holds ints and strings, or a variable that really changes type,
carries a small type tag on each value, but only in the code that does
that; everything else stays unboxed. Dynamic code is never rejected; it
shows its cost ("compile and teach the box", the marshalling decision).

## 5. The line: what stays out

`eval` and `exec`, changing classes or functions while the program runs
(monkey-patching), and looking names up from strings built at run time.
Any one of them means the compiler can't assume anything anywhere, and
every call pays. That is the "lose nothing in speed" boundary, and why
dynamic name resolution is the subset's one permanent rule.

## 6. Bounded snippets: open world, limited

Real run-time dynamism without breaking the closed world: the main program
stays closed, and small **snippets** may arrive while it runs, each checked
on arrival to stay inside fixed limits, so it runs fast and can't hang or
reach anything it wasn't given.

**Uses:** a robot behaviour sent to a teammate's robot over iroh; a formula
a student types into a running app; a game mod; a lesson's scoring rule; a
sensor filter loaded onto the robot.

**The bounded profile** (one profile, also the one blue code uses in § 2,
so "guaranteed to finish" means the same thing before and during a run):

- **Always finishes**: no recursion, loops only over finite things, and a
  step budget as the backstop.
- **A cost bound known before it runs**, shown to the student ("at most
  about 3 × n² steps"), and a snippet over the limit is refused on arrival.
- **Calls only what its interface lists**: a WIT interface that is also its
  capability list, so `capabilities()` still states everything a program
  can reach, snippets included. No dynamic names inside a snippet either.
- **Sendable data in and out**, the same rule as parallel workers
  (`docs/COMPUTE.md` § Parallelism).
- **Valid Python**: a snippet is a function in the restricted profile, so
  CPython runs it too.
- **Does what its contract says**, where it has one: a snippet that fills
  a function with a contract is checked against it on arrival, at the
  level its reach requires (docs/CONTRACTS.md, "How sure"; "Editing
  together" below).

**Per target:**

| Target | How a snippet arrives |
|---|---|
| Browser, laptop, Linux Pi | our compiler is present: the snippet is compiled in the bounded profile and runs at full speed |
| Pico | no compiler on the board: snippets arrive compiled and a small on-board verifier checks them before running, or they run in an interpreter under a step budget |

**Prior research and practice this re-expresses** (ideas only; no source
code or project documentation of these systems was read, see § Where the
ideas come from):

- **In-kernel verified extensions** (eBPF in Linux): programs loaded into a
  running kernel are verified on load against fixed limits (a small
  register set, a small stack, bounded loops, calls to a fixed helper list)
  and then run at native speed. The closest model for the Pico verifier.
- **Terminating Python-like configuration languages** (Starlark): no
  recursion or unbounded loops, deterministic; shows a Python-shaped
  bounded profile works in practice.
- **Non-Turing-complete expression languages with cost estimation** (CEL):
  an expression's cost is estimated before evaluation and over-budget ones
  are refused.
- **Automatic amortized resource analysis** (Hoffmann et al.,
  resource-aware ML): polynomial bounds on resource use inferred from the
  code, the basis for "at most about 3 × n² steps".
- **Metering** (WebAssembly fuel, which `src/harness.rs` already uses;
  Ethereum gas) and **total languages** (Dhall) as the budget-based and
  by-construction ends of the range.

**For students it is verification made concrete**: the robot accepts a
teammate's code safely because it checks it first (it must finish, it can
use only these functions, it can't take longer than this), which is how
industry runs untrusted code in an operating system kernel.

## Why not speculate as Java does

Java's JIT guesses ("this is always an int"), compiles a fast path, and
**de-optimizes** when a guess fails. p2w compiles ahead of time and, in the
browser, has no JIT of its own to fall back to; unboxing without guards
needs the types to be sound, not guessed. Specialization reaches the same
speed without guessing, because in a closed world the compiler knows the
cases instead of betting on them. (Java's AOT cache, Project Leyden, records
a training run; static inference makes that unnecessary here.)

## Dynamism in the workflow: live editing

Changing a function while the robot runs and swapping in only that
function, as Smalltalk does. Programs are already callbacks (`every`,
`on_tilt`), so a swap happens between callbacks; with caching (recompile
only what changed) it feels fully dynamic to a student and costs the
compiled program nothing.

### Editing together

For pair and team editing, and live editing on a running robot, nothing is
marked as replaceable. Editing is open everywhere; the gate is where a
change goes live, and the contract is the gate.

1. **Anyone can edit any function.** A lesson locks the lines a teacher
   wants kept; everything else is open.
2. **A change to a function's body goes live when the function still meets
   its contract**, at the level its reach requires (docs/CONTRACTS.md,
   "How sure"). A function whose calls reach a device capability (motors,
   a speaker, the network) needs level 1, every small input; others need
   level 0, compiling and type-checking with the contract checked while
   running. The level comes from `capabilities()`; nobody writes it.
3. **A function without a contract** goes live after compiling and
   type-checking, and the IDE shows it as "nothing promised, nothing
   checked".
4. **A contract may become more generous without asking anyone**: needing
   less (a weaker `requires`) or promising more (a stronger `ensures`)
   keeps every caller's use true. Checked at the same level as a body
   change.
5. **Any other change to a contract or a signature changes a promise.**
   The program is a closed world, so the compiler knows every caller; the
   change waits until the authors of those callers have seen it and
   agreed. Ownership comes from the call graph, not from a file listing
   owners.
6. **A change that fails its check doesn't go live**; the old version keeps
   running. Swaps happen between callbacks, never during one.
7. **Two people editing one function**: whichever version passes can go
   live. Merging the text itself is a separate question (Shuttle).

On the Pico there is no compiler to run level 1, so the check happens
before sending, and the contract stays checked at the function's boundary
while the board runs it.

Messages name the promise: *"your version returns -1 for n = 0, but
`speed_for` promises a result >= 0"*; *"your version needs n > 0, but
callers of `speed_for` were promised it accepts n >= 0"*.

## How does this work? (for a student who asks)

| Question | The short answer | The real thing |
|---|---|---|
| How can my function be fast without types? | The computer looks at every place you call it, sees you use whole numbers here and decimals there, and quietly writes a separate copy for each. Each copy is as fast as if you had written the types. | specialization, monomorphization |
| Isn't that like overloading? | Yes: overloading where the computer writes the versions for you instead of you writing each one. | overloading, generics |
| What if it can't tell the type until the program runs? | Then it checks once, at that call, and picks the right copy, like choosing a key from a ring of keys. | multiple dispatch |
| What does "worked out before running" mean? | If something only depends on numbers you typed in, the computer works it out while it's getting your program ready, so the robot doesn't spend time on it later. | compile-time evaluation, blue code |
| What if that takes forever? | The computer gives itself a time allowance. If the setup takes longer, it just does that part when the program starts instead. | fuel budget |
| Why is my mixed list slower? | Each item has to carry a label saying whether it's a number or a word, and the computer reads the label every time. Lists of one kind don't need labels. | type tags, boxing |
| Can my teammate change my function while the robot runs? | Yes, if their version still keeps your function's promise (its contract). The computer checks it first; if it doesn't keep the promise, your version keeps running. Changing the promise itself needs your OK. | design by contract, hot code swapping, contract testing |
| How can the robot run code my teammate sends? | It checks the code before running it: it must finish, it can only use the functions the robot offers, and it can't take longer than a set limit. Code that fails the check is turned away. | bounded snippets, load-time verification |
| How does it know how long my code takes before running it? | It counts what your loops do: a loop over 10 items inside a loop over 10 items is about 100 steps. It works out the most your code could take. | cost bounds, resource analysis |
| Why can't I use `eval`? | If any text could become code while running, the computer couldn't prepare anything in advance, and every program would be slow. | closed world |

## Order of work

| Step | Work |
|---|---|
| 1 | Specialization for functions: the fixed-point that finds needed copies, one copy per combination, a cap with a boxed fallback; probes comparing all three backends |
| 2 | Run-time choice among copies where a type is only known at run time |
| 3 | The fixed-point in sequent, with its certificate |
| 4 | A step budget in the `Vm`; blue evaluation of constant-only expressions, starting with tables |
| 5 | Closed-world resolution for constant `getattr`, `isinstance` chains, dicts of functions |
| 6 | IDE hints: "worked out before running", "each item carries a label" |
| 7 | Live editing, with the caching work; then editing together, gated by contracts (docs/CONTRACTS.md levels 0 and 1) |
| 8 | Bounded snippets: the shared bounded profile (with blue code), a cost-bound estimate, snippets behind a WIT interface; then the Pico's on-board verifier |

## Open questions

1. The cap on copies per function: a number, or a code-size budget per
   target (tighter on the Pico)?
2. Blue evaluation in the browser: the `Vm` (synchronous, in-process) or the
   compiled module under fuel (same engine as running it)?
3. Should a student be able to ask for something to be blue (and get an
   error if it can't be), or is it always the compiler's choice?
4. Does specialization change error messages (which copy failed?), and how
   do the kid messages name it?
5. Bounded snippets: how precise must the cost bound be (a loop-nesting
   estimate, or inferred polynomials), and on the Pico, a verifier or a
   budgeted interpreter first?
6. Editing together: in a shared program, who is a caller's author for a
   change to a promise: whoever last edited the calling function, or a
   role on the team?

## Where the ideas come from

SPy's redshift (red/blue), from its public write-ups; Agesen's Cartesian
Product Algorithm (ECOOP 1995); Julia's specialization and multiple
dispatch; C++ templates and Rust generics (monomorphization); Java's JIT
speculation and Project Leyden as the contrast; Smalltalk's live editing;
for bounded snippets, the published research on automatic amortized resource analysis (Hoffmann et al.) and the publicly
known designs of eBPF's load-time verifier, Starlark, CEL, WebAssembly
fuel, Ethereum gas and Dhall; for editing together, Meyer's rule for
redefining a routine under design by contract (need no more, promise no
less), Erlang's hot code loading (old and new versions side by side),
Java's HotSwap (body changes only), consumer-driven contract testing, code
ownership files, and Fowler's published interfaces. **Ideas only: no source code or project
documentation of these systems was read for this proposal; the designs are
re-expressed from general knowledge and the research literature.** Entries
go in `NOTICE`'s ideas section when anything here is built.
