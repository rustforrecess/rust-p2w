"""The `divmod` built-in, written in Python.

For numbers CPython defines divmod(a, b) as (a // b, a % b), so that is all
it is here, evaluating each argument once. src/modules.rs splices it into a
program that calls `divmod` (and doesn't define its own), under a name no
program can write. It is not a module a program imports.
"""


def divmod(a, b):
    return (a // b, a % b)
