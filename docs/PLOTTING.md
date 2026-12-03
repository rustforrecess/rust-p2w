# Plotting — design

**Status: PROPOSAL, not built (2026-12-02).** Two parts are decided: plots
use the school coordinate plane, y counting up (`STAGE3D.md`, "The frame"),
and they render through the rich-output channel (`RICH_OUTPUT.md`). The
rest is the most likely direction; § Open questions lists what isn't
settled.

Students plot a function and its root, data and the curve fitted to it, the
solution of a differential equation. The standard tool is matplotlib. This
is a subset of it, built the way the 3D stage is: objects you create, then
change and read; one frame; the maths on the program side; hosts only
render.

## The API: a subset of `matplotlib.pyplot`, with its real names

Every p2w program is valid Python (`SUBSET_POLICY.md`, at the repository
root), so a plotting
program must also run unchanged under CPython with real matplotlib. That
fixes the names, the arguments and what they mean, as `numpy` must match
NumPy:

```python
import numpy as np
import matplotlib.pyplot as plt

x = np.linspace(0.0, 2.0, 50)
plt.plot(x, x ** 2, label="x squared")
plt.scatter([0.5, 1.0, 1.5], [0.3, 1.1, 2.2], label="measured")
plt.xlabel("time (s)")
plt.ylabel("height (m)")
plt.legend()
plt.show()
```

Both styles, because students meet both:

- **pyplot** (`plt.plot`, `plt.title`): a current figure and axes, for
  beginners.
- **objects** (`fig, ax = plt.subplots()`, `ax.plot`, `ax.set_xlim`): what
  engineering courses move to.

## The same shape as the stage

matplotlib's own object model already has the stage's shape, which is why
it fits:

- **Objects you create, then change and read.** A Figure holds Axes; Axes
  hold Lines, scatter collections and Text. Each has get/set pairs
  (`ax.get_xlim()` / `ax.set_xlim(0, 10)`, `line.get_color()` /
  `line.set_color("red")`), the readings and setters `STAGE3D.md` describes
  for stage objects.
- **One frame.** Data space is the coordinate plane: x right, y up. The
  flip to the screen's y-down happens in the renderer only, exactly as the
  stage converts for y-up engines. A 3D plot (matplotlib's 3D axes are z-up,
  right-handed) uses the stage's 3D frame unchanged.
- **The maths runs in the program.** Scaling data to the axes, choosing
  ticks and laying out labels happen in a p2w Python module, so a student
  can step into how a tick is chosen, as into any other function.
- **Hosts only render** what the module has worked out.

## Output: the rich-output channel

A Figure defines `_repr_html_`, returning SVG: no script, so it renders
through `show(fig)` and `emit_html` (`RICH_OUTPUT.md`, Layers 1 and 2, both
built). `plt.show()` is `show(plt.gcf())`. No new host import: a page that
implements `env.emit_html` can show plots.

SVG rather than canvas: it is part of the page and can carry accessible
names. The IDE's flowchart view draws in SVG, and the chemistry
specification (`acornstem/stdlib/chem/SPEC.md`) chooses SVG for its static
charts.

Animated or interactive plots (a slider moving a fitted curve) come later,
through the stage's host commands, from the same object tree.

## Accessibility

Each figure's SVG carries a `<title>` (the axes titles) and a `<desc>`
(what is plotted against what), and the plotted data is also available as
a table. A plot should never be the only way to get at its data.

## Testing: readings, not pixels

The same program runs under CPython with real matplotlib and under p2w, and
the two must agree on what the objects report: each line's data
(`get_xydata()`), axis limits, labels, titles, legend entries and tick
values. Pixels are not compared: matplotlib's raster output is not the
contract, its object model is. This is the plotting counterpart of the
NumPy subset's "results match real NumPy" tests.

## The first surface

What a numerical-methods course plots, smallest first:

- `plt.plot(x, y)`, with `label=`, `color=`, `linestyle=`, `marker=`, and
  the short format string (`"r--"`, `"o"`);
- `plt.scatter(x, y)`;
- `plt.xlabel`, `plt.ylabel`, `plt.title`, `plt.legend`, `plt.grid`;
- `plt.xlim`, `plt.ylim`, `plt.axhline`, `plt.axvline` (a root on the x axis);
- `plt.subplots()` and the matching `ax.` methods;
- `plt.show()`.

Not first: histograms, bar charts, images, colour maps, `savefig` (which
needs the file capability).

## Units

Plot data are plain numbers, as in matplotlib: a reading is data, and its
unit belongs in the axis label (`"time (s)"`). This deliberately leaves
out the stage's rule that every distance carries a unit, because the
stage places things in space while a plot shows numbers. `figsize` keeps
matplotlib's meaning (inches).

## Compiler work

The plotting module is Python, so most of the work is in the language:
keyword arguments and defaults on module functions; a variable number of
positional arguments (`plot(x1, y1, x2, y2)`) and the format-string
argument; NumPy arrays as input (the NumPy subset, step 5); number-to-text
for tick labels (float repr already matches CPython); a module-level
current figure.

## Open questions

1. **Ticks: match matplotlib's default placement exactly?** It matters if
   students compare a p2w plot with a matplotlib one side by side.
   matplotlib's default tick choice is a documented, permissively licensed
   algorithm; matching it would be credited in `NOTICE`.
2. **Plot data without units**, as above: confirm.
3. **Where the module lives:** with `numpy` in `stdlib/`, or beside the
   stage's.
4. **Which matplotlib version's behaviour** is the reference, when versions
   differ.
