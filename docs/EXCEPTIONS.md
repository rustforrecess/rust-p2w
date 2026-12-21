# Exceptions: what `try` / `except` means in p2w

**Status (2026-12-17): `try`, `except`, `else`, `finally` and `with` work on
native, in the browser and in the step debugger.** An error doesn't know its
line yet. This is step 1 of the review in `SUBSET_POLICY.md` ("Reviewed 2026-12-07"). Step 2
is `tests/exceptions/`: the rules as programs, with CPython's output.
Step 3 is "The Wasm exceptions spike" below.

The rule behind every section: **a program p2w accepts does what CPython
does.** Where that is too much, p2w refuses the program at compile time. It
never runs it with a different meaning. The exceptions to that rule are
listed under "Where p2w differs".

"Measured" means run on 2026-12-15: in CPython 3.12.10 and 3.14.2, in the
browser backend (`p2w run`, wasmtime) and in the native backend (clang and
the real runtime).

## The forms

```python
try:
    reading = int(text)
except ValueError as e:
    print("not a number:", e)
except (KeyError, IndexError):
    reading = 0
else:
    print("read", reading)
finally:
    print("done")
```

- `try` with one or more `except` clauses, or with `finally`, or both.
- `except Name`, `except Name as e`, `except (Name, Name)`,
  `except (Name, Name) as e`.
- `else`, only after at least one `except`.
- `raise` alone, inside an `except` clause.
- Allowed anywhere a statement is, nested to any depth.

## Which errors can be caught

### The classes

One table holds each class and its parent, and `raise` and `except` both
read it. It is `CLASSES` in `src/messages.rs`. The parents are
CPython's (measured).

| Class | Parent | Catches |
|---|---|---|
| `ArithmeticError` | `Exception` | its children |
| `ZeroDivisionError` | `ArithmeticError` | dividing by zero |
| `OverflowError` | `ArithmeticError` | `round()` too large; not whole-number overflow (below) |
| `LookupError` | `Exception` | its children |
| `IndexError` | `LookupError` | a position past the end |
| `KeyError` | `LookupError` | a missing key |
| `ValueError` | `Exception` | `int("x1")`, unpacking the wrong number of values |
| `TypeError` | `Exception` | the wrong kind of value |
| `AttributeError` | `Exception` | a missing attribute |
| `NameError` | `Exception` | a variable used before it has a value |
| `OSError` | `Exception` | its children |
| `FileNotFoundError` | `OSError` | `open()` of a missing file |
| `RuntimeError` | `Exception` | its child, and your own `raise` |
| `NotImplementedError` | `RuntimeError` | your own `raise` |
| `AssertionError` | `Exception` | nothing: it can't be named in `except` (below) |
| `EOFError` | `Exception` | `input()` with no input left |
| `StopIteration` | `Exception` | `next()` with nothing left |

- A clause catches its class and every class below it.
- `Exception` can be raised but not named in `except`, so nothing catches
  `raise Exception("...")`.
- `AssertionError` can be raised but not named in `except` either. It is
  what a broken contract raises (docs/CONTRACTS.md), and a broken contract
  is a mistake to fix: catching it would hide the one report that says
  where.
- `assert test, "words"` is `if not test: raise AssertionError("words")`,
  and the parser makes exactly that of it, so the message is only worked
  out when the test fails. `assert (test, "words")` is refused: the
  brackets make one tuple, which always counts as true, so it could never
  fail.
- `NameError`, `StopIteration` and `EOFError` are new to the table.
  `except` accepts them; `raise` refuses them.
- The table must be able to grow while a program compiles: `class
  Jammed(Exception): pass` is the likely next step, and would also give
  NumPy's `LinAlgError` its name.
- `ConnectionError`, `TimeoutError` and `PermissionError` (parent `OSError`)
  and `json.JSONDecodeError` (parent `ValueError`) join with the modules
  that raise them (docs/AUTOMATION.md, and "Errors from the host" below).
- A class name in `except` is fixed when the program compiles. A program
  that defines its own `ValueError` can't also use the name in `except`.

### The layers

`ERROR_CODES.md` gives every runtime error a layer, and the layer decides:

| Layer | Catchable | Why |
|---|---|---|
| `Python` | yes, as the class in the table | CPython raises it too |
| p2w only: `arith.int-overflow`, `iter.needs-exceptions`, `type.packed-element` | no | CPython runs these programs without an error |
| subset refusal: `type.str-unsupported`, `type.method-as-value`, `type.pow-fractional`, `arith.pow-complex`, `type.update-pairs`, `type.set-one-argument` | no | CPython runs these too |
| internal | no | a bug in p2w |
| an address outside the program's allow-list | no | CPython has no allow-list, and trying again never helps (rule 32) |
| out of memory, calls nested too deep, out of fuel, the Stop button | no | the program can't be relied on to continue |

**An error that can't be caught stops the program at once.** It prints its
message as today. No `except`, `else`, `finally` or `__exit__` runs.

`arith.int-overflow` prints `OverflowError: ...`, but `except OverflowError`
does not catch it. In CPython `2147483647 + 1` is just a bigger number
(measured), so a handler that ran here would be a path CPython never takes.

## How it runs

Each rule is CPython's behaviour, measured, unless it says "refused". The
numbers are for the oracle programs of step 2.

**Choosing a handler**

1. Clauses are tried in order and the first match runs, even if a later one
   is more exact.
2. `else` runs only if the `try` body reached its end. `return`, `break` or
   `continue` in the body skips it.
3. The clauses guard only the `try` body. An error in `else` or in a handler
   is not offered to the clauses beside it.
4. An error no clause matches carries on outward, through function calls,
   to the next enclosing `try`.

**What an error holds**

Not a rule a program can see, but every backend keeps to it. An error is its
class, its message code, the values that fill the message, and the line that
raised it. The text is made only when something prints it. So raising needs
little memory on the Pico, and a message can be translated later. The line
is the one that first failed: `raise` alone and `finally` don't change it,
and an uncaught error reports it. Today `p2w run` reports no line at all.

**`as e`**

5. `e` can be printed, passed to `str()`, or put in an f-string. Any other
   use is refused, including `repr(e)`, `e.args`, storing it and passing it
   to a function.
6. Its text is what p2w prints after `Name: `. For `KeyError` that is the
   key's `repr()`, so `print(e)` shows `'lunch'` with its quotes. With no
   message it is empty.
7. CPython deletes `e` when the clause ends, even if `e` had a value before
   the `try`. So `e` belongs to its clause: using that name for anything
   else in the same function is refused. Other clauses may use it as their
   own error name.

**Raising again**

8. `raise` alone repeats the error of the `except` clause it is written in,
   even after another error was raised and handled inside that clause.
9. `raise` alone is refused anywhere else: outside a clause, in a function
   defined inside one, or in a `finally` inside one. CPython allows it in a
   function the handler calls, which can't be checked by reading the code.
10. A new error raised in a handler replaces the old one.

**`finally`**

11. It runs exactly once on every way out: reaching the end, a handled
    error, an error on its way outward, `return`, `break` and `continue`.
12. The value in `return value` is worked out before `finally` runs.
    Giving the variable a new value in `finally` doesn't change it;
    changing the list it names does.
13. An error raised in `finally` replaces one already on its way out.
14. `return`, `break` or `continue` that leaves a `finally` is refused: in
    CPython it silently discards the error, and 3.14 warns about it. A
    `break` whose loop is inside the `finally` is fine.

**An uncaught error**

15. Every `finally` and `__exit__` on the way out runs first. Then the
    message prints once, and the program stops.

**What has already happened stays**

16. Nothing is undone. Earlier changes to variables, lists and dicts
    remain, and text already printed remains: `print("a", x)` has printed
    `a ` when `x`'s `__repr__` raises.
17. An assignment whose right side raises leaves the old value. Unpacking
    the wrong number of values assigns none of them. In `a, xs[5] = 1, 2`,
    `a` is assigned before `xs[5]` raises.
18. A list, dict or set operation that raises leaves its container as
    CPython does. A failed `sort()` leaves the list as it was. CPython did
    in both cases measured, but doesn't promise to.

## `with`

The parser makes a `with` into a `try`/`finally` whose body notes whether an
error came out (`Parser::with_stmt`). It means what CPython means:

19. `__exit__` runs exactly once on every way out of the body: the same list
    as rule 11, and in the same order around `return value`.
20. If `__enter__` raises, `__exit__` does not run.
21. An error raised in `__exit__` replaces the one on its way out.
22. `__exit__`'s three arguments are `None` when there was no error and not
    `None` when there was. The only use allowed is `is None` or
    `is not None`; anything else is refused.
23. In CPython a true result from `__exit__` hides the error, whatever it
    was. That is `except Exception: pass` in another form, so `__exit__`
    may return only nothing, `None` or `False`.

Rules 22 and 23 refuse some programs that compiled before.

## An error in a callback

A callback is a function the host calls: `every`, `on_frame`, `on_click`,
`on_tilt`, `on_tag`.

24. An error the callback doesn't catch **stops the whole program**: the
    message prints once and no callback runs again, on every target.
25. An error in the main program stops it before any timer starts.
26. A `try` around `every(...)` guards the registration, not the later
    calls.
27. When an error stops the program, its host makes it safe first, then
    reports, then decides about restarting: "When a program stops" below.

Today the targets disagree. A board halts at the first error. The IDE
discards the failure (`let _ = d.call1(...)` in `acornstem-ide/src/runner.rs`)
and calls the callback again, so a broken `on_frame` prints its error on
every frame. `docs/AUTOMATION.md` had said an error ends only that callback;
stopping is safer, because the callback may have left its variables half
changed. A program that should survive an error catches it.

## How native carries an error out

Built 2026-12-17.

- **Raising asks one question: is anything catching?** A counter goes up on
  entering a `try` and down on leaving it. At 0, raising makes the program
  safe, prints and stops there, as today, and never returns. So a program with
  no `try`, and any code not running inside one, needs no checks and compiles
  as it does now. Above 0, raising fills in the current error and returns.
- **In the runtime, an error is a Rust `Result`.** Each function that can fail
  returns `Err`, and `?` passes it up. The function that stopped the program
  is gone, so a place that was missed doesn't compile. That is what makes
  changing about 150 places safe. What can't be caught (out of memory,
  whole-number overflow, refusals) still stops the program directly.
- **At the edge to compiled code**, a failed call returns 0, which is no
  value's word. A call that returns a raw int or float, or nothing, is checked
  through the current error instead.
- **Compiled code checks a call only where an error can come back**: in a
  `try` body, and in functions that code running in one can reach. On an
  error it releases what it holds and goes to the handler, or returns 0.
- **The current error** is in fixed memory, not on the heap.
- **The checks are added by a pass over the finished function**, not by each
  of the 130 or so places that emit a call. One table says, for each runtime
  function, whether it can fail, which arguments it takes over, and whether
  its result is ours to release. From that the pass works out what is held at
  every call, adds the check, and releases exactly that on the way out.
- **The test makes every call fail.** `P2W_INJECT=1 tools/native_run.sh` runs
  each program again and again, failing a different call each time. Whatever
  fails, nothing may be leaked or released twice.
- **A `try` body is a region** of the finished function, between two marks. A
  call that fails in it releases what the region took and goes to the
  handlers, which can still read the function's variables. So nothing in a
  `try` body rewrites a list in place, nor does anything that changes a
  module's variable.
- **`finally` is there once.** Each way out of the body writes down where it
  was going, runs it, and carries on from there.
- **`raise` alone and `finally` keep the error on the stack**, 18 words of it.

What it costs on the Pico 2 (a robot program of 56 lines, two wheels and a
log, flash in bytes):

| | Whole image | The program's own code |
|---|---|---|
| no `try` | 129,948 | 5,149 |
| the same with a `try` around the loop's body | 135,548 | 8,497 |

Nearly every function is reached from that `try`, so this is close to the
worst case: each call in those is followed by a check, and each function gets
an exit that releases what it holds. On a desktop computer a loop of small
calls runs about 5 to 25% slower inside a `try` (three runs, noisy). A program
without `try` has none of this code.

## When a program stops

An error nothing caught, or one that can't be, ends the program. What happens
next is its host's decision, never the runtime's, and every host does three
things in this order:

| Host | 1. Make it safe | 2. Report | 3. Start again? |
|---|---|---|---|
| a web page | stop timers and animation | show the message | when the student presses Run |
| a server or hub | drop the request | log it | yes, a new copy |
| a robot | motors off | send the message | only when a person presses reset |

- **Safe comes before the message.** The Pico's serial line takes about
  0.09 ms a character, so a robot would drive on for 9 ms through a hundred
  letters.
- **A robot never restarts by itself** (decided 2026-12-16). It could drive
  off while someone reaches for it. The cost is that a bug nobody catches
  ends a match.
- The runtime calls `p2w_host_make_safe`, prints, then calls
  `p2w_host_stopped`, which never returns. Every host that links the runtime
  supplies both. A component has nothing to make safe, and its second call is
  a trap, which is how its own host hears. The browser backend prints and
  traps, and the IDE is the host.
- A hardware fault on the Pico, such as the stack running out, goes the same
  way.

**`try` can't catch everything.** `while True: pass` raises nothing, so no
handler and no `make_safe` ever runs. Only a timer outside the program can
end it: a watchdog on a robot (docs/ROBOT.md, "The arbiter"), a fuel or time
limit on a server. A page has neither today, so such a loop freezes it.

**For `try` on a board to keep its timing:**

- Leaving a function with an error is a check and that function's releases:
  no search, no tables. How long a release takes depends on the size of what
  is released, so a large list is the part without a fixed bound.
- Raising an error takes no memory from the heap. The current error has its
  own fixed space, so running out of memory can't break error handling, and
  its text is made only if something prints it.
- Time spent in `except` and `finally` counts towards a handler's time
  (docs/TIMING.md). A handler that catches an error and tries again without
  end is late like any other, and has to be reported as late.

## Errors from the host: WASI 0.3

WASI has no exceptions. A WASI 0.3 function that can fail returns
`result<T, error-code>`, and the component model turns a Wasm exception that
reaches a component's edge into a trap (Canonical ABI,
`call_and_trap_on_throw`). It leaves each language to map `result` to its
own exceptions. This is p2w's mapping, from the WIT of release 0.3.0; the
file and HTTP error lists are the same in 0.3.3.

28. **No exception crosses the edge of a component, in either direction.**
    Inside the program an error is an exception; at the edge it is a
    `result` or a trap. Components are built by the native backend, whose
    errors are a flag and a return, so they contain no Wasm exceptions.
    Only the browser backend uses those, and its module is not a component.

**Calling the host**

29. An `error` result raises a Python error at the call, catchable like any
    other.
30. A result that arrives later, as `future<result<...>>` beside a stream,
    is waited for by the call that uses the stream. If it is an error, that
    call raises. A reply that was cut short is never returned as if it were
    whole.
31. `wasi:filesystem` and `wasi:cli` name a POSIX error for almost every
    code, or share the name of one that does. The class is the one CPython
    gives that POSIX error, measured for each:

    | WASI code | Class |
    |---|---|
    | `no-entry` | `FileNotFoundError` |
    | `access`, `not-permitted` | `PermissionError` |
    | `exist` | `FileExistsError` |
    | `is-directory` / `not-directory` | `IsADirectoryError` / `NotADirectoryError` |
    | `pipe` | `BrokenPipeError` (parent `ConnectionError`) |
    | `already`, `in-progress` | `BlockingIOError` |
    | `interrupted` | `InterruptedError` |
    | every other code, and `other` | `OSError` |

32. `wasi:http` codes have no POSIX names, so this table is p2w's choice:

    | WASI code | Class |
    |---|---|
    | `DNS-timeout`, `connection-timeout`, `connection-read-timeout`, `connection-write-timeout`, `HTTP-response-timeout` | `TimeoutError` |
    | `connection-refused`, `connection-terminated` | `ConnectionError` |
    | `HTTP-request-denied`, `destination-IP-prohibited` | none: it stops the program |
    | every other code, and `internal-error` | `OSError` |

    So `except OSError` catches every network failure. A blocked address is
    not one: if it were caught, a display would say "offline" when someone
    has to fix the address or the list. It can't be caught, and says: "This
    program isn't allowed to reach `example.com`. Ask your teacher to add it
    to the list." A reply such as
    "404 not found" is a successful `result` in WASI. Whether `http.get`
    raises for it is decided with the `http` module.
33. A code p2w doesn't know becomes `OSError`. The text WASI attaches to
    `other` and `internal-error` is not shown as the message: WASI says not
    to depend on it.
34. A class joins the table in "The classes" with the first module that can
    raise it.

**Being called by the host**

35. An uncaught error in an export declared with a `result` becomes its
    `error` case, after every `finally` and `__exit__` has run. The error is
    handed to the caller, as it is between two functions, and the program
    can be called again. For `wasi:cli/run`, whose `result` carries nothing,
    the message is printed first.
36. An uncaught error in any other export prints its message and traps. This
    is rule 24: a callback's host has nowhere to receive the error.
37. An error that can't be caught always traps, even where the export has a
    `result`. After a trap nothing in the same `Store` can be entered again,
    the component's neighbours included, so the host starts a new one.

**Both targets**

38. A board has no WASI, and a page's own functions aren't WASI either, so
    their host modules report failures with the same codes and go through the
    same tables. Without that, `except TimeoutError` would work in one place
    and not another. No host function reports a failure by throwing: one that
    throws a JavaScript error into the program goes past every `except`
    (measured in the spike), so the page's glue catches it and returns a code.
39. `except`, `else` and `finally` bodies, and any `__exit__`, count when
    the compiler works out what a program can reach. A host call made only
    in a handler still appears in `capabilities()`, and still makes its
    export `async` if the call is.

Today's code has two gaps. `open()` gets only `-1` from the host, so every
failure reads as `FileNotFoundError`; it needs a code. And `WitType` in
`src/component.rs` has no `result`, so every export falls under rule 36
until one is added with the first 0.3 interface.

## One `try` for a page, a component and a board

The same program runs in three places, built two ways:

| Runs as | Built by | Raising an error | Not caught |
|---|---|---|---|
| a page's program | browser backend | throws one Wasm tag | prints, then traps |
| a component (a page's activity, a server) | native backend, wasm32 | sets the pending error and returns | rule 35 or 36 |
| a board | native backend, Arm, RISC-V or Xtensa | sets the pending error and returns | motors off, prints, waits for reset |

So that they can't drift apart, only the third column differs:

- **One class table**, in the order that makes a class and everything below
  it one range. Both backends and the Stepper read it.
- **One error**: class, message code, values and line ("What an error
  holds").
- **One front-end pass** turns `try`, `with`, `else` and `finally` into one
  small form: a body, the class ranges it catches, and what runs on the way
  out. A backend has to know only how to raise, how to leave a function with
  an error, and how to catch one.
- **One table from a host's error code to a class** (rules 31 and 32), used
  for a WASI `result`, a page's host function and a board's alike.

### What the standards say

Checked 2026-12-16, so that this doesn't have to change later:

- **Core Wasm:** exception handling is finished and part of Wasm 3.0.
  `try_table` is the standard form. The older `try` / `catch` instructions are
  a legacy form some browsers still run, and p2w never emits them.
- **Component model:** errors cross as `result`; no proposal to let
  exceptions cross is open. `error-context` is still gated, and is for
  debugging only: a program may not depend on what it says. So the class of
  an error must never travel in one.
- **JavaScript and components:** in the proposed JavaScript interface, an
  imported function that throws gives an `error` result if it is declared
  with one, and traps if not. An export's `error` is thrown to JavaScript.
  Both match rules 29 and 35.
- **After a trap** the whole `Store` is locked. A later feature, "blast
  zones", would let a host survive a trap in one part. Rule 37 stays right
  either way.

## What the compiler checks

- **A variable set in the `try` body** may have no value in a handler, in
  `finally`, or after the statement. The existing "may not have a value"
  checks treat the body as if it could stop before any of its lines.
- **Types:** in a handler, a variable can have any type it had anywhere in
  the `try` body.
- **A function that must return:** a `try` counts as returning if every
  handler does and either the body or the `else` does, or if `finally`
  always raises.
- **A clause that can never run**, such as `except KeyError` after
  `except LookupError`, is a teaching warning. CPython runs the program the
  same way, so it isn't refused.

## What is refused, and what it says

| Program | Message |
|---|---|
| `except:`, `except Exception:`, also inside a tuple | Which error do you expect here? Name it, like `except ValueError:`. Catching everything would also hide mistakes you didn't expect. |
| `except AssertionError:` | This error means a promise in the program was broken. Fix the line it names; catching it would hide the mistake. |
| a handler that is only `pass` | If this goes wrong, your program will carry on as if it had worked. Show a message, use another value, or try again. |
| `except MyError:` | `MyError` isn't one of Python's built-in errors that `except` can use here. (with "did you mean" when one is close) |
| `except ValueError, KeyError:` | To catch either error, put them in brackets: `except (ValueError, KeyError):`. |
| `raise` outside a clause | `raise` on its own repeats the error being handled, so it only works inside `except`. Name an error, like `raise ValueError("too big")`. |
| `raise e` | To raise the same error again, write `raise` on its own. |
| `e.args`, `x = e`, `f(e)` | `e` is the error itself. To use its message, write `str(e)`. |
| `e` used for anything else in the function | Python throws `e` away when this `except` ends. Give the error a name you don't use anywhere else. |
| `return` in `finally` | A `return` here would hide any error that is on its way out. Put it after the `try`. |
| `return True` in `__exit__` | This would hide every error in the `with` block. Use `try` and `except` to handle the one you expect. |
| `except*`, `raise ... from ...` | not supported |

All are valid Python, so each is a `not-supported` refusal, never a syntax
error. `except ValueError, KeyError:` is valid only from Python 3.14.

## Where p2w differs

### The words of a message

The class always matches CPython's. The words often don't: p2w's are
written for students, and CPython's change between versions. So `print(e)`
can show different text in the two, and a program should not compare
`str(e)` with fixed words.

Of the errors measured, the text differs from both CPython versions for
codes 101, 102, 107, 109, 110, 113, 122, 126, 127, 128, 130, 132 and 134,
and for some cases of 121 (tuples, assigning), 131 (`0 ** -1`) and 136
(text). Code 106 matches only 3.12. The rest of 131 matches 3.14; in 3.12
only `/` between whole numbers does.
Native also prints different words from the browser for 113, 115, 116, 135
and 140, where it doesn't know the class or attribute name.

An oracle program may print `e` only for its own `raise`, or for an error
whose text is the same in CPython 3.12, 3.14 and both backends.

`NameError` is the one difference in class: CPython raises
`UnboundLocalError`, its child, for a local variable. `except NameError`
catches both.

### Errors CPython raises and p2w doesn't

One is left: a dict that grows while a loop goes over it. CPython raises
`RuntimeError`; p2w carries on. An `except` around it would never run.

The others measured on 2026-12-15 were fixed first, since each would have
made an `except` that looks right do nothing: a variable with no value, the
math errors, `int()` of infinity, shifts, unhashable keys, `split("")` and
the end of `input()`.

### Errors with no class

A handler needs a class to match. Every error a program can cause now has
one, in `src/messages.rs`. What is left in `runtime/src/lib.rs` as plain text
is out of memory, and checks that only a bug in the compiler could fail.

Native can't always name the method's class or the operator, so its words
are sometimes more general than the browser's; the class is the same.

`open(5)` is a TypeError here. CPython takes the number as a file that is
already open.

## The Wasm exceptions spike

`tools/spikes/wasm_exceptions/` is what the browser backend would emit for
`try`, written by hand. Run 2026-12-15 under wasmtime 50.0.3 (fuel on, both
garbage collectors), Chrome 159, Firefox 162 and WebKit 27.2 (Playwright's
build: Safari's engine, not Safari). Every check passed in all of them:

- **One tag carries every error**, as a struct of class, message code, value
  and line. It arrives intact through calls.
- **`try_table` catches that tag only**, with no `exnref` and no
  `catch_all`. `raise` alone and `finally` throw the same struct again, and
  the line stays the first one.
- **Nothing else is caught:** a trap, a division trap, recursion too deep, a
  failing host call, and (wasmtime only) running out of fuel all go past the
  handler. That is the rule for errors that can't be caught, with no code
  written for it.
- **A class test is one range comparison.** Classes are numbered so that a
  class and everything below it are consecutive.
- **An uncaught error is caught at the entry point** (`_start` and
  `__dispatch`), which prints it and then traps. `finally` blocks have run
  by then, so rule 15 holds.

Time for each, on one desktop computer:

| | wasmtime | Chrome | Firefox | WebKit |
|---|---|---|---|---|
| a call, no `try` | 6 to 8 ns | 5 ns | 5 ns | 2 ns |
| the same inside a `try` | 9 ns | 4 ns | 7 ns | 1 ns |
| an error raised and caught | 0.7 to 0.9 µs | 0.2 µs | 9 µs | 1.6 µs |

So a `try` that doesn't fail costs almost nothing, and one that does is cheap
enough for a retry or a bad reading. It is too slow to end every loop with:
`for` must keep stopping without an exception.

A program without `try` needs none of this and compiles as it does today. A
browser older than Wasm exceptions can't load a program with `try`, so the
IDE must check first and say so.

Not tested: Safari itself, or an iPad. `run.sh` says how to open the page on
a device.

## Decided 2026-12-15

The review left these open, or they change something already written down:

1. An uncaught error in a callback stops the program (rule 24), where
   `docs/AUTOMATION.md` had it end only the callback.
2. `finally` is in the first version, with jumps out of it refused
   (rule 14).
3. `e` is only its text (rule 5) and its name is reserved (rule 7).
4. `__exit__` can't hide an error (rule 23).
5. A `finally` does not run for an error that can't be caught, whole-number
   overflow included.
6. The errors p2w never raised are fixed before `try` ships (done
   2026-12-16, but for one; see "Errors CPython raises and p2w doesn't").
7. `input()` raises `EOFError` when there is no input left (built: without
   it, asking again until `int(input())` works would never end), and
   `AssertionError` can't be caught.
8. A host makes a stopped program safe before it prints, and a robot waits
   for a person (2026-12-16).
9. The `wasi:http` table (rule 32), which has no CPython answer to copy. A
   blocked address stops the program.
