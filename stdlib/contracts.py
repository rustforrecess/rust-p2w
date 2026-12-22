"""Contracts (docs/CONTRACTS.md): what a function needs, what stays true
round a loop, and `implies`.

One file, two worlds, like units.py. Each message is written once, in the
`..._failed` functions, which both p2w and CPython run. A contract's facts
(the function, the condition's text, the line, the variables it reads) are
known while compiling, so p2w's front end (src/contracts.rs) turns
`requires(n >= 0)` into `if not (n >= 0): requires_failed(...)` with those
facts written in, and the values turned into text only when it fails.
CPython runs `requires` itself, which finds the same facts by reading the
calling frame. The functions under "CPython only" are dropped by p2w, as
robot.py's stand-ins are; a test keeps that list in step with this file.
"""


def requires_failed(
    function: str, text: str, line: int, names: list[str], values: list[str]
) -> None:
    raise AssertionError(
        "`"
        + function
        + "` needs "
        + text
        + _values(", but was called with ", names, values)
        + " (line "
        + str(line)
        + ")."
    )


def invariant_failed(
    loop_line: int, text: str, line: int, names: list[str], values: list[str]
) -> None:
    raise AssertionError(
        "the loop on line "
        + str(loop_line)
        + " should keep "
        + text
        + _values(", but ", names, values)
        + " (line "
        + str(line)
        + ")."
    )


def decreases_failed(loop_line: int, text: str, line: int, before: int, now: int) -> None:
    start = "the loop on line " + str(loop_line) + " should "
    end = " (line " + str(line) + ")."
    if now < 0:
        raise AssertionError(
            start + "keep " + text + " at 0 or more, but it is " + str(now) + end
        )
    raise AssertionError(
        start
        + "make "
        + text
        + " smaller each time round, but it went from "
        + str(before)
        + " to "
        + str(now)
        + end
    )


def ensures_failed(
    function: str,
    text: str,
    line: int,
    result: str,
    names: list[str],
    values: list[str],
) -> None:
    raise AssertionError(
        "`"
        + function
        + "` promised "
        + text
        + ", but returned "
        + result
        + _values(" for ", names, values)
        + " (line "
        + str(line)
        + ")."
    )


def _values(joiner: str, names: list[str], values: list[str]) -> str:
    out = ""
    for i in range(len(names)):
        lead = joiner if i == 0 else ", "
        out = out + lead + names[i] + " = " + values[i]
    return out


def implies(a, b):
    """a -> b: true unless a holds and b doesn't."""
    return (not a) or b


# CPython only -------------------------------------------------------------
# p2w drops these (CPYTHON_ONLY in src/contracts.rs): it has rewritten every
# contract into a test and a call of the functions above before this file
# is spliced, so nothing calls them there.


def requires(condition):
    """What a function needs from its caller, checked at its first lines."""
    if not condition:
        frame, call, text, _, _ = _site()
        names = _names(call)
        values = _read(frame, names)
        requires_failed(frame.f_code.co_name, text, frame.f_lineno, names, values)


def invariant(condition):
    """What stays true each time round a loop, checked each time round."""
    if not condition:
        frame, call, text, loop, _ = _site()
        names = _names(call)
        values = _read(frame, names)
        invariant_failed(loop, text, frame.f_lineno, names, values)


def decreases(measure):
    """What shrinks each time round a loop, and never goes below 0: checked
    each time round against its value the time before. The value is kept
    for the frame and the line, and `_watch` forgets it when the frame runs
    a line outside the loop, so a loop that starts again starts fresh."""
    frame, call, text, loop, loop_end = _site()
    kept = _watch(frame.f_code).setdefault(frame, {})
    before = kept.get(frame.f_lineno)
    if measure < 0 or (before is not None and measure >= before[0]):
        last = 0 if before is None else before[0]
        decreases_failed(loop, text, frame.f_lineno, last, measure)
    kept[frame.f_lineno] = (measure, loop, loop_end)


def _watch(code):
    """The measures kept, by frame; and ask Python (sys.monitoring, 3.12) to
    report each line `code` runs and each return from it."""
    import sys

    kept = sys.modules[__name__].__dict__.setdefault("_measures", {})
    monitoring = sys.monitoring
    tool = 4
    if monitoring.get_tool(tool) is None:
        monitoring.use_tool_id(tool, "contracts")
        monitoring.register_callback(tool, monitoring.events.LINE, _ran_line)
        monitoring.register_callback(tool, monitoring.events.PY_RETURN, _returned)
    events = monitoring.events.LINE | monitoring.events.PY_RETURN
    monitoring.set_local_events(tool, code, events)
    return kept


def _ran_line(code, line):
    import sys

    frame = sys._getframe(1)
    kept = sys.modules[__name__].__dict__["_measures"].get(frame)
    if kept:
        for at in list(kept):
            if line < kept[at][1] or line > kept[at][2]:
                kept.pop(at)


def _returned(code, offset, value):
    import sys

    sys.modules[__name__].__dict__["_measures"].pop(sys._getframe(1), None)


def ensures(promise):
    """What a function promises about its result, as a decorator:
    @ensures(lambda n, result: result >= 0)."""

    def decorate(function):
        from _contracts_wrap import wrap

        return wrap(promise, function)

    return decorate


def _site():
    """(frame, the condition's ast node, its source text, the loop's first
    and last lines) for the contract call two frames up: the caller of
    requires/invariant/decreases."""
    import ast
    import linecache
    import sys

    frame = sys._getframe(2)
    code = frame.f_code
    position = list(code.co_positions())[frame.f_lasti // 2]
    source = "".join(linecache.getlines(code.co_filename))
    tree = ast.parse(source)

    def visit(node, loop):
        if isinstance(node, ast.Call):
            here = (node.lineno, node.end_lineno, node.col_offset, node.end_col_offset)
            if here == position:
                return node, loop
        inner = node if isinstance(node, (ast.While, ast.For)) else loop
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
            inner = None
        for child in ast.iter_child_nodes(node):
            found = visit(child, inner)
            if found:
                return found
        return None

    found = visit(tree, None)
    if found is None or not found[0].args:
        return frame, None, "?", None, None
    call, loop = found
    arg = call.args[0]
    first = loop.lineno if loop else None
    last = loop.end_lineno if loop else None
    return frame, arg, ast.get_source_segment(source, arg), first, last


def _names(node):
    """The variables `node` reads, each once, in source order: not the ones a
    comprehension binds, and not the names of functions called."""
    import ast

    if node is None:
        return []
    bound = set()
    for n in ast.walk(node):
        if isinstance(n, ast.comprehension):
            for t in ast.walk(n.target):
                if isinstance(t, ast.Name):
                    bound.add(t.id)
    called = {id(n.func) for n in ast.walk(node) if isinstance(n, ast.Call)}
    found = sorted(
        (n.lineno, n.col_offset, n.id)
        for n in ast.walk(node)
        if isinstance(n, ast.Name) and n.id not in bound and id(n) not in called
    )
    out = []
    for entry in found:
        if entry[2] not in out:
            out.append(entry[2])
    return out


def _read(frame, names):
    """Each variable's value as text, the way p2w's `str` gives it."""
    return [str(frame.f_locals.get(n, frame.f_globals.get(n))) for n in names]
