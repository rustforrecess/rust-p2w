# The NumPy subset

Students write `import numpy as np`, the code they will write in any later
course. `src/modules.rs` splices `stdlib/ndarray.py` into the program under
the name `numpy`. The file is not called `numpy.py`: NumPy's name belongs to
its project (NEP 36), and a `numpy.py` on CPython's path would shadow the
real one, which is this module's oracle.

## The model

An array is NumPy's own layout, written in p2w Python so a student can read
it:

| field | what it is |
|---|---|
| `data` | the buffer: one flat list of numbers, shared by views |
| `shape` | `(n,)` or `(rows, cols)` |
| `strides` | how far to step through `data` for each axis |
| `offset` | where item 0 sits in `data` |
| `kind` | `"i"` (int64) or `"f"` (float64) |

`m[0]`, `m[:, j]`, `a[::2]` and `m.T` are views: new shape, strides and
offset over the same buffer, so writing through one changes the original,
as in NumPy. A 1-D array has no row or column orientation (`.T` does
nothing), also as in NumPy.

## Matching NumPy exactly

Results and printed output must equal NumPy's, character for character:

- **Printing.** Every item formatted alike and padded to one width
  (`[1.  2.5 3. ]`), exponent form when the sizes are far apart (largest
  ≥ 1e8, smallest < 1e-4, or a ratio over 1000), lines wrapped at 75
  characters, `repr` as `array(...)`. Precision 8, NumPy's default.
- **Float sums** use NumPy's pairwise order: eight running totals, split in
  halves above 128 items. A naive left-to-right sum differs in the last
  digit on long arrays.
- **linspace** computes item i as `i * step + start` and sets the last item
  to exactly `stop`, as NumPy does.

## The oracle

`tests/numpy/NAME.py` is an ordinary NumPy program; `NAME.out` is what it
prints with real NumPy. `python tools/check_numpy.py --bless` writes the
`.out` files; without `--bless` it reports any that NumPy no longer agrees
with (rerun after upgrading NumPy). The comparisons:

- `tests/numpy_subset.rs`: browser build (WASM-GC) and the Stepper's Vm;
- `tools/native_run.sh`: the native build, with a zero-leak check.

To add a feature: write the program in `tests/numpy/`, bless, make all
three surfaces print it.

## Not yet

- **Errors with NumPy's words.** Mismatched shapes and an index out of
  range do stop the program, but they print `IndexError: list index out of
  range`, about a list the student never wrote. NumPy says `IndexError:
  index 5 is out of bounds for axis 0 with size 3`, and for shapes
  `ValueError: operands could not be broadcast together with shapes (3,)
  (4,) `. Writing NumPy's words needs `raise`, which p2w doesn't have yet.
  This is the first thing to fix before students use the module.
- Broadcasting beyond a single number (a row against a matrix).
- `dtype=` arguments, complex numbers, `float32`.
- Summarised printing (`...`) for arrays over 1000 items.
- Scalars come back as Python `int`/`float`. They print the same, but
  `repr(np.sum(a))` is `np.float64(6.5)` in NumPy 2.
- `@` and `dot` on floats add left to right. NumPy hands them to BLAS,
  whose order (and use of fused multiply-add) varies by machine, so the
  last digit of a long dot product can differ. Printed at NumPy's precision
  8, it doesn't show.
- Everything past the core list in the ENGR 351 needs: `linalg`, `polyfit`,
  `interp`, `fft`, fancy indexing `A[[i, j]]`, and the rest.
