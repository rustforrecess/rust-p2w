"""CPython only (docs/CONTRACTS.md): the wrapper `ensures` puts round a
function. A file of its own because it needs `*args`, which p2w doesn't
parse; `contracts.ensures` imports it inside its body, which p2w drops, so
p2w never reads this file. The message is `contracts.ensures_failed`, the
same function p2w runs.
"""

import ast
import functools
import inspect
import linecache

from contracts import ensures_failed


def wrap(promise, function):
    text, line = _promise(promise)
    signature = inspect.signature(function)

    @functools.wraps(function)
    def checked(*args, **kwargs):
        result = function(*args, **kwargs)
        bound = signature.bind(*args, **kwargs)
        bound.apply_defaults()
        values = list(bound.arguments.values())
        if not promise(*values, result):
            ensures_failed(
                function.__name__,
                text,
                line,
                str(result),
                list(bound.arguments),
                [str(v) for v in values],
            )
        return result

    return checked


def _promise(promise):
    """The promise lambda's condition, as the student wrote it, and its line.
    The lambda is found by where its code starts: the first position after
    the code's own entry is inside its body."""
    code = promise.__code__
    source = "".join(linecache.getlines(code.co_filename))
    start = next(
        (p[0], p[2])
        for p in code.co_positions()
        if p[0] is not None and p[2] is not None and (p[0], p[2]) != (code.co_firstlineno, 0)
    )
    for node in ast.walk(ast.parse(source)):
        if isinstance(node, ast.Lambda):
            body = node.body
            first = (body.lineno, body.col_offset)
            last = (body.end_lineno, body.end_col_offset)
            if first <= start <= last:
                return ast.get_source_segment(source, body), node.lineno
    return "?", code.co_firstlineno
