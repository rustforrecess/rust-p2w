# Diagnostic codes

Generated from `src/codes.rs` by `P2W_BLESS=1 cargo test --test error_codes`. Do not edit by hand.

Every diagnostic p2w emits has a stable string **code** (the identity: what the IDE, the kid messages, evidence and the error corpus key on) and a stable **number** (a compact form, for a microcontroller printing `E101` for the host to expand). Both are append-only: once shipped, neither changes nor is reused.

The **layer** says how a diagnostic relates to CPython, which is what makes codes shareable with other Python-subset tools: a `Python` code means the exception CPython raises for the same program, a refusal is valid Python this subset doesn't run, and `p2w only` covers its own checks and teaching warnings.

`p2w check` reports each diagnostic with `source`, `code` and `number`.

## Error families (compile errors without a more specific code)

| number | code | layer |
|---|---|---|
| 1 | `syntax` | `SyntaxError` (as CPython) |
| 2 | `name` | `NameError` (as CPython) |
| 3 | `type` | `TypeError` (as CPython) |
| 4 | `attribute` | `AttributeError` (as CPython) |
| 5 | `import` | `ModuleNotFoundError` (as CPython) |
| 6 | `value` | `ValueError` (as CPython) |
| 7 | `index` | `IndexError` (as CPython) |
| 8 | `not-supported` | subset refusal (CPython accepts) |

## Runtime messages (`src/messages.rs`)

| number | code | layer | message |
|---|---|---|---|
| 101 | `name.use-before-assign` | `NameError` (as CPython) | `NameError: a variable was used before it was given a value` |
| 102 | `type.expected-number` | `TypeError` (as CPython) | `TypeError: expected a number, got '{type}'` |
| 103 | `type.no-len` | `TypeError` (as CPython) | `TypeError: object of type '{type}' has no len()` |
| 104 | `type.not-subscriptable` | `TypeError` (as CPython) | `TypeError: '{type}' object is not subscriptable` |
| 105 | `type.no-item-assign` | `TypeError` (as CPython) | `TypeError: '{type}' object does not support item assignment` |
| 106 | `type.arg-not-iterable` | `TypeError` (as CPython) | `TypeError: argument of type '{type}' is not iterable` |
| 107 | `type.in-string-left-operand` | `TypeError` (as CPython) | `TypeError: 'in <string>' requires string as left operand, not '{type}'` |
| 108 | `type.str-unsupported` | subset refusal (CPython accepts) | `TypeError: str() of '{type}' values isn't supported yet` |
| 109 | `type.unhashable` | `TypeError` (as CPython) | `TypeError: unhashable type: '{type}'` |
| 110 | `type.for-not-iterable` | `TypeError` (as CPython) | `TypeError: a '{type}' is one single value, so a for loop has nothing to go through. A loop needs a list, some text, a dict or a set — or use range(n) to count.` |
| 111 | `type.method-as-value` | subset refusal (CPython accepts) | `TypeError: method '{name}' can't be used as a value yet (call it with parentheses)` |
| 112 | `type.set-op` | `TypeError` (as CPython) | `TypeError: unsupported operand type for a set operation (both sides must be sets)` |
| 113 | `type.method-arity` | `TypeError` (as CPython) | `TypeError: method called with the wrong number of arguments` |
| 114 | `type.pow-fractional` | subset refusal (CPython accepts) | `TypeError: ** can raise to a whole number, or to 0.5 — a square root, which the machine does in one step. Other fractional powers need a maths library this program does not have; try math.sqrt() or a whole-number power.` |
| 115 | `attr.missing` | `AttributeError` (as CPython) | `AttributeError: '{type}' object has no attribute '{name}'` |
| 116 | `attr.no-append` | `AttributeError` (as CPython) | `AttributeError: '{type}' object has no attribute 'append'` |
| 117 | `attr.not-found` | `AttributeError` (as CPython) | `AttributeError: this object has no attribute with that name` |
| 118 | `attr.not-object` | `AttributeError` (as CPython) | `AttributeError: a '{type}' value has no attributes` |
| 119 | `attr.no-slot` | `AttributeError` (as CPython) | `AttributeError: this object has no attribute with that name to set` |
| 120 | `attr.slot-range` | internal (a bug, not a mistake) | `internal error: attribute slot out of range` |
| 121 | `index.out-of-range` | `IndexError` (as CPython) | `IndexError: {seq} index out of range` |
| 122 | `index.choice-empty` | `IndexError` (as CPython) | `IndexError: cannot choose from an empty sequence` |
| 123 | `key.missing` | `KeyError` (as CPython) | `KeyError: {key}` |
| 124 | `value.int-parse` | `ValueError` (as CPython) | `ValueError: invalid literal for int() with base 10: '{text}'` |
| 125 | `value.float-parse` | `ValueError` (as CPython) | `ValueError: could not convert string to float: '{text}'` |
| 126 | `value.not-in-sequence` | `ValueError` (as CPython) | `ValueError: value is not in the sequence` |
| 127 | `value.empty-sequence` | `ValueError` (as CPython) | `ValueError: arg is an empty sequence` |
| 128 | `value.unpack-count` | `ValueError` (as CPython) | `ValueError: wrong number of values to unpack` |
| 129 | `value.slice-step-zero` | `ValueError` (as CPython) | `ValueError: slice step cannot be zero` |
| 130 | `value.randint-order` | `ValueError` (as CPython) | `ValueError: randint(a, b) needs a <= b — the low end first` |
| 131 | `arith.zero-division` | `ZeroDivisionError` (as CPython) | `ZeroDivisionError: division by zero` |
| 132 | `file.not-found` | `FileNotFoundError` (as CPython) | `FileNotFoundError: can't open '{name}' — it isn't one of this program's available files` |
| 133 | `arith.int-overflow` | p2w only | `OverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)` |
| 134 | `type.float-returned-non-float` | `TypeError` (as CPython) | `TypeError: __float__ returned non-float (type {type})` |
| 135 | `type.unsupported-operand` | `TypeError` (as CPython) | `TypeError: unsupported operand type(s) for {op}: '{left}' and '{right}'` |
| 136 | `type.index-not-int` | `TypeError` (as CPython) | `TypeError: {seq} indices must be integers or slices, not {type}` |
| 137 | `arith.round-overflow` | `OverflowError` (as CPython) | `OverflowError: rounded value too large to represent` |
| 138 | `iter.stop` | `StopIteration` (as CPython) | `StopIteration` |
| 139 | `type.not-an-iterator` | `TypeError` (as CPython) | `TypeError: '{type}' object is not an iterator` |
| 140 | `type.obj-not-iterable` | `TypeError` (as CPython) | `TypeError: '{type}' object is not iterable` |
| 141 | `iter.needs-exceptions` | p2w only | `TypeError: going through a '{type}' would end with an exception (StopIteration or IndexError), which p2w can't catch yet; give the class an __iter__ that returns iter(...) of a list` |
| 142 | `type.iter-non-iterator` | `TypeError` (as CPython) | `TypeError: iter() returned non-iterator of type '{type}'` |
| 143 | `type.fill-char` | `TypeError` (as CPython) | `TypeError: The fill character must be exactly one character long` |
| 144 | `type.strip-arg` | `TypeError` (as CPython) | `TypeError: strip arg must be None or str` |
| 145 | `index.pop-empty` | `IndexError` (as CPython) | `IndexError: pop from empty list` |
| 146 | `index.pop-range` | `IndexError` (as CPython) | `IndexError: pop index out of range` |
| 147 | `key.pop-empty-set` | `KeyError` (as CPython) | `KeyError: 'pop from an empty set'` |
| 148 | `type.packed-element` | p2w only | `TypeError: this list was declared {ann}, but the item read here is a '{type}'` |
| 149 | `value.list-remove` | `ValueError` (as CPython) | `ValueError: list.remove(x): x not in list` |
| 150 | `input.end` | `EOFError` (as CPython) | `EOFError: EOF when reading a line` |
| 151 | `math.domain` | `ValueError` (as CPython) | `ValueError: math domain error` |
| 152 | `math.range` | `OverflowError` (as CPython) | `OverflowError: math range error` |
| 153 | `value.int-from-infinity` | `OverflowError` (as CPython) | `OverflowError: cannot convert float infinity to integer` |
| 154 | `value.int-from-nan` | `ValueError` (as CPython) | `ValueError: cannot convert float NaN to integer` |
| 155 | `value.negative-shift` | `ValueError` (as CPython) | `ValueError: negative shift count` |
| 156 | `arith.pow-complex` | subset refusal (CPython accepts) | `ValueError: a negative number to a fractional power is a complex number, which isn't supported here` |
| 157 | `value.empty-separator` | `ValueError` (as CPython) | `ValueError: empty separator` |
| 158 | `type.join-item` | `TypeError` (as CPython) | `TypeError: sequence item {index}: expected str instance, {type} found` |
| 159 | `type.not-an-integer` | `TypeError` (as CPython) | `TypeError: '{type}' object cannot be interpreted as an integer` |
| 160 | `type.operands` | `TypeError` (as CPython) | `TypeError: these two values can't be combined with this operator` |
| 161 | `type.file-text` | `TypeError` (as CPython) | `TypeError: {what} must be text, not {type}` |
| 162 | `type.update-pairs` | subset refusal (CPython accepts) | `TypeError: update() needs a dict here; a list of pairs isn't supported yet` |
| 163 | `type.set-one-argument` | subset refusal (CPython accepts) | `TypeError: a set method takes one argument here; call it once for each, or use \| & - ^` |

## Type-checker codes (`src/check.rs`)

| number | code | layer |
|---|---|---|
| 201 | `type.str-plus-number` | `TypeError` (as CPython) |
| 202 | `type.str-in-arithmetic` | `TypeError` (as CPython) |
| 203 | `type.calling-a-value` | `TypeError` (as CPython) |
| 204 | `type.indexing-a-single-value` | `TypeError` (as CPython) |
| 205 | `type.len-of-single-value` | `TypeError` (as CPython) |
| 206 | `type.for-over-single-value` | `TypeError` (as CPython) |
| 207 | `type.comparing-text-with-number` | `TypeError` (as CPython) |
| 208 | `type.annotation-contradicted` | p2w only |
| 209 | `type.return-contradicts-signature` | p2w only |
| 210 | `type.argument-contradicts-signature` | p2w only |
| 211 | `type.missing-return` | p2w only |
| 212 | `type.unit-and-number` | `TypeError` (as CPython) |
| 213 | `type.unit-times-unit` | `TypeError` (as CPython) |
| 214 | `type.unit-equals-number` | p2w only |
| 215 | `type.unit-mismatch` | p2w only |

## Teaching lints (warnings, never gates)

| number | code | layer |
|---|---|---|
| 301 | `typo` | p2w only |
| 302 | `undefined_name` | p2w only |
| 303 | `type_churn` | p2w only |
| 304 | `unused_local` | p2w only |
| 305 | `mutable_default` | p2w only |
| 306 | `unreachable_code` | p2w only |
| 307 | `shadowed_builtin` | p2w only |
| 308 | `self_comparison` | p2w only |
| 309 | `string_length_meaning` | p2w only |
| 310 | `component_unclean` | p2w only |
| 311 | `variant_missing_method` | p2w only |
| 312 | `implicit_declaration` | p2w only |
| 313 | `unbound_local` | p2w only |
