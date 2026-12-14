"""Contracts (docs/CONTRACTS.md): what a function needs, what stays true
round a loop, and `implies`.

This is CPython's side only. p2w never splices this file: it consumes the
import and rewrites each contract into a check (src/contracts.rs), so this
file may use what p2w doesn't compile. The two must raise the same
AssertionError with the same message; here the message is rebuilt from
the calling frame: the call's own source text (ast.get_source_segment,
the same bytes p2w slices), the function's name or the loop's line, and
each variable the condition reads, in the order they first appear.
"""

import ast
import linecache
import sys


def _site(depth):
    """(frame, the contract's ast.Call node, the source, the loop's line or
    None) for the contract being run `depth` frames up."""
    frame = sys._getframe(depth + 1)
    code = frame.f_code
    position = list(code.co_positions())[frame.f_lasti // 2]
    source = "".join(linecache.getlines(code.co_filename))
    tree = ast.parse(source)
    loops = []

    def visit(node, loop):
        if isinstance(node, ast.Call):
            here = (node.lineno, node.end_lineno, node.col_offset, node.end_col_offset)
            if here == position:
                return node, loop
        inner = node.lineno if isinstance(node, (ast.While, ast.For)) else loop
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda)):
            inner = None
        for child in ast.iter_child_nodes(node):
            found = visit(child, inner)
            if found:
                return found
        return None

    found = visit(tree, None)
    if found is None:
        return frame, None, source, None
    call, loop = found
    return frame, call, source, loop


def _names(node):
    """The variables `node` reads, each once, in source order: not the ones a
    comprehension binds, and not the names of functions called."""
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
    for _, _, name in found:
        if name not in out:
            out.append(name)
    return out


def _fail(head, joiner, frame, arg, line):
    names = _names(arg) if arg is not None else []
    parts = [head]
    for i, n in enumerate(names):
        value = frame.f_locals.get(n, frame.f_globals.get(n))
        parts.append((joiner if i == 0 else ", ") + n + " = " + str(value))
    parts.append(" (line " + str(line) + ").")
    raise AssertionError("".join(parts))


def requires(condition):
    """What a function needs from its caller, checked at its first lines."""
    if condition:
        return
    frame, call, source, _ = _site(1)
    arg = call.args[0] if call is not None and call.args else None
    text = ast.get_source_segment(source, arg) if arg is not None else "?"
    head = "`" + frame.f_code.co_name + "` needs " + text
    _fail(head, ", but was called with ", frame, arg, frame.f_lineno)


def invariant(condition):
    """What stays true each time round a loop, checked each time round."""
    if condition:
        return
    frame, call, source, loop = _site(1)
    arg = call.args[0] if call is not None and call.args else None
    text = ast.get_source_segment(source, arg) if arg is not None else "?"
    head = "the loop on line " + str(loop) + " should keep " + text
    _fail(head, ", but ", frame, arg, frame.f_lineno)


def implies(a, b):
    """a → b: true unless a holds and b doesn't."""
    return (not a) or b
