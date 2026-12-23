# Proving p2w functions in Lean — proposal

**Status (2026-12-13): steps 1-4 BUILT — the translator (`p2w lean`), the oracle harnesses, the checker (`p2w prove`), and the IDE's Prove panel; step 5 (lessons): `clamp`, `days_in_year`, `division` and `recursion`, each page checked in real Lean, playable as acornstem lessons (explanations still drafts); recursion with a termination measure built (see "Totality").** Every Lean example and every
fact about Lean below was checked by running it in Lean 4.36.0; every fact
about p2w by running p2w; every fact about Python by running CPython.

## The proposal in one paragraph

A student's Python function is translated into a Lean 4 `def`, shown beside
the Python. The student states a `theorem` about it and proves it with a
small set of Lean tactics, seeing Lean's own goal state after every step.
Real Lean is the oracle: everything we generate must compile in it, and the
in-browser checker must accept exactly what it accepts. The vocabulary is
Lean's, a reduced set of it, so what a student learns is what the industry
tool uses.

## What a student sees

The Python, unchanged:

```python
def clamp(x: int, lo: int, hi: int) -> int:
    if x < lo:
        return lo
    if x > hi:
        return hi
    return x
```

The translation, beside it, and the student's theorem and proof:

```lean
def clamp (x lo hi : Int) : Int :=
  if x < lo then lo
  else if x > hi then hi
  else x

theorem clamp_between (x lo hi : Int) (h : lo ≤ hi) :
    lo ≤ clamp x lo hi ∧ clamp x lo hi ≤ hi := by
  unfold clamp
  split
  · omega
  · split
    · omega
    · omega
```

With the cursor on the first `omega`, the goal state, as Lean prints it:

```
case isTrue
x lo hi : Int
h : lo ≤ hi
h✝ : x < lo
⊢ lo ≤ lo ∧ lo ≤ hi
```

Hypotheses above the line, the goal below it. Each tactic changes the goal
state; the sequence of goal states is the proof, step by step.

## The translation (first slice)

| Python | Lean | Note |
|---|---|---|
| `def f(x: int, y: int) -> int:` | `def f (x y : Int) : Int :=` | parameters and the result must be annotated `int` |
| `if c: … elif d: … else: …` | `if c then … else if d then … else …` | the code after an `if` continues each branch that doesn't return, so `if d < 0: d = -d` then `return d` translates; every path must end in `return` |
| `y = e` | `let y := e` | a later `y = …` shadows it, which is the same thing in a function with no loops |
| `+`, `-`, `*` | `+`, `-`, `*` | |
| `//`, `%` by a positive number written in the code | `/`, `%` | Lean's own, which agree with Python's for a positive divisor; see below |
| `//`, `%` by anything else | `Int.fdiv`, `Int.fmod` | **not** Lean's `/` and `%`; see below |
| `<`, `<=`, `>`, `>=`, `==`, `!=` | `<`, `≤`, `>`, `≥`, `=`, `≠` | |
| `and`, `or`, `not` | `∧`, `∨`, `¬` | the theorem symbols, in code too: Lean also accepts `&&`, `\|\|`, `!` in an `if`, but one set is enough |
| a call to another translated function | the same call | functions are translated in dependency order |
| a function that calls itself | the same, then `termination_by M` and `decreasing_by all_goals omega` | `M` is the first candidate measure the checker proves; see "Totality" |
| loops: `while`, or `for` over `range` with a number as its step | a helper per loop (`f.loop`, `f.loop2`, ...) that calls itself with the next values; a loop inside another gets one per variable it changes (`f.loop2.total`) | see "Totality" |

Refused, each with a message saying why: floats (Lean's `Float` is not the
real numbers, and proofs about it are hard), strings, lists, `print`,
globals, `for` over anything but `range`, loops beyond the first step (see "Totality" below), functions that call each
other in a circle, and a function that calls itself with the same values
every time. A function using any of
them is not translated at all; there is no partial translation.

### Faithfulness

The translation must mean what the Python means. Three places where the
obvious translation would not:

**Division rounds differently.** Lean's `/` on `Int` is Euclidean division
(the remainder is never negative); Python's `//` is floor division. They
agree unless the divisor is negative:

| | `7 / -2` | `7 % -2` | `-7 / 2` | `-7 % 2` |
|---|---|---|---|---|
| Python `//`, `%` | -4 | -1 | -4 | 1 |
| Lean `/`, `%` | -3 | 1 | -4 | 1 |
| Lean `Int.fdiv`, `Int.fmod` | -4 | -1 | -4 | 1 |

So `//` and `%` translate to `Int.fdiv` and `Int.fmod`, except by a
positive number written in the code (`year % 4`, `n // 10`), where the
rounding rules agree and Lean's own `/` and `%` are used. That is not only
shorter: Lean's `omega` reasons about `/` and `%` by a number (it proves
`y % 400 = 0 → y % 4 = 0`) and treats `Int.fmod` as an opaque term
(measured), so without it no proof about divisibility goes through. The
differential runs negative numbers through both forms.

**Division by zero.** Python raises `ZeroDivisionError`; Lean's division is
total, and returns `Int.fdiv 7 0 = 0`, `Int.fmod 7 0 = 7`. A theorem about a
function that divides gets the obligation that the divisor is not 0, so no
proof can rest on Lean's convention.

**Integer width.** CPython's integers and Lean's `Int` are unbounded; p2w's
are 32-bit (-2147483648 to 2147483647), and a result outside that range stops
the program with `OverflowError` rather than wrapping around. So a proof
about the translated function holds for every run that finishes. The receipt
says so: "true whenever the program finishes; p2w stops with OverflowError
outside −2147483648..2147483647".

### Trusting the translation

The translator is a trusted part: a bug in it would make every proof about
the wrong function. Two checks:

- **Differential.** Each translated function is run on many inputs in p2w,
  in CPython and in Lean (`#eval`), and the results must agree, exactly as
  the backends are held to CPython today.
- **Glass box.** The translation is always shown beside the Python. Nothing
  the student proves is about code they cannot read.

## The vocabulary (reduced Lean 4)

| Kind | First set | Later |
|---|---|---|
| Declarations | `def`, `theorem`, `example` | |
| Statements | `(x y : Int)`, `∀`, `→`, `∧`, `∨`, `¬`, `=`, `≠`, `≤`, `<` | `↔`, `∃` |
| Proof state | hypothesis `h : …`, goal `⊢ …`, case labels | |
| Tactics | `intro`, `unfold`, `split`, `constructor`, `exact`, `rfl`, `omega`; `all_goals`, `fun_induction` (built 2026-12-13) | `cases`, `simp` |

Students type ASCII (`->`, `<=`, `forall`), which Lean accepts, and the IDE
shows the symbols, the projection it already uses for set notation. Screen
readers and every keyboard get the same text.

## Two views of every proof

**The goal states**, as above: what Lean shows, step by step.

**The arithmetic, opened up.** `omega` decides linear integer arithmetic. On
success it says nothing; on failure Lean prints the constraints it could not
rule out, in renamed variables. From the theorem `clamp x lo hi = x`, which
is false:

```
error: omega could not prove the goal:
a possible counterexample may satisfy the constraints
  b - c ≥ 1
  a - b ≥ 0
where
 a := hi
 b := lo
 c := x
```

That is correct and unreadable for a student. Our layer turns it into a
concrete case in the student's own names ("fails when x = 0, lo = 1, hi = 1:
clamp returns 1, not 0"), and, for the cases that hold, shows the linear
combination that rules out the opposite: a certificate a student can check
with arithmetic alone. Finding it is the solver's job; checking it is one
multiply-and-add per line.

## Trust

- **Real Lean is the oracle.** Pinned to one version (Lean 4.36.0 to start,
  like the pinned libm), re-run on every bump: Lean's tactics change between
  versions. Core Lean only; no Mathlib (`omega` is in core, and Mathlib is
  gigabytes). Lean's exit status is reliable for the gate: 1 when a file has
  errors, 0 when it is clean.
- **The in-browser checker** handles only the reduced tactic set (`intro`,
  `unfold`, `split`, `constructor`, `exact`, `have`, `rename_i`, `rfl`,
  `omega`, `fun_induction`, `all_goals`, `·`, `<;>`), so it runs
  offline on a Chromebook, where Lean cannot be installed. It must accept
  exactly what Lean accepts on every example and lesson; a difference is a
  bug in the checker.
- Lean is run, never read.

## Pictures: A and B as squares (BUILT)

A theorem's two parts, A and B, drawn as the whole-number points where each
holds: two hypotheses; or a hypothesis and the goal; or, with no
hypotheses, the two sides of a goal `P ∧ Q`. A ∧ B is where they overlap.
The first two variables are the axes; any others are fixed at a value the
student sets, and the picture is redrawn. Each square is decided by the
same evaluator as `#eval`, so the picture is exact on the window it shows,
which runs 3 past the theorem's numbers on each side.

- **Squares, with Venn as a toggle.** The IDE draws one picture at a time:
  the squares, or, toggled, the Venn diagram with the same four counts
  (A only, both, B only, neither); a region chosen stays lit across the
  switch. Venn is the picture students have seen; the squares are the one
  that carries on, because an overlap of boxes is what `∧` is and each
  region can be counted. Which one leads is a question for transfer data,
  not taste.
- **What it shows about proofs.** Hypotheses that can never both hold
  don't overlap. With two hypotheses, ✗ marks the squares in the overlap
  where the goal is false: counterexamples. With a hypothesis and the goal,
  A only is the counterexamples.
- **Later, the same picture:** intersection over union, for boxes found in
  an image.

`prove::Picture` (`src/prove/picture.rs`) holds the squares and a
description in words, which is the drawing's text for screen readers;
`p2w prove --pictures` prints both.

## Checking the theorem, not only the proof

When a machine writes the proof, the human's job is the statement. The tools
must help with that:

- **Contradictory hypotheses** (BUILT). If the hypotheses cannot all hold
  (`lo ≤ hi` and `hi < lo`), anything can be proved, and Lean accepts it.
  The checker runs `omega` on the hypotheses alone; when they are
  contradictory the theorem still passes, as in Lean, with a warning: "`t`
  is proved, but h1 and h2 can never both be true, so it proves nothing".
  A call it cannot see inside stays opaque, so it warns only when sure.
- **Weak statements.** Exercises where a valid proof proves too little
  (`clamp x lo hi` is an integer), and the student must strengthen the
  theorem.
- **Test before proving.** Sample inputs run first, in Python and with
  `#eval`; a false theorem gets a counterexample before anyone writes a
  tactic.

## Totality

Every Lean function must terminate on every input. Without that, a definition
like `f n = f n + 1` would prove `0 = 1`, and every proof would mean nothing.
So:

- recursion comes first, with a measure that visibly shrinks;
- `while` loops come later, translated to recursion with a decreasing
  measure the student names;
- a loop that may not terminate is refused, with the reason.

**Recursion (BUILT 2026-12-13).** Measured in Lean 4.36.0: `Int` has no
structural recursion, so a recursive `def` without `termination_by` is
refused. The translator writes the measure, a count with negatives
counting as 0: it tries each parameter the recursive calls change
(`n.toNat`), then the gap between a changed parameter and another
(`(n - i).toNat`, for `sum_range(i + 1, n)` counting up), then the sum of
the changing ones (`x.toNat + y.toNat`, for `drain`, which takes from one
pile or the other), and keeps the first the checker proves; if none proves, the first, which Lean then
refuses with a counterexample. Then `decreasing_by all_goals omega` (`omega` alone proves
only the first of two calls' goals, so Fibonacci fails without
`all_goals`). Each call gives a goal, `(n - 1).toNat < n.toNat`, under the
`if` conditions on the way to it. Whether it holds is Lean's to decide,
which is the lesson: with `if n <= 0:` the factorial is accepted; with
`if n == 0:` it is refused with the counterexample n = -1, exactly where
Python stops with RecursionError; `count_down(n - step)` is refused for
step = 0. A function whose calls change nothing is refused by the
translator. Lean won't compute a definition accepted this way inside a
proof (`rfl` and `decide` fail on `fact 3 = 6`; `#eval` runs it), and
`unfold` opens one level, leaving the recursive call in the goal.

The goal's context lists the parameters as Lean does (measured): those
every call passes unchanged come first, and only if the body uses them
otherwise; then the ones the calls change, in order.

**While loops (BUILT 2026-12-14).** A function with one `while` loop at
its top becomes two definitions: `f.loop`, whose parameters are the
function's parameters then its locals, tests the condition and either
calls itself with the next values or gives the result; and `f`, which
calls it with the first values. The assignments are folded into the
calls' arguments (`sum_to.loop n (total + i) (i + 1)`), in the order
Python runs them, because with `let` Lean's termination goal shows
let-bound copies (`total✝`, `total : Int := ...`, measured). The measure
comes from the same candidates as recursion, over the variables the loop
changes, so `while i < n: i = i + 1` gets `(n - i).toNat`, and
`while i != n` is refused by Lean: i can start above n, where Python
loops forever. A proof about a loop is a proof about its helper, by
`fun_induction`: the induction hypothesis is the loop invariant
(tests/lean/loops.proofs.lean).

Inside the loop the body runs as paths, each keeping its own meaning of
the names, so conditions see the values as Python would at that point:
`if`/`elif`/`else`, `continue` and the body's end call the helper again,
`return e` gives `e`, and `break` goes on with the code after the loop,
under the values at the break. The code after the loop is paths too
(assignments, `if`, each way ending in `return`). `for i in range(a, b, k)` (k a number) starts `i` at `a`, tests
`i < b` (`i > b` for a negative step), moves `i` on by `k` at every next
call, and tries the gap to its end first (`(n + 1 - i).toNat`). Refused,
to stay Python's meaning: changing `i` inside the loop (range ignores it),
changing a name in the end (range reads it once), and using `i` after the
loop (Python leaves it at the last value, or unset). `while i <= n` still
runs at i = n, so the candidates include each gap plus one
(`(n - i + 1).toNat`). The loop's own test gives candidates too: `while a
< b` closes the gap between its sides, so `while j < 3` gets
`(3 - j).toNat`; when nothing proves, the test's gap is the one kept, so
Lean's counterexample is about the test. Loops one after another each get
a helper (`f.loop`, `f.loop2`, ...): the first's exit runs the code up to
the second and calls its helper, with every variable in hand; a `break`
path reaches the same helper. The whole function runs as paths, so a
loop inside an `if` gets its helper there. A helper's variables are the
parameters, then the locals in the order they first got a value.

A loop inside another loop (BUILT 2026-12-23) can't be done the same way:
its helper would have to call the outside loop's when it ends, and that
one calls it, mutual recursion that Lean proves ends only together and
that `fun_induction` doesn't follow. So the inside loop gets a helper for
each variable it changes, `f.loop2.total`, `f.loop2.j`, all with the same
test, paths and measure, each giving its own variable when the loop is
over (at a `break`, as it is there). After the loop the variable means
that helper's call, so the outside loop's next values are written with
them: `f.loop n (f.loop2.total n total i 0) (i + 1)`. A `for` loop's
counter there is the loop's own: it needs a name no variable has yet, and
nothing reads it afterwards. Measured against CPython and p2w like every
translation, three loops deep. The translation turns Lean's unused-variable
warning off (`set_option linter.unusedVariables false`): a helper takes
every variable its loop has, whether that helper uses it or not.
Refused, with the reason: `return` inside an inside loop (it would leave
both at once), and an inside loop that changes what the outside loop's
test reads (no measure proves without the inside loop's invariants).

Still left out: `for` over anything but `range`, and a variable first
given a value inside the loop (Python can't use it if the loop never
runs).

**Induction (BUILT 2026-12-13).** `fun_induction f n` (measured in Lean
4.36.0): one case per branch of `f`'s `if` tree, `case1`, `case2`, ...,
already unfolded. Each lists the theorem's hypotheses that don't mention
the variables `f`'s calls change; those variables renamed (`x✝` when there
is one, else after `f`'s parameters, `a✝ b✝`); the branch's conditions;
one induction hypothesis per recursive call, numbered from the last
(`ih2✝` is for `fib (x✝ - 1)`, `ih1✝` for `fib (x✝ - 2)`), whose premises
are the hypotheses that mention the variables; then those hypotheses. The
goal has `f`'s call replaced by the branch's value, so `omega` usually
finishes. `induction n using f.induct` leaves `f` folded and needs `simp`,
outside the reduced set. Naming the cases (`with | case1 ...`) is left out:
bullets do the same. Products of two unknowns (`n * fact (n - 1) ≥ 1`) are
beyond `omega`, in Lean too.

Limits: a measure outside the candidates (x goes down, or x stays and y
goes down: a lexicographic order) isn't found, and Lean refuses the
function. A function is refused as never finishing only when no call
changes any parameter. `gcd(a, b)` is out of
reach either way: `a % b` with `b` a variable is opaque to Lean's `omega`
too. A measure the student names would cover the first.

## Plan

Each step's gate is a run, not a review.

1. **Translator** (BUILT): `src/lean.rs`; `p2w lean FILE` prints the Lean,
   with each function it did not translate listed and the reason, and each
   divisor that isn't a nonzero number as an obligation. Gate:
   `python tools/lean_diff.py` translates `tests/lean/*.py`, compiles it in
   the pinned Lean (and refuses any other version), and runs every function
   on the same inputs in CPython, p2w and Lean. First run: 13 functions,
   2072 cases, 0 disagree. Swapping in Lean's Euclidean division instead
   makes 56 cases disagree, so the check can fail.
2. **Oracle harness** in WSL, beside Kani: every example and lesson file runs
   through real Lean.
3. **Checker** (BUILT): `src/prove.rs`; `p2w prove FILE` prints what Lean
   would (`trace_state` goal states, `#eval` values) and the errors;
   `--steps` adds the teaching view: the goals after every tactic, and for
   `omega` the facts it used, then either the steps that combine them into
   an impossibility or a counterexample, which is checked against those
   facts before it is shown. Gate: `python tools/lean_prove_diff.py` runs
   real Lean and `p2w prove` on `tests/lean/proofs/*.lean` and on
   `p2w lean first_slice.py` followed by `first_slice.proofs.lean`; the
   verdicts must agree, and where both accept, the output must be identical.
   Now 7 files, 0 disagreements (3 accepted with identical goal states
   and values, 4 rejected by both). Printing `h✝` as `h†` instead
   makes the gate fail at the first differing line.

   Its `omega` matches what Lean's was measured to accept: ∧ ∨ ¬ → ↔ over
   integer (in)equalities and `≠`, a goal starting with ∀, an `if` inside a
   fact or the goal split into its two cases (found when a one-`split`
   proof of `clamp x lo hi ≤ hi` passed in Lean and failed here; now in the
   corpus), `/` and `%` by a positive number (`x / k` is a new whole number
   q with 0 ≤ x − k·q ≤ k − 1, and `x % k` is x − k·q), and anything else
   non-linear (a call, `a * b`, `Int.fdiv`) as an opaque term. It
   eliminates variables with integer tightening, which can fail to decide a
   goal Lean's `omega` proves (it then says so; it never proves what Lean
   would reject, since every proof it accepts is a derivation it shows).
   A counterexample is shown only after it is checked by computing every
   fact at those numbers (so `y % 4` is the real remainder); when the
   elimination finds none, values near 0 are tried (positive first), which
   is how the leap-year claim gets `y = 100`.

   `split`, as measured: the first `if` in the goal is split, and then in
   each case every `if` whose condition is written exactly as a hypothesis
   is replaced by its branch (`c` gives then, `¬c` or `x ≠ y` gives else;
   `0 = b` does not decide `if b = 0`; the earliest hypothesis wins).
   `unfold f at h` works in a hypothesis; `split at h` is not in the
   reduced set (Lean accepts it).

   Known limits, each a case where the checker refuses something Lean
   accepts: definitions that use `let` (`unfold` and `#eval` say so);
   `#eval` of recursion nested more than 2000 calls deep;
   `exact` and `rfl` compare the two sides as written (or compute closed
   terms), where Lean also allows definitional unfolding; goals longer than
   Lean's 120-column line are not wrapped as Lean wraps them.
4. **A Prove panel** in the IDE (BUILT, acornstem-ide `src/prove_panel.rs`):
   the functions in Lean, a box for the student's theorems (kept in the
   browser), the verdict, and the step-by-step view; errors give the
   theorems' own line numbers (`prove::check_theorems`). Its Math view
   (`←`, `=`, `∧ ∨ ¬`, `≤ ≥ ≠`) shows the Python in the notation the Lean
   uses. Checked in Chrome by `e2e_prove_panel`.
5. **Lessons**, on our own examples: `clamp`, leap years, the division table
   above as its own lesson. Each lesson is a folder,
   `tests/lean/lessons/NAME/`: the Python (`NAME.py`) and one `.lean` file
   per page, some meant to fail. `tools/lean_prove_diff.py` checks every
   page after `p2w lean NAME.py`, so each page's verdict is real Lean's.
   `days_in_year` (exercises drafted, returns 365 or 366): run it; "every
   year divisible by 4 has 366 days" and its counterexample, 100; only two
   answers; a 366-day year is divisible by 4 (`unfold … at h`); the
   century rule, with `split`.
   `recursion` (exercises drafted): `fact`; run it; the goal that shows its
   measure goes down; the `n == 0` version refused with n = -1; `rfl`
   can't compute `fact 3 = 6` though `#eval` can; the base case proved.
   `division` (exercises drafted): `halve` and `parity` (`// 2`, `% 2`,
   so Lean's `/` and `%`) and `floor_by` (`a // b`, so `Int.fdiv`): half
   and remainder of 7 and -7; they rebuild n; the remainder is 0 or 1 for
   negative n too; "half of -n is minus half of n" is false (n = 1); and
   the table above, Python's answer beside Lean's own, with `b = 0` giving
   Lean a value where Python stops.
   `clamp` (exercises drafted): run it with `#eval`; a false claim
   (`clamp x lo hi = x`) and its counterexample; the between proof, goal
   state by goal state; the same claim without `h` and the inputs that break
   it; `clamp` leaves x alone; a proof that passes and proves nothing.

## Not in scope

Floats; strings and lists until a lesson needs them; Mathlib; tactics outside
the reduced set; proofs about whole programs rather than functions.

## Prior art

Ideas from published work, credited in NOTICE when built: Hoare's logic for
programs (1969), Dijkstra's weakest preconditions, Farkas' lemma for the
certificates, and Lean's design of a small trusted kernel checking proofs
that tactics construct.
