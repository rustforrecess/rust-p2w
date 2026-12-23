# Contracts: what a function needs, promises, and why its loops end — proposal

**Status (2026-12-22): steps 1 to 4 built: `requires`, `ensures`,
`invariant`, `implies` and `decreases` (on a loop, one number) are checked
while running, on every surface, with CPython's AssertionError and
message. Each message is
written once, in contracts.py, which p2w compiles except its CPython-only
section ("Call-site facts"). Level 1 of "How sure" is built, with its
strength check.** Facts about p2w below were
checked by running it; facts about Lean were measured in 4.36.0 for
docs/VERIFY.md, and the ones this proposal still needs are listed under
"Measure first".

## The proposal in one paragraph

Four ordinary Python calls, from one module, `contracts`, say what a
function needs (`requires`), what it promises (`ensures`), what stays true
each time round a loop (`invariant`), and what shrinks until the loop ends
(`decreases`). Each is checked while the program runs, in CPython and on
every p2w surface, with the same error, so a student **tests** a contract
before proving it. The Lean translator turns each into the matching part
of a proof (docs/VERIFY.md): the hypotheses and goal of a theorem, the
induction hypothesis, the termination measure. A fifth, `implies(a, b)`, is
the one logical operator Python lacks (see "Notation"). One vocabulary,
from the first `assert`-like line a student writes to the proof that
their code is right.

## Why

The translator already guesses termination measures (docs/VERIFY.md,
"Totality"), and the guesses run out: a sum of two counters, a measure the
code never mentions, loops inside loops. Proofs about loops need their
invariant written down, and a nested loop becomes a separate function only
if that function has a contract to be proved against. All three were
deferred for the same missing piece: a way for the student to say what the
code is meant to do. That is the skill to teach anyway: when a machine
writes the code, the human writes the contract (docs/VERIFY.md, "Checking
the theorem, not only the proof").

## What a student writes

```python
from contracts import requires, ensures, invariant, decreases


@ensures(lambda n, result: result >= 0)
def sum_to(n: int) -> int:
    requires(n >= 0)
    total = 0
    i = 0
    while i < n:
        invariant(total >= 0)
        invariant(i <= n)
        decreases(n - i)
        total = total + i
        i = i + 1
    return total
```

| Call | Where | Says | Checked while running | In Lean |
|---|---|---|---|---|
| `requires(c)` | first lines of the body | what the caller must give | at entry | a hypothesis of every theorem about the function |
| `ensures(lambda args..., result: c)` | a decorator on the `def` | what the function promises | at each `return`, against the arguments as passed | the goal of a theorem the translator writes, for the student to prove |
| `invariant(c)` | first lines of a loop's body | what holds each time round | each time round | the induction hypothesis of `fun_induction` on the loop's helper |
| `decreases(e)` | first lines of a loop's body | what shrinks, never below 0 | that it is ≥ 0, and smaller than last time round | `termination_by (e + 1).toNat`, no search |

Still to build: `decreases` for recursion, as the first line of a function
that calls itself, and a tuple, `decreases(n - i, m - j)`, the two-part
order (the first shrinks, or it stays and the second shrinks) that some
loops need. Until then `decreases` is one number, among a loop's own
lines.

How `decreases` runs (built 2026-12-22): p2w works the number out once
each time round, and keeps it in a variable of the function for the next
time; that variable is set afresh just before the loop, so a loop that
starts again (inside another loop, or on the next call) starts fresh.
CPython has no place to put a line before the loop, so `contracts.decreases`
keeps the number for the calling frame and line, and asks Python to report
the lines that frame runs (`sys.monitoring`, for that function only): a
line outside the loop means the loop was left, and its number is
forgotten. Measured: the same output on both for a loop run again by a
`while True`, by a `for`, by a second call, and at the top level.

## `ensures` is a decorator; the others are calls

Built (2026-12-14). Before it, p2w refused every decorator except
`@property` on a method, and accepted a lambda only as `name = lambda ...`.
Now the parser also accepts `@name(lambda ...)` and `@module.name(lambda
...)` on the line above a `def` (outside a class): the lambda becomes a
function the front end can read, and `src/contracts.rs` resolves the name
against the table below, refusing any it doesn't know: *"`@cache` isn't a
decorator p2w knows: it knows `@ensures`, from contracts, and `@property`
on a method."*

How `ensures` runs: p2w keeps each argument as passed at the function's
entry and turns every `return e` into: work out `e`, check each promise
(the nearest the `def` first), call `contracts.ensures_failed` if one
fails, return. A function returning `None` that can end without a
`return` gets one. CPython runs `contracts.ensures`, a wrapper in the
CPython-only section; the wrapper itself is in `stdlib/_contracts_wrap.py`,
because it needs `*args`, which p2w doesn't parse, and is imported only
inside `ensures`, so p2w never reads it. Measured: the same text on both,
for arguments the body reassigns, renamed lambda parameters, stacked
promises, recursion, `contracts.ensures`, `implies` inside, and a `None`
result:

- *AssertionError: `tri` promised result == n * (n + 1) // 2, but returned
  11 for n = 4 (line 4).* The line is the promise's.

The rule a student learns: a promise about what the function **returns**
wraps the function; anything about **a point in the run** is a call at
that point. `requires`, `invariant` and `decreases` are calls there;
`ensures(lambda n, result: ...)` sits on the `def`, the lambda taking the
function's parameters in order, then the result.

Two ways were compared for `ensures`:

| | Decorator `@ensures(lambda n, result: ...)` (chosen) | First-line call `ensures(lambda result: ...)` |
|---|---|---|
| How CPython checks it | a wrapper: call the function, check its value | the interpreter's return hook (`sys.setprofile`), which sees the frame's return value (measured: works, recursion included) |
| The parameters it sees | as they were passed, even if the body reassigns them (Dafny's `old(n)`) | as they are at the return: a promise about `n` breaks silently if the body changes `n` |
| CPython speed and tools | an ordinary wrapper | every call and return inside the function goes through the hook while it runs, and it shares the hook with debuggers and profilers |
| Python practice | the idiom for wrapping a function; the form Python contract libraries (icontract, deal) use | a statement whose effect happens later, which nothing else in Python does |
| Cost | p2w accepts decorators (below); two forms of contract; the lambda repeats the parameters | none in the language |

The first two rows decide it: real promises need the arguments as passed,
and the hook slows the very environment that is the oracle.

**Decorators as a table, not a special case.** p2w accepts a decorator
only if it is in a table of known decorators, each with a compile-time
meaning in p2w and a real definition for CPython, so no name is resolved
at run time (the bright line, SUBSET_POLICY.md) and every program stays
valid Python (decorators are named there as Tier 3 syntax). `ensures` is
the first entry. Any other decorator is refused, naming the ones p2w knows.
The table is also where a later decorator of another kind would go, one
that hands a function to a different target (board-only code, a GPU
kernel, a quantum toolchain); none is planned.

Considered and not chosen as well: `ensures` checked by p2w only (CPython
would then run a program p2w stops, breaking the oracle); a `result` name
(a new keyword in all but name); conditions as strings (needs `eval`).

## Notation: written as Python, read as logic, checked as Lean

The conditions are Python expressions, not Lean or first-order logic
written in Python. Written as Lean (`∀ i, i < n → ...`), a contract could
not run: CPython can't evaluate it, so there would be no checking while
running, and reading it from a string would need `eval`, which the bright
line rules out (SUBSET_POLICY.md). The logic is a view, not a second
language: one source, three readings.

- **Read as logic.** The IDE's Math view (docs/SET_NOTATION_SPEC.md in
  acornstem-ide, "Notation views") already shows `and`/`or`/`not` as
  `∧ ∨ ¬` and `<=` as `≤`. It shows contracts the same way:
  `requires(n >= 0 and m > n)` reads `requires n ≥ 0 ∧ m > n`. The stored
  text stays Python, so it still runs and still pastes into CPython.
- **Quantifiers are `all` and `any` over a range**, which Python already
  has and runs (measured 2026-12-14: p2w compiles both with a generator,
  over `range` and over a list). `all(xs[i] >= 0 for i in range(n))` is
  for all i below n, shown `∀ i < n: xs[i] ≥ 0` and translated to
  `∀ i, 0 ≤ i ∧ i < n → ...`; `any(...)` is there exists, `∃`. Only
  bounded ones: a quantifier over every whole number can't be checked by
  running, so it is outside this vocabulary.
- **Implication is `implies(a, b)`**, the one thing Python has no
  operator for (`not a or b` hides the meaning). It is a fifth function in
  `contracts`, runs as `not a or b`, shows as `a → b`, and translates to
  Lean's `→`.

What a student learns is the vocabulary of first-order logic (∧ ∨ ¬ → ∀ ∃)
on their own code, the same symbols Lean prints in its goals, without a
second syntax to write.

## Bidirectional notation: typing in the logic view

The Math view should be typed in as well as read: a student types
`∀ i < n: xs[i] ≥ 0` and the editor stores
`all(xs[i] >= 0 for i in range(n))`, then shows it back as typed. The
stored text stays Python, for every reason above.

That is only safe if the two directions are a contract. The shape comes
from loom (`CS Club/loom`, Jason's grammar engine), which takes it from
Grammatical Framework: one abstract syntax, several concrete syntaxes,
and every rule a pair that works both ways. Here:

- **The abstract syntax is p2w's AST**, which everything in the crate
  already shares.
- **The concrete syntaxes are Python, the Math view and Lean.** The
  translator (docs/VERIFY.md) already prints the AST as Lean.
- **Each notation rule is a pair**: weave (AST to Math text) and analyze
  (Math text to AST), never a text substitution. Today's Math view swaps
  spans of text (`and` to `∧`) without the AST, which is why typing into it
  was risky.

| Python, stored | Math view, read and typed |
|---|---|
| `a and b`, `a or b`, `not a` | `a ∧ b`, `a ∨ b`, `¬a` |
| `implies(a, b)` | `a → b` |
| `all(P for i in range(n))` | `∀ i < n: P` |
| `any(P for x in xs)` | `∃ x ∈ xs: P` |
| `x = e` | `x ← e` |

Symbols are typed with Lean's own abbreviations (`\and`, `\or`, `\not`,
`\to`, `\forall`, `\exists`), so the habit carries straight to Lean, or
from a palette. `/\` and `^` are still never accepted as spellings.

**Measured, not asserted** (loom holds its word round-trip at zero misses
in CI, 2640 of 2640):

- **A round-trip census**, gated in CI at zero misses: for every
  expression in p2w's test programs, Python to Math view to Python gives
  the same AST, and Math view to Python to Math view the same text.
- **A held-out control**: student-style programs that played no part in
  writing the rules, so the census can't simply fit its own fixture.
- **A gloss per rule**, with a stable id, for a kid and for a teacher
  ("∀ i < n: means for every i below n"), as loom's `explain` does: hover
  help in the editor, and the join key a curriculum maps to standards.

The pattern is borrowed, not the code: loom is a natural-language engine,
and p2w keeps its own parser (the grammar-engine decision). That is the
choice for now; whether code is ever shared is open. Credit in NOTICE:
Grammatical Framework (Ranta), by way of loom.

## Checked while running

p2w consumes the `contracts` import and rewrites each contract in the
front end (`src/contracts.rs`) into a test and, when it fails, a call of
the message function in `stdlib/contracts.py`; CPython runs the same file
(see "Call-site facts" below), and `contracts_fail_with_cpythons_message`
checks that both give the same text. Each failure
raises one exception kind, worded in the student's terms and naming the
line. The kind is `AssertionError` (decided 2026-12-14): what a failed
`assert` raises in Python (and in Java), a built-in students already meet,
so CPython and p2w raise the same kind with no new name; the message says
which contract failed:

- `requires(n >= 0)` failing: *AssertionError: `sum_to` needs n >= 0, but
  was called with n = -3 (line 12).*
- `ensures`: *AssertionError: `sum_to` promised result >= 0, but returned
  -1 for n = 5.*
- `invariant(total >= 0)`: *AssertionError: the loop on line 9 should keep
  total >= 0, but on pass 4 total = -2.*
- `decreases(n - i)`: *AssertionError: the loop on line 9 should make
  n - i smaller each time round, but it went from 3 to 3 (line 12).* Or,
  below 0: *the loop on line 9 should keep n - i at 0 or more, but it is
  -1 (line 12).*

Checks cost time on a board, as `assert` does. A switch to turn them off on
the device is a later question; the browser keeps them on.

## Call-site facts: one message, written once

A contract's message is about its caller: the condition's text, the
function it is in, the line, the variables the condition reads and their
values. `requires` can't learn any of that from its argument, which is only
`True` or `False`. CPython finds it by reading the calling frame; p2w has no
frames to read, and growing a way to read them would be introspection, the
dynamic lookup the subset rules out. But the compiler already knows every
one of these facts at the call, so it passes them.

The message is then written once, in `contracts.py`, as an ordinary
function both worlds run:

```python
# stdlib/contracts.py

def requires_failed(function: str, text: str, line: int,
                    names: list[str], values: list[str]) -> None:
    raise AssertionError(...)  # the message, written once


# CPython only: p2w drops these, as it drops robot.py's stand-ins
def requires(condition):
    if not condition:
        ...  # read the caller's frame, then call requires_failed(...)
```

**What p2w emits.** `requires(n >= 0)` in `sum_to` compiles as if written
`if not (n >= 0): contracts.requires_failed("sum_to", "n >= 0", 12, ["n"],
[str(n)])`. The test stays inline, so a contract that holds costs what its
condition costs, as now, and values become text only when it fails. Every
argument but the values is known while compiling.

**What CPython runs.** `requires` itself: it reads the calling frame one
level up (what contracts.py does today) and calls the same
`requires_failed`.

**Which part p2w drops.** The functions under the file's "CPython only"
heading, by the same mechanism that drops `robot.py`'s stand-ins
(`src/modules.rs`), with the list kept in `src/contracts.rs` and a test that
fails if the list and the file drift, as `robot_py_declares_exactly_the_host_table`
does for robot. Their imports (`ast`, `linecache`, `sys`) go inside their
bodies, so nothing p2w compiles imports them.

**What this keeps.** `contracts.py` becomes one file for two worlds like
`units.py`, with one CPython-only section instead of a CPython-only file,
and the message text exists once instead of twice (today it is in
`src/contracts.rs` and in `contracts.py`, held together by a test).

**No new language feature.** The compiler passing facts it already has is,
in SPy's terms, a **blue** value (known while compiling) handed to **red**
code (run while running). Here it is one rewrite for one module, not
something a program can ask for. A general form, a `@call_site` decorator
that any standard-library function could use, waits until a second use
needs it (a teacher's checking helper is the likely one). Any general
blue tier keeps the rule already agreed for one: what runs while compiling
must finish, have no effects, and reach no capabilities
(docs/DYNAMISM.md section 2).

**Measured (2026-12-14).** p2w parses the whole file before dropping
the CPython-only functions, and they do parse: nested `def`s, imports
inside a function, `sys._getframe(...)`, set comprehensions.
`the_cpython_only_list_matches_the_file` keeps it so.

## How sure: levels of checking

A contract can be checked at four levels. The student sees which one a
function has reached, and each says exactly what it covers.

| Level | What it shows | Engine |
|---|---|---|
| **0. Checked while running** | the contract held on the inputs the program met | the program itself (step 1) |
| **1. Checked for every small input** | it held for every input in a stated range: *"held for all 51 inputs n from 0 to 50 (the ones that meet `requires`)"* | the step debugger's `Vm`, the same answers as both backends (0 divergences), each run under a step budget |
| **2. Proved** | it holds for every input | the Lean translator and `p2w prove` (docs/VERIFY.md) |
| **Logic** | the true/false structure is right: `implies`, `and`/`or`/`not`, whether flag conditions cover every case | sequent's tier 1 (Wang), outside rust-p2w |

**Level 1** (built: `src/every_input.rs`, `p2w every-input FILE`). Each
`int` parameter ranges over a stated range (−50 to 50 by default);
`bool` parameters over both values. Over several
parameters the ranges shrink until the number of cases fits under a cap,
and the result names what was covered. Only inputs that meet `requires`
are run; `ensures`, `invariant` and `decreases` are checked on each run; a
run that exceeds the budget is reported as not finishing. Floats, strings
and lists wait for a way to choose their inputs that a student can follow.

How it runs: for each function, one program, the student's file with its
top-level statements other than definitions, imports and assignments
blanked out (so line numbers stay the student's), then a loop that calls
the function on each input whose leading `requires` lines hold. A
`requires` that fails deeper in, on a call the function makes, is a
failure found, not an input skipped. Each case runs in the step
debugger's `Vm` with a budget of 100,000 statements. Its output on a
sample file (the same functions are in its tests):

- *`half`: no error for any n from -50 to 50 that meets `requires` (51 of
  101 inputs).*
- *`total` fails for n = 2: AssertionError: the loop on line 13 should keep
  t >= i, but t = -3, i = 1 (line 14).* (CPython gives the same text for
  `total(2)`.)
- *`spin` didn't finish within 100000 steps for n = -50.*
- *`first`: not checked, because `xs` isn't marked `int` or `bool` (level 1
  tries only those).*

With `ensures`, level 1 also finds wrong answers: *`bump` fails for
n = 8: AssertionError: `bump` promised result >= n, but returned 7 for
n = 8 (line 4).*

**Is the contract strong enough?** (built, `Strength` in
`src/every_input.rs`) `ensures result >= 0` is also met by a function that
always returns 0. For a function that passes, has an `ensures`, and returns
an `int` or a `bool`, level 1 makes small wrong versions and runs each over
the same inputs, simplest first: the code replaced by `return 0`,
`return 1` or one parameter; every answer one too big or too small; then
each number off by one, each comparison changed (`<` and `<=`, `==` and
`!=`), each `+` and `-` swapped, one at a time. Contract lines are never
changed. A version that gives a different answer somewhere but breaks no
contract is shown, at the smallest input it gets wrong:

- *`bigger` keeps its promise, but so does a wrong version: with 1 added to
  every answer, bigger(0, 0) gives 1 instead of 0. Can you promise more?*
  (its promise: `result >= a and result >= b`)
- *`biggest`: 6 wrong versions tried, and the contract caught every one.*
  (the same, `and (result == a or result == b)`)

A version with the same answer everywhere is the same function written
another way, and one that crashes wasn't caught by the contract; neither is
counted. It is advice: the exit status doesn't change. And it never says a
contract is complete, only that none of the versions it tried got past.
For a teacher, the same check helps answer whether a contract written for
students is strong enough to publish. Limits: 40 versions and 5 million
statements per function.

**Level 2.** The contracts are the theorem statements (see "In Lean"): the
same line a student wrote is checked while running, then checked for every
small input, then proved.

**Logic.** Sequent's tier 1 decides propositional sequents and returns the
falsifying row when one fails. It treats each comparison as an opaque
atom, so it can't see that `x < 0` and `x > 0` exclude each other: it
judges the logical structure of a contract, and integer facts go to
level 2. Sequent's arithmetic is ground-only (it evaluates `3 < 5`, not
`n < 5`), so it can't prove integer contracts. It stays outside rust-p2w
(the one-dependency rule) and runs on facts p2w exports.

**Where the levels are used.** Live and team editing (docs/DYNAMISM.md,
"Editing together") uses them to decide when an edit goes live.

## In Lean

The translator (docs/VERIFY.md) reads the contracts as data; they are not
translated as statements.

- **`decreases(e)`** becomes `termination_by (e + 1).toNat` directly; the
  candidate search is skipped, and a refusal is about the student's own
  measure. `(e + 1).toNat` goes down exactly when e is 0 or more and the
  next e is smaller, which is what the running check asks; `(e).toNat`
  would also refuse a loop whose e reaches 0 on its last time round. A
  tuple becomes a lexicographic measure (not built).
- **`requires(c)`** becomes a hypothesis `(h : c)` on every theorem the
  translator writes about the function, and a premise of each induction
  hypothesis (as `fun_induction` already makes them, measured).
- **`ensures(lambda args..., result: c)`** becomes a theorem for the student
  to prove, with `result` replaced by the function's call:
  `theorem sum_to_ensures (n : Int) (h : n ≥ 0) : sum_to n ≥ 0`.
- **`invariant(c)`** becomes a theorem about the loop's helper, proved by
  `fun_induction` on it: the invariant is the induction hypothesis, which
  is what makes a proof about a loop possible
  (tests/lean/loops.proofs.lean does this by hand today).

The theorems arrive as goals in the Prove panel, already stated; the
student's work is the proof, and a contract that is false is refused with a
counterexample before any proof is tried, as now.

This is also what unblocks the deferred loop work: an inner loop becomes a
separate function whose `ensures` the outer loop's proof can use, and a
loop over a list gets its invariant written down.

## Measure first

Before building each part, in Lean 4.36.0, by running it:

1. A lexicographic `termination_by (a, b)` with `decreasing_by`: the goal
   Lean shows, and whether `omega` closes it.
2. How a hypothesis from `requires` is best carried into a helper's
   termination goal when the measure needs it (a parameter `(h : c)` on
   the helper, or a subtype), and what each makes the goals look like.
3. The theorem shapes above, with `fun_induction`, on the existing loop
   corpus.

And in p2w: the cost of the runtime checks on a board, and that accepting
the table's decorators keeps `capabilities()` exact. And for the
messages: a printer from p2w's AST to Python that matches CPython's
`ast.unparse` character for character (the condition's text in each
message), held to zero differences against CPython; it is also the
Python half of the bidirectional notation.

## Plan

Each step's gate is a run, not a review.

1. **`stdlib/contracts.py` and runtime checking** on every surface: the
   four calls and `implies`, the `ensures` decorator through the table of
   known decorators, the messages. Gate: CPython and
   p2w raise the same error on the same programs (backend_diff,
   native_run, the step debugger).
   - **1b. Call-site facts**: the messages written once, in
     `contracts.py`, which p2w compiles except its CPython-only section;
     `src/contracts.rs` reduced to the inline test and the call it makes on
     failure. Gate: the same message test, both steppers, native_run, and
     the drop-list test.
   - **1c. Level 1**: every small input, and the strength check
     (both built). Gate: on
     a corpus of functions with planted bugs, every bug inside the range
     is caught, and every deliberately weak contract in a test set has a
     wrong version shown.
2. **`decreases` in the translator** (built 2026-12-22, with its running
   check: a loop, one number), replacing the search when present. Lean has
   to see the measure go down from any values of the loop's variables, not
   only the ones a run reaches: `while n != 0: decreases(n)` stepping by 2
   passes every run from an even n and is refused, "false when n = -1".
   Gate: lean_diff and lean_prove_diff, including a loop the search can't
   do (`drive` in tests/lean/contracts.py: a boost is spent to add to the
   charge, and the measure is the charge plus two for each boost).
   Found on the way: the checker's `omega` took the opposite of a goal
   after joining its `if` cases, which multiplied them (six `toNat`s ran
   out of memory); it now takes each `if` both ways first, two cases
   each.
3. **`requires` and `ensures` as theorems** (built: `src/lean.rs`,
   `Promise` and `check_promises`; `p2w prove FILE.py`). Each promise is
   stated as above and written under its function in `p2w lean`'s output.
   `p2w prove FILE.py` then tries each one by itself, unfolding the
   function and `omega`, and says one of three things: *proved* for every
   input that meets `requires`; *false*, with the values (`turn = -1`);
   or *not decided here*, with the theorem to prove, which is every
   promise about a loop until step 4. A value the checker gave to
   something it can't see into (a loop's helper, `a * b`) is never shown
   as a counterexample. Gate: lean_prove_diff on
   generated theorems and their proofs (tests/lean/contracts.py and
   contracts.proofs.lean: real Lean 4.36.0 and `p2w prove` accept the
   same theorems with the same output), and lean_diff on the same file
   (CPython, p2w and Lean agree on every input the contracts let through).
4. **`invariant` as loop theorems** (built, for a function whose body is
   one loop: `Induction` in `src/lean.rs`). The promise is stated about
   the loop's helper at any values, with each `invariant` a hypothesis:
   `theorem paces_loop_ensures (laps total i : Int) (inv : total = 3 * i)
   (inv2 : i ≤ laps) : paces.loop laps total i = 3 * laps`, proved by
   `fun_induction paces.loop laps total i` and `all_goals omega`. The
   function's own theorem is then that one at the first values:
   `unfold paces`, `exact paces_loop_ensures laps 0 0 (by omega) (by
   omega)`, each `(by omega)` showing an invariant holds when the loop
   starts. `p2w prove FILE.py` tries it and says "Proved, by induction on
   the loop from its invariants", or that the invariants don't prove the
   promise by themselves. Three things follow from the shape:
   - An invariant must hold each time the loop's test is made, the last
     time included (when the test is false), which is one time more than
     `invariant(c)` is checked while running.
   - The function's `requires` go into the loop's theorem only when the
     proof fails without them: Lean warns about a hypothesis a proof
     doesn't use.
   - `omega` is linear: an invariant such as `2 * total == i * (i - 1)`
     is not decided here, and its theorem is left for Lean.
   `p2w prove` gained `exact name a b h (by omega)`, a theorem proved
   above with a value for each variable and a proof of each hypothesis,
   which is also what an outer loop's proof will use for an inner loop.
   A definition the checker refuses (a loop it can't show ends) has its
   promises set aside with the reason, and the file's other promises are
   judged as before. Gate: the same two, on tests/lean/contracts.py: 13
   functions, 599 cases, 0 disagree; and Lean 4.36.0 accepts the 16
   generated theorems with the output `p2w prove` gives.
   When the invariants don't prove the promise, `p2w prove` says which
   of the three things the proof needs fails first (`loop_fault` in
   `src/prove.rs`, each one arithmetic goal), with values:
   - an invariant is *already false when the loop starts*, for these
     values of the parameters;
   - *one time round can break* an invariant: these values meet every
     invariant and the loop's test, and after that time round it is
     false. The values may be ones no run reaches; then another invariant
     has to say so;
   - the invariants *don't give the promise when the loop ends*: these
     values meet them all with the loop finished, and the promise is
     false there.
   **Loops one after another** (built 2026-12-22): each loop has its own
   invariants and its own theorem, the last loop's written first.
   `fun_induction` on a loop's helper gives one case for each way through
   it; a way that ends by running the next loop (the loop's end, or a
   `break`) is that loop's theorem: `· exact trip_loop2_ensures _ _ _ _ _
   (by omega) (by omega)`. The values are `_` because the variables a loop
   changes have no names to write in that case; Lean reads them off the
   goal, and so does `p2w prove`. Each `(by omega)` shows one of the next
   loop's invariants holds where this loop ends, so the first loop's
   invariants have to say where it ends (`i <= out`, with the test false,
   makes i `out`). A loop's theorem takes only the `requires` conditions
   its proof needs. A fourth thing can now fail, and is said with the
   lines of both loops: the loop on line 10 can end with values that
   leave an invariant of the loop on line 15 false. Gate: `trip` (two
   loops) and `charge_then_rest` (three, the first with a `break`) in
   tests/lean/contracts.py.
   **Code before the loop that branches** (built 2026-12-22): an early
   `return`, or an `if` that sets a variable before the loop. The loop's
   theorem is the same; the function's own theorem goes down its branches
   with `split`, one `·` each. A branch that starts the loop is the loop's
   theorem at that branch's first values (`· exact geared_loop_ensures
   steps gear 2 0 0 (by omega) ...`), so every way into the loop has to
   make the invariants true: one that doesn't is said with values that
   take that branch. A branch that runs no loop is `· omega`, and if the
   promise is false there it is false, with the values, since that is a
   run of the function. The same covers a loop inside an `if`, and a
   different loop on each side. Gate: `geared` in tests/lean/contracts.py.
   **A loop inside a loop** (built 2026-12-23). The inside loop can't
   have a helper that gives the function's answer, since the loop around
   it carries on afterwards. So it gets a helper for each variable it
   changes (`plant.loop2.seeds`, `plant.loop2.c`), which gives that
   variable's value when the loop is over, and the loop around it uses
   those values. Its theorem says where it ends: its invariants, and its
   test false, at what the helpers give (`plant_loop2_ends`). It is proved
   by induction on one helper, with the others opened one step beside it
   (`all_goals unfold plant.loop2.seeds`; omega goes through the `if`
   that shows by cases). The loop
   around it brings that theorem in as a fact for the case that runs the
   inside loop: `rename_i seeds r hc ih` gives the case's variables their
   names back, and `have ends := plant_loop2_ends rows seeds r 0 (by
   omega) (by omega)` states where the inside loop ends, each `(by omega)`
   showing one of its invariants is true where it starts. So the inside
   loop's invariants have to say where it ends (`c <= 4`, so c is 4
   there); with `0 <= c` alone the outside loop's invariant can't be
   kept, and the message says so with the values the inside loop leaves:
   `c = 5 after the loop on line 14`. A `break` in the inside loop: the
   theorem is its invariants alone, and they have to hold at the `break`.
   Three more things are said when they fail, each of the right loop: an
   invariant false where the inside loop starts, one it doesn't keep, one
   a `break` leaves false. Gate: `plant` and `pack` in
   tests/lean/contracts.py; tests/lean/proofs/rename_have.lean for the
   two tactics, whose printed goals match Lean's.
   Not yet: `return` inside the inside loop; an inside loop that changes
   what the outside loop's test reads (showing the outside loop ends
   needs the inside loop's invariants); proofs three loops deep (they
   translate and run; the promise is left undecided).
5. **The bidirectional Math view** (acornstem-ide): the rule pairs, Lean's
   abbreviations, the glosses. Gate: the round-trip census at zero misses
   and the held-out control, then the browser suite typing in one view and
   reading the other.
6. **Then the deferred work:** tuples and loops inside loops (an inner loop
   as a function with its own contract), then lists (with an index
   obligation, as division has a divisor one).

## Not in scope

Contracts about objects, lists or strings until those types are in the
Lean subset; quantifiers over unbounded ranges (they can't be checked by
running); proving contracts on the board.

## Prior art

Ideas from published work, credited in NOTICE when built (descriptions
only, no code read): Grammatical Framework's abstract and concrete
syntaxes with rules that work both ways (Ranta), by way of loom; Eiffel's
design by contract (requires/ensures);
Dafny's `requires`, `ensures`, `invariant` and `decreases` clauses; Nagini,
which spells Python contracts as ordinary function calls; Python's
`assert`; and the decreasing measure of termination proofs
(docs/VERIFY.md). For call-site facts: SPy's red/blue split, from its
author's public write-ups only (no SPy source read for this design), and
Rust's `#[track_caller]` and C++'s `std::source_location` (a function told
where it was called), from their documented behaviour. For the levels:
exhaustive testing over a small scope (Jackson's small-scope hypothesis,
Alloy), and mutation testing (DeMillo, Lipton and Sayward) turned on the
contract instead of the tests.
