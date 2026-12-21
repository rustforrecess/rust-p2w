# Differences from CPython

rust-p2w compiles a **subset** of Python. On that subset it aims for the same
*results* as CPython, so what kids learn transfers. A few behaviors differ on
purpose (or pending work) — they're listed here. Unless noted, this describes the
**native (Pico) backend**; the browser (WASM-GC) backend shares the front-end and
semantics but uses the engine's garbage collector (so the cycle note below
doesn't apply there).

The guiding rule: **correct, portable Python behaves identically.** The
divergences below only surface in code that relies on unspecified behavior (e.g.
set ordering) or on features we don't implement yet.

## Sets

Set *values and operations* are faithful: `&` (intersection), `|` (union), `-`
(difference), `^` (symmetric difference), `in`/`not in`, `len`, iteration, and
deduplication all produce the same elements as CPython. `&`/`|`/`^` are also
integer bitwise operators, exactly like CPython (`6 & 3 == 2`).

Differences:

- **Print/`str()` order is sorted (canonical), not CPython's hash order.** When a
  set's elements are homogeneously orderable (all numbers, or all strings), it
  *displays* in sorted order — the canonical written form (`print({3, 1, 2})` →
  `{1, 2, 3}`), which is deterministic (stable answer keys) and reinforces that
  sets are unordered. Mixed-type sets (e.g. `{1, "a"}`) fall back to insertion
  order. This is display only: **iteration order is unspecified** (currently
  insertion order) — don't rely on it, exactly as in CPython. All three paths
  (browser Run/Debug and native) display sorted.
- **Membership and set ops are O(n)** (a small, list-backed set), vs CPython's
  O(1) hashing. Same answers; only matters for large sets, which a teaching
  program on a microcontroller doesn't build. The backing store can be swapped
  for a hash table behind the same ABI if that ever changes.
- **Set members must be immutable, like CPython.** A list, dict, or set can't be
  a set element — it raises a friendly error (`unhashable type … use a tuple`). A
  **tuple** is allowed (tuples are immutable). We don't yet check a tuple's
  *contents*, so `{(1, [2])}` is accepted here though CPython rejects it — a minor
  leniency.
- **An object as a dict key or set member follows Python's rule.** A class
  that defines `__eq__` and no `__hash__` of its own can't be one
  (`TypeError: unhashable type: 'Reading'`), even if a parent class has a
  `__hash__`; a class with both, or with neither, can. `__hash__` is called
  when the object is used as a key, and that is all it is for: with no hash
  table behind a dict (see above), the key is then found by `==` against each
  key already there. So two things differ from CPython. How many times
  `__hash__` runs isn't CPython's count. And `__eq__` may be asked about a
  key CPython would have skipped because the hashes differ: an `__eq__` that
  only works on its own class (`other.number`) fails when the same dict also
  holds a different kind of key.
- **Lists and tuples are ordered item by item**, as in CPython: `<` `<=` `>`
  `>=` between two lists or two tuples, and so `sorted`, `.sort()`, `min` and
  `max` over them (a list of `(score, name)` pairs sorts by score, then
  name). The first pair of items that isn't equal decides; a tie-break
  between things that can't be ordered is a TypeError, in our wording. A
  list against a tuple is a TypeError too.
- **Sets and frozensets have Python's set theory.** The operators need a
  set on both sides, as in CPython: `|` `&` `-` `^` and their in-place forms,
  `==` `!=`, and `<` `<=` `>` `>=` for (proper) subset and superset. The
  methods take anything a loop takes (a list, tuple, range, string, dict,
  iterator, or an instance with `__iter__` such as an ndarray): `.union()`,
  `.intersection()`, `.difference()`, `.symmetric_difference()`,
  `.issubset()`, `.issuperset()`, `.isdisjoint()`, and the in-place
  `.update()`, `.intersection_update()`, `.difference_update()`,
  `.symmetric_difference_update()`. Each takes one argument: where CPython
  also allows several (`a.union(b, c)`), write `a | b | c` or chain the
  calls. `.add()`, `.remove()`,
  `.discard()`, `.pop()`, `.clear()`, `.copy()` work too. A `frozenset`
  is the same thing with nothing that changes it, so it can be a member of
  a set or a key of a dict (sets of sets); a set operation gives the kind
  on its left, and `fs |= x` rebinds the name to a new frozenset. Display
  order is ours (sorted when the members can be ordered), not CPython's
  hash order, which matters most for a set of frozensets: print `sorted`
  or `len` of it.

## Integers

- Typed integers (`x: int`, `def f(n: int)`) are **32-bit and wrap around**
  (matching the hardware), not Python's arbitrary-precision `int`. Dynamic
  (unannotated) ints are full `i32` too — heap-boxed beyond the 30-bit inline
  range, so they never silently truncate, but they still wrap at 2³¹.
- `/` is true division (always a float), `//` floors, `%` follows Python's sign
  rules — all matching CPython.

## Floats

- **Parsing is correctly rounded** (`float("...")` and float literals give the
  same `f64` as CPython, bit for bit), on both backends **since 2026-11-14**.
  Before that this was true natively only: the WASM backend parsed strings
  with a digit-by-digit reader in the guest, so `float("0.3")` was
  `0.30000000000000004` and `float("0.3") == 0.3` was `False` in the browser,
  and `float("inf")` was a ValueError. No probe compared the two. Now the
  host parses (`p2w:float.is_f64` + `.parse_f64`, `rust_p2w::py_parse_float`),
  with CPython's rules: surrounding whitespace, `inf`/`infinity`/`nan` in any
  case, and one underscore between two digits (`1_000.5`); the native
  runtime gained the underscore rule to match.
- **`str(x)` and f-strings work for floats** on both backends (since
  2026-11-14): `str(1.5)`, `f"x is {x}"`, `str([1.5, 2.0])`, and a
  `__str__` that returns `str(self.mm) + " mm"`. On WASM the text comes from
  the host (`p2w:float.fmt_f64`), the same CPython-exact formatter that prints
  floats; before, it was "TypeError: str() of 'float' values isn't supported
  yet" in the browser while native worked.
- **Float formats `f F e E g G %` and a bare precision** (`f"{x:.3e}"`,
  `f"{x:g}"`, `f"{r:.1%}"`, `f"{x:.3}"`) work on the browser and the board
  since 2026-12-04, CPython's text exactly; before, every type but `f`, `d`
  and `s` was refused. `f"{x:.3}"` means three *significant* digits, as in
  CPython (`3.14`); p2w used to read it as `.3f` (`3.142`). The step
  debugger has them too (since 2026-12-04), from the same code.
- **`round(x, n)` and `f"{x:.nf}"` round the exact value** on all three
  surfaces (since 2026-12-04): 2.675 is stored as 2.67499999999999982…, so
  `round(2.675, 2)` is `2.67` and `f"{2.675:.2f}"` is `"2.67"`, as in
  CPython. Before, both computed `nearest(x × 10ⁿ) / 10ⁿ`, and the multiply
  itself rounded 267.4999… up to a tie at 267.5, so they gave 2.68; the
  fixed format also squeezed the scaled value into a machine integer, so
  `f"{1e22:.2f}"` printed `21474836.47` in the browser. Now one routine
  (`src/decimal.rs`, a small exact big integer, no allocation) serves the
  browser's host, the board's runtime and the Stepper, and is checked
  against CPython's own answers (`tests/decimal_cpython.rs`, regenerated
  by `tools/gen_decimal_vectors.py`). `round(x, n)` past the largest float
  raises CPython's `OverflowError: rounded value too large to represent`.
- **Display matches CPython's `repr` exactly** on all three surfaces (browser,
  native, step debugger): the shortest string that round-trips (via `ryu`, with
  round-half-to-even), scientific notation when `decpt <= -4 || decpt > 16`
  (`print(0.00001)` → `1e-05`, `print(10000000000000000.0)` → `1e+16`), a
  trailing `.0` on whole floats, and a two-digit padded exponent. Verified
  bit-for-bit against CPython over 200k values.
- **Scientific-notation literals work**: `1e16`, `1.5e-3`, `2E+8`, `6.02e23`,
  `3.e5`, and underscores in the exponent (`1e1_0`). An exponent makes the
  literal a **float** even without a point (`1e16` is a float, like CPython).
  A bare `e` with no exponent digits isn't consumed, so `1else` still reads as
  `1`, `else`.

## Iteration (since 2026-12-05)

- **`iter()`, `next()`, and `for` over an instance work without exceptions.**
  An instance is gone through via its `__iter__`, which must return an
  iterator as CPython requires (`return iter(self.rows)`); `iter()` of a
  list, tuple, str, dict or set gives one, and a `for` loop uses it up
  lazily, so after a `break`, `next(it)` goes on from there. `next(it)` with
  nothing left is CPython's `StopIteration` (`next(it, default)` gives the
  default). Builtins that walk an iterable (`list`, `sum`, `sorted`, `min`,
  `max`, `any`, `all`, `enumerate`, `zip`, `set`, `tuple`, `str.join`) take
  instances and iterators too.
- **What waits for exceptions** (SUBSET_POLICY.md, under review): a class
  whose own `__next__` ends the loop by raising `StopIteration`, and a class
  with only `__getitem__` (Python goes through it until `IndexError`). Each is
  refused with that reason, not run wrongly. One call `next(obj)` of an
  instance's `__next__` works.
- **A builtin uses up the whole iterator** it is handed. `any(it)` and
  `all(it)` therefore take every remaining item, where CPython stops at the
  one that decides; `next(it)` afterwards differs. (`list`, `sum`, `sorted`
  and the rest use everything in CPython too.)
- **An iterator's repr has no address**: `<list_iterator object>`, where
  CPython writes `<list_iterator object at 0x…>`.

## Reference cycles (native backend only)

Memory is managed by precise reference counting with no garbage collector, so a
**reference cycle leaks** (e.g. a list that contains itself). CPython's cyclic GC
reclaims it. This only affects programs that build self-referential containers —
`rust_p2w::may_form_cycle(source)` reports whether a program is cycle-free (and
therefore leak-free). The browser backend uses WASM-GC and is unaffected.

## Default arguments and `input()` (small, deliberate divergences)

- **A default expression is evaluated per call, not once at `def` time** (both
  backends: compile-time substitution at the call site). For immutable
  defaults — the K-12 norm — this is identical to CPython. For a mutable
  default (`def f(xs=[])`) CPython shares ONE list across calls (the classic
  footgun); we give each call a fresh one. Deliberately kinder; noted for
  honesty.

## Classes (native v1)

Construction, `__init__`, instance attributes, methods, `self`, single
inheritance, `super().method(...)`, and `__repr__`/`__str__` in `print`/`str`
all work (compile-time switch dispatch on a per-instance class id; reference
semantics and leak-freedom are oracle-gated). Differences:

- **An object's attributes are fixed by its class** (since 2026-11-08): its
  class variables, what its `__init__` sets on `self` (including in methods
  `__init__` calls on `self`), and its base's; with `__slots__`, exactly the
  slots, and class variables are read-only through an instance. Setting any other attribute, such as a
  misspelt `self.speeed`, is a compile error with did-you-mean. CPython
  would create the attribute, so this is a subset rule (every accepted
  program is valid Python); it is the rule CPython applies to classes with
  `__slots__`. See `docs/CLASS_LAYOUT.md`.
- **Float fields are stored raw** (since 2026-11-13): an attribute whose
  every assignment in the program is provably a float lives unboxed in the
  object, so `self.x = self.x + self.v` allocates nothing on either backend.
  This is invisible: a field that ever takes an int stays boxed, so nothing
  prints differently. See `docs/CLASS_LAYOUT.md`, step 3.
- **Default display is `<Dog object>`**, not CPython's
  `<__main__.Dog object at 0x...>` (no addresses on a deterministic teaching
  device — CPython's form isn't reproducible anyway).
- **Operator dunders are dispatched**: `__add__`/`__sub__`/`__mul__`,
  `__eq__` (direct, then reflected, then identity — so `!=`, `in`, and
  dict-key lookups all use it, and `obj == 5` is `False` like CPython; a
  list, tuple, dict or set that meets the very same object again takes it
  as equal without asking, also like CPython),
  `__lt__`/`__le__`/`__gt__`/`__ge__`, `__len__`, `__getitem__`. A dunder the
  backend doesn't dispatch (e.g. `__setitem__`) is a clean compile error, as
  is a dispatched dunder with the wrong parameter count. No reflected
  arithmetic (`__radd__`-style) yet: `5 + obj` is a clean runtime error.
- **Class variables work** (instance attrs shadow them; the fallback walks
  the inheritance chain, nearest class first; `c.limit = 3` writes the
  INSTANCE, leaving the class value untouched — all CPython-matching).
  Reading via the class name (`Counter.limit`) isn't supported yet, and in
  the step debugger the values must be simple constants (like function
  defaults). **First-class methods** (`f = d.speak`) stay a clean error:
  "a method isn't a value yet — call it".

## Other gaps (clean errors, not silent differences)

- **f-string format specs** (`f"{x:.2f}"`, width/fill/align, `d`/`s`) work on
  **both** backends with the same compile-time spec parsing (float formatting
  rounds ties-to-even, like CPython); exotic specs are a clean "unsupported
  format spec" error.
- **Tuples** are immutable by convention (lowered to lists internally).
- **`sorted(seq, reverse=True)`** works everywhere — both compiled backends and
  the step debugger (stable, both directions). **`key=` now works on both
  compiled backends** (decorate-sort-undecorate; `key=len` and a
  user-defined one-argument function both work, combined with `reverse=`
  too) — `key=` may name a top-level `def` or one of six arity-1 builtins
  shared by both backends (`len`, `str`, `abs`, `int`, `bool`, `float`; not
  `repr`, which doesn't exist natively yet). **The step debugger doesn't
  support `key=` yet** — `sorted_values`/`sorted_reverse_args` in
  `src/debug.rs` only know `reverse=`, so `key=` there falls through to the
  stepper's generic "this expression isn't in the step debugger yet — use
  Run for that" error (verified: it fails cleanly, not a crash).
- **`list()` / `tuple()` / `dict()`** work: empty (`list()`, `dict()`) or from
  any iterable (`list("abc")`, `list(range(n))`, `tuple(a_set)`). `dict()` is
  empty only — `dict(mapping)` / `dict(pairs)` aren't supported yet (use `{}` or
  a dict comprehension). All forms work on both compiled backends **and** the
  step debugger.
- **Comprehension variables have their own scope** (since 2026-11-13), as in
  Python 3: `x = 5; ys = [x * 2 for x in range(3)]` leaves `x` at 5, and
  using a comprehension's variable after it is a NameError. Before, they
  leaked into the enclosing function, differently on each backend (inside a
  function WASM left the last value and native one past it; at module level
  only native leaked). The shared front end now renames them inside the
  comprehension (`hoist::scope_comprehensions`), keeping Python's rules: the
  first iterable is evaluated in the enclosing scope, and a nested
  comprehension can read the outer one's variables. Error messages still
  name the variable as written.
- **`reversed(seq)`** desugars to the reverse slice `seq[::-1]`, so it works on
  both compiled backends *and* the step debugger (lists, strings, tuples). It
  yields a reversed *copy* rather than CPython's lazy iterator — identical when
  you iterate it, and `print(reversed(xs))` shows `[3, 2, 1]` instead of
  CPython's `<list_reverseiterator …>` (kinder). A `range` isn't sliceable, so
  `reversed(range(n))` needs a list first (`reversed(list(range(n)))`).
- **Starred unpacking** (`a, *rest = xs`) desugars to a temp plus indexed and
  sliced reads, so it runs on both compiled backends and the step debugger.
  With *too few* values and fixed targets on **both** sides (`a, *mid, b = [1]`),
  CPython raises `ValueError`; here the end targets can alias instead of
  erroring (the same length-leniency the plain unpack already has on native).
  Provide enough elements — the common `a, *rest` / `*init, last` forms bind
  exactly like CPython.
- **`lambda` works only as `name = lambda params: expr`** (all backends) — it
  desugars to the equivalent `def`. Any other lambda position (passed inline
  as an argument, returned, stored in a container) is still a friendly,
  specific error. Defaults work (`lambda n, k=10: ...`); blocks/text
  round-trips canonicalize the spelling to `def`.
- **First-class functions (the monomorphic case) work**, on all three
  surfaces: `f = double` then `f(x)`, or passing a function directly as a
  callback argument (`def apply(f, x): return f(x)`, called as
  `apply(double, 5)`), compiles to a direct call — resolved at compile time,
  since a function value may only ever come from directly naming a known
  `def`. A binding that could hold more than one function, or sometimes a
  function and sometimes something else, is a clean compile error, not
  supported yet. Returning a function value, storing one in a container, and
  first-class *bound methods* (`f = d.speak`, below) remain unsupported.
- **Numeric builtins on native:** `abs`, `round` (1- and 2-arg), `sum`, `min`,
  `max`, `sorted` (incl. `reverse=`), `bool()`, and `float()` all work on the
  native backend now (matching the browser), with `min`/`max` over an iterable
  or several positional args and CPython's ties-to-even `round`. `sum()` of floats
  puts back what each addition lost to rounding, as CPython does from 3.12 on
  (`sum([0.1] * 10)` is `1.0`), and takes a number to start from
  (`sum(xs, 10)`, `sum(xs, start=0.5)`); a list or text to start from is refused. `float("1.5")`
  parses through `core`'s correctly-rounded `dec2flt`, so the resulting `f64` is
  bit-identical to CPython on every input. `enumerate`, `zip`, and `range` **as
  a first-class value**
  (`list(range(n))`, `sorted(range(n))`, `for i, x in enumerate(xs)`,
  `for a, b in zip(a, b)`) now work on native too — each materializes to a list
  (of `(index, element)` / paired tuples for enumerate/zip), matching the
  browser. The native and browser backends are now at parity on builtins.
- **Step debugger parity:** the debugger runs slicing, `range`-as-value,
  `sum`/`min`/`max`/`sorted` (incl. `reverse=`)/`round`/`enumerate`/`zip`, tuple
  unpacking (`a, b = …`, `for k, v in …`), and `import math` (`math.pi`/`e`/
  `tau`, every `math` function the compiled backends have) — so `reversed`, starred unpack,
  and `list(range(n))` step cleanly. **Classes and functions** run in the
  step-into / call-stack mode (the mode the IDE uses). The simpler step-over
  interpreter still leaves classes to that mode.
- **File capability** (`open`/`readline`/`read`/`write`/`close`, plus
  `with open(...) as f:`) is a bespoke host capability, not real disk I/O
  — see `HOST_INTERFACE.md`. What backs a name is entirely the host's
  choice and differs **on purpose** across surfaces:
  - **The step debugger (`Vm`)** stages read content via `set_files(...)`
    before a run, and — same run only — a `write()`-then-`close()`-then
    reopen-for-read sees what was just written (committed into the
    staged map at `close()`/`__exit__`). `Vm::file_writes()` still
    surfaces every write-mode file's final content after the run too,
    independent of that in-run commit.
  - **The `p2w check`/`p2w run` CLI reference host** (`src/harness.rs`)
    stays frozen on purpose: writes accumulate but are never fed back
    into a later read in the same run, matching that host's whole
    design (fuel as an instruction count, not wall-clock — no ambient
    filesystem, same reason as no ambient clock).
  - **The browser IDE's Run-mode host** (in the separate `acornstem-ide`
    repo) is expected to behave like the step debugger — mutable,
    read-after-write — since that's an interactive practice surface, not
    a grading oracle.
- **`import`** is `math` and `random`: `math.pi`/`e`/`tau`;
  `sqrt`/`fabs`/`floor`/`ceil`/`trunc`/`exp`/`log`/`log2`/`log10`/`pow`;
  the trig family `sin`/`cos`/`tan`/`asin`/`acos`/`atan`/`atan2`/`hypot`
  (two-argument `hypot` only) and `radians`/`degrees`;
  `random.random`/`randint`/`choice`/`shuffle`/`seed` (seeded, deterministic
  per attempt, bit-for-bit identical across all three surfaces). Both work on
  the browser backend, native, and the debugger, as does `from math import
  ...` for functions and constants (`from math import pi` binds a float
  where the import runs, as in CPython). A variable named `math` or `random`
  shadows the module, like CPython.
  Outside a function's domain (`math.asin(2.0)`, `math.log(-1.0)`,
  `math.sqrt(-1.0)`) it is `ValueError: math domain error`, as in CPython
  before 3.14 (which names the input instead). The transcendentals are correctly
  rounded and come from one source, the CORE-MATH port
  (src/crmath_core.rs), on WASM, native and in the debugger, so all three
  agree to the last bit. CPython uses its platform's maths library, so a
  last digit can differ from a given computer's CPython.
- **Nested functions and closures** work on both backends and in the debugger.
  A nested `def` is **lifted to module level**, and any variable it captures
  from the enclosing function becomes a leading parameter passed at each call
  site (*lambda lifting*). This is exactly equivalent here: functions aren't
  first-class (one can't escape its enclosing call) and there's no `nonlocal`
  (an inner function can't rebind an outer local), so capture is always
  read-only and never outlives the call — no closure objects or GC needed.
  Capture semantics match CPython, including seeing a rebind made after the
  `def` (`x = 1; def s(): return x; x = 2; s()` → 2) and sharing a captured
  container (mutating through it shows). Captures thread through depth and
  through calls to capturing siblings.
  Two limits: function names must be unique across the program (no shadowing),
  and if a nested function must pass a capture along to a sibling but has its
  own same-named local, that's a clean error rather than a silently wrong value.
  Functions and methods read module globals on both backends: natively,
  any module name a function reads lives in an LLVM global rather than on
  `main`'s stack (since 2026-11-08).
- **`global`** works on both backends and in the step debugger (since
  2026-11-08): assigning a declared name in a function, method or nested def
  sets the module variable, including as a `for` variable or an unpacking
  target, and a function may create the module variable. CPython's
  compile-time errors are reproduced with its wording (a parameter that is
  also global, a use or assignment before the `global`, an annotated global).
  A function that assigns a module name *without* `global` and reads it first
  is CPython's UnboundLocalError at run time; the `unbound_local` lint names
  it before the program runs, and the debugger reports CPython's message.
  `nonlocal` is not supported.
- **Not yet implemented on native:** generators, `*args`/`**kwargs`,
  exceptions. These are rejected with a clear "not in the native backend yet"
  message rather than miscompiling.

## What's faithful

For completeness, the supported subset matches CPython on: int/float arithmetic
and comparisons, strings (`+`, indexing, slicing, `in`), f-strings (incl.
format specs), lists (incl. `list[int]`/`list[float]`), dicts, sets
(values/ops/methods — see the Sets section for the display note), tuples
(incl. as set elements), control flow, the **conditional expression**
(`a if cond else b` — right-associative, only the taken branch evaluated),
classes (v1 — see above), functions + recursion + default arguments + keyword
arguments, **sequence repetition** (`"=" * 40`, `[0] * n`, either order;
`n <= 0` gives an empty copy), the **`list()` / `tuple()` / `dict()`
constructors** (see the note below), `for`/`while`, **list, dict, and set
comprehensions** (nested,
filters, `range`, tuple targets), tuple unpacking (incl. **starred** — `a, *rest = xs`, `*init, last = xs`,
`a, *mid, b = xs`; see the note below), **chained assignment**
(`x = y = value` — value evaluated once, all names bound to it), **`del`** of a
list/dict item (`del xs[i]`, `del d[key]` — deleting a whole variable isn't
supported), `str()`, `len()`,
`input()`, and `print()` (**multiple arguments** — space-separated, one
trailing newline — on all backends) — all gated by the CPython differential
oracle
(`tools/native_run.sh`), which also requires leak-freedom (`live == 0`).
