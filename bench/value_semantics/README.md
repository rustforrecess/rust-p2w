# Value semantics: what copy-on-assignment would cost

p2w shares values as Python does: after `b = a`, both names refer to the
same list. Some languages (Goose, for one) copy on assignment instead. This
benchmark measures what that would cost p2w's native build, using programs
today's compiler can run.

Each program comes in three variants that print the same output (the same
as CPython's):

| variant | what it models |
|---|---|
| `_a_share` | Python sharing, what p2w does today |
| `_b_copy_naive` | copy-on-assignment: every assignment or argument of a mutable value copies it |
| `_c_copy_optimized` | copy-on-assignment with moves (no copy at a value's last use) and borrows (no copy for a read-only argument) |

Copies are written out as explicit `.copy()` calls, so in variant B each
copy is a real allocation. A compiler built for value semantics would copy
small values inline, more cheaply, so B is an upper bound on the cost.

Copy-on-assignment also forces one change on the programmer: a second
collection cannot hold the objects themselves (it would hold stale copies),
so in B and C the per-lane lists hold indices.

## Running

From the rust-p2w crate root:

```bash
python -I bench/value_semantics/bench.py
```

It builds the runtime staticlib, compiles each program with `emit_ll` and
`clang -O2`, links the real runtime (64 KB arena, as on the board), checks
the output against CPython, and prints the best of 5 timings with
allocation and peak-live counts. Set `CLANG` if LLVM's clang is not at its
default location. `aa_empty_baseline` is process start-up alone.

## Results (2026-12-06, a Windows laptop)

Timings vary by up to 2x between runs on this machine; the allocation and
peak counts are exact and repeat.

| program | time | allocations | peak live objects |
|---|---|---|---|
| game loop, sharing | ~100-135 ms | 1,515,463 | 322 |
| game loop, naive copy | 230-415 ms | 2,352,523 | 781 |
| game loop, moves + borrows | ~70-120 ms | 1,515,463 | 322 |
| logger, sharing | start-up only | 29,682 | 208 |
| logger, naive copy | start-up only | 31,002 | 209 |
| logger, moves + borrows | start-up only | 29,682 | 208 |

Memory capacity, measured separately by changing the logger's reading count
and running it once: sharing holds about 1,800 readings in the 64 KB arena,
naive copying about 600. With the logger's 40 repeated runs, naive copying
only fits 200 readings (the setting used above): the runtime's allocator
reuses free blocks whole and never merges them, so the differently sized
copies fragment the arena.

What the numbers say:

- Naive copy-on-assignment is 2-4x slower and needs 2.4-3x the memory.
- With moves and borrows it costs nothing here: the same allocations, the
  same peak, the same time within noise.
- The forced change (indices in the second collection) costs nothing.

Not covered: a NumPy variant. NumPy views share memory with the array
they come from, so a copying variant means rewriting `stdlib/ndarray.py`.
