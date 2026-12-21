//! Every runtime diagnostic the language can produce — keyed, in ONE place.
//!
//! Three surfaces print these messages and must agree: the WASM-GC backend
//! (`codegen` raise helpers), the native runtime (`runtime/src/lib.rs`), and
//! the Stepper's interpreter (`debug`). Before this table each surface carried
//! its own copy of the text and they agreed only by discipline — several had
//! already drifted (BACKEND_DIVERGENCE.md). Message text lives here and
//! nowhere else; a surface that cannot interpolate consumes a degraded form
//! deliberately, not accidentally.
//!
//! `{slot}` marks a runtime value interpolated by the surface: `codegen`
//! splits the template and emits printing code for each slot, `debug`
//! format-fills, the native runtime (Phase C) prints the pieces it can.
//! The slot NAME is documentation and a stability contract — renderers
//! (translations, reading levels, a future host-side weaver) key on it.
//!
//! `key` is the stable identity of the diagnostic. It never changes once
//! shipped, even if the English text improves: keys are what translations,
//! xAPI evidence, and the before/after error corpus attach to.
//!
//! What each message should SAY is specified in `TYPE_ERROR_MESSAGES.md` —
//! written for a twelve-year-old, which is the default reading level.
//!
//! This file is `no_std`-clean (consts only) so the native runtime can share
//! it by path-include, the same way `js_string_host.rs` is shared with the
//! test hosts.

/// One diagnostic: a stable key and the canonical message template.
#[derive(Debug)]
pub struct Msg {
    /// Stable identity — never changes once shipped.
    pub key: &'static str,
    /// Canonical English text; `{slot}` marks a runtime value.
    pub text: &'static str,
    /// Can `except` catch it? Only an error CPython raises too: what the
    /// subset refuses, its own limits and compiler bugs stop the program
    /// (docs/EXCEPTIONS.md, "The layers").
    pub catchable: bool,
}

const fn m(key: &'static str, text: &'static str) -> Msg {
    Msg {
        key,
        text,
        catchable: true,
    }
}

/// A message `except` can't catch.
pub const fn fatal(key: &'static str, text: &'static str) -> Msg {
    Msg {
        key,
        text,
        catchable: false,
    }
}

/// One of Python's error classes.
pub struct Class {
    pub name: &'static str,
    /// How many classes are below it: they come right after it in [`CLASSES`],
    /// so a class and everything it catches are one range of numbers.
    pub below: usize,
    /// May a program `raise` it?
    pub raised: bool,
    /// May `except` name it?
    pub caught: bool,
}

const fn class(name: &'static str, below: usize) -> Class {
    Class {
        name,
        below,
        raised: true,
        caught: true,
    }
}

/// Only the language raises it.
const fn ours(name: &'static str) -> Class {
    Class {
        raised: false,
        ..class(name, 0)
    }
}

const fn uncaught(name: &'static str, below: usize) -> Class {
    Class {
        caught: false,
        ..class(name, below)
    }
}

/// The error classes, each before the ones below it; a class's number is its
/// place here. Parents are CPython's (docs/EXCEPTIONS.md, "The classes").
pub const CLASSES: [Class; 18] = [
    uncaught("Exception", 17),
    class("ArithmeticError", 2),
    class("OverflowError", 0),
    class("ZeroDivisionError", 0),
    uncaught("AssertionError", 0),
    class("AttributeError", 0),
    ours("EOFError"),
    class("LookupError", 2),
    class("IndexError", 0),
    class("KeyError", 0),
    ours("NameError"),
    class("OSError", 1),
    class("FileNotFoundError", 0),
    class("RuntimeError", 1),
    class("NotImplementedError", 0),
    ours("StopIteration"),
    class("TypeError", 0),
    class("ValueError", 0),
];

/// The number of the class called `name`.
pub fn class_number(name: &str) -> Option<usize> {
    CLASSES.iter().position(|c| c.name == name)
}

/// The program's own `raise Name(message)`, and `raise Name` with no message.
/// Not diagnostics: the words are the program's, so they have no code.
pub const RAISED: Msg = m("raised", "{class}: {text}");
pub const RAISED_BARE: Msg = m("raised-bare", "{class}");

// --- NameError ---------------------------------------------------------------

pub const NAME_USE_BEFORE_ASSIGN: Msg = m(
    "name.use-before-assign",
    "NameError: a variable was used before it was given a value",
);

// --- TypeError ---------------------------------------------------------------

pub const TYPE_EXPECTED_NUMBER: Msg = m(
    "type.expected-number",
    "TypeError: expected a number, got '{type}'",
);

pub const TYPE_NO_LEN: Msg = m(
    "type.no-len",
    "TypeError: object of type '{type}' has no len()",
);

pub const TYPE_NOT_SUBSCRIPTABLE: Msg = m(
    "type.not-subscriptable",
    "TypeError: '{type}' object is not subscriptable",
);

pub const TYPE_FLOAT_RETURNED_NON_FLOAT: Msg = m(
    "type.float-returned-non-float",
    "TypeError: __float__ returned non-float (type {type})",
);

pub const TYPE_UNSUPPORTED_OPERAND: Msg = m(
    "type.unsupported-operand",
    "TypeError: unsupported operand type(s) for {op}: '{left}' and '{right}'",
);

/// A list or tuple index that isn't a whole number — often `a[0, 1]` on a
/// list of lists, which is one tuple index in Python.
pub const TYPE_INDEX_NOT_INT: Msg = m(
    "type.index-not-int",
    "TypeError: {seq} indices must be integers or slices, not {type}",
);

/// Native only: a list declared `list[int]` (or `list[float]`), changed
/// through another name, now holds something else, and the declared name
/// reads it. CPython and the browser do not check the annotation and print
/// the value; the board needs the declared kind.
pub const TYPE_PACKED_ELEMENT: Msg = fatal(
    "type.packed-element",
    "TypeError: this list was declared {ann}, but the item read here is a '{type}'",
);

pub const TYPE_NO_ITEM_ASSIGN: Msg = m(
    "type.no-item-assign",
    "TypeError: '{type}' object does not support item assignment",
);

pub const TYPE_ARG_NOT_ITERABLE: Msg = m(
    "type.arg-not-iterable",
    "TypeError: argument of type '{type}' is not iterable",
);

pub const TYPE_IN_STRING_LEFT: Msg = m(
    "type.in-string-left-operand",
    "TypeError: 'in <string>' requires string as left operand, not '{type}'",
);

pub const TYPE_STR_UNSUPPORTED: Msg = fatal(
    "type.str-unsupported",
    "TypeError: str() of '{type}' values isn't supported yet",
);

pub const TYPE_UNHASHABLE: Msg = m("type.unhashable", "TypeError: unhashable type: '{type}'");

pub const TYPE_FOR_NOT_ITERABLE: Msg = m(
    "type.for-not-iterable",
    "TypeError: a '{type}' is one single value, so a for loop has nothing to go through. A loop needs a list, some text, a dict or a set — or use range(n) to count.",
);

pub const TYPE_METHOD_AS_VALUE: Msg = fatal(
    "type.method-as-value",
    "TypeError: method '{name}' can't be used as a value yet (call it with parentheses)",
);

pub const TYPE_SET_OP: Msg = m(
    "type.set-op",
    "TypeError: unsupported operand type for a set operation (both sides must be sets)",
);

pub const TYPE_METHOD_ARITY: Msg = m(
    "type.method-arity",
    "TypeError: method called with the wrong number of arguments",
);

pub const TYPE_POW_FRACTIONAL: Msg = fatal(
    "type.pow-fractional",
    "TypeError: ** can raise to a whole number, or to 0.5 — a square root, which the machine does in one step. Other fractional powers need a maths library this program does not have; try math.sqrt() or a whole-number power.",
);

// --- AttributeError ----------------------------------------------------------

pub const ATTR_MISSING: Msg = m(
    "attr.missing",
    "AttributeError: '{type}' object has no attribute '{name}'",
);

pub const ATTR_NO_APPEND: Msg = m(
    "attr.no-append",
    "AttributeError: '{type}' object has no attribute 'append'",
);

/// The native runtime's form of `attr.missing`: an attribute the object
/// doesn't have, or hasn't been given yet (its `__init__` sets it only on
/// some paths). After the slot and class-variable lookups it has neither the
/// class name nor the attribute name at hand.
pub const ATTR_NOT_FOUND: Msg = m(
    "attr.not-found",
    "AttributeError: this object has no attribute with that name",
);

/// The native runtime's form of `attr.missing` for a value that isn't an
/// object at all (`None.x`): it knows the type but not the attribute name.
pub const ATTR_NOT_OBJECT: Msg = m(
    "attr.not-object",
    "AttributeError: a '{type}' value has no attributes",
);

/// Setting an attribute the object's class doesn't have, when the compiler
/// couldn't see the object's class (it refuses the cases it can see).
pub const ATTR_NO_SLOT: Msg = m(
    "attr.no-slot",
    "AttributeError: this object has no attribute with that name to set",
);

/// A compiler bug, never a student's: a slot index past the object's slots.
pub const ATTR_SLOT_RANGE: Msg = fatal(
    "attr.slot-range",
    "internal error: attribute slot out of range",
);

// --- IndexError / KeyError ---------------------------------------------------

pub const INDEX_OUT_OF_RANGE: Msg = m("index.out-of-range", "IndexError: {seq} index out of range");

/// `list.pop()` / `list.pop(i)` on an empty list. CPython checks emptiness
/// before the index, so `[].pop(0)` says this too.
pub const INDEX_POP_EMPTY: Msg = m("index.pop-empty", "IndexError: pop from empty list");

/// `list.pop(i)` with `i` past either end of a non-empty list.
pub const INDEX_POP_RANGE: Msg = m("index.pop-range", "IndexError: pop index out of range");

/// `set.pop()` on an empty set — a KeyError in CPython, message quoted.
pub const KEY_POP_EMPTY_SET: Msg = m("key.pop-empty-set", "KeyError: 'pop from an empty set'");

pub const INDEX_CHOICE_EMPTY: Msg = m(
    "index.choice-empty",
    "IndexError: cannot choose from an empty sequence",
);

pub const KEY_MISSING: Msg = m("key.missing", "KeyError: {key}");

// --- ValueError --------------------------------------------------------------

pub const VALUE_INT_PARSE: Msg = m(
    "value.int-parse",
    "ValueError: invalid literal for int() with base 10: '{text}'",
);

pub const VALUE_FLOAT_PARSE: Msg = m(
    "value.float-parse",
    "ValueError: could not convert string to float: '{text}'",
);

pub const VALUE_NOT_IN_SEQUENCE: Msg = m(
    "value.not-in-sequence",
    "ValueError: value is not in the sequence",
);

/// `input()` with nothing left to read, not even an empty line: CPython's
/// words.
pub const INPUT_END: Msg = m("input.end", "EOFError: EOF when reading a line");

/// `xs.remove(x)` with no element equal to `x`: CPython's own words.
pub const VALUE_LIST_REMOVE: Msg = m(
    "value.list-remove",
    "ValueError: list.remove(x): x not in list",
);

pub const VALUE_EMPTY_SEQUENCE: Msg = m(
    "value.empty-sequence",
    "ValueError: arg is an empty sequence",
);

pub const VALUE_UNPACK_COUNT: Msg = m(
    "value.unpack-count",
    "ValueError: wrong number of values to unpack",
);

pub const VALUE_SLICE_STEP_ZERO: Msg = m(
    "value.slice-step-zero",
    "ValueError: slice step cannot be zero",
);

pub const VALUE_RANDINT_ORDER: Msg = m(
    "value.randint-order",
    "ValueError: randint(a, b) needs a <= b — the low end first",
);

// --- ZeroDivisionError / OverflowError ---------------------------------------

pub const ZERO_DIVISION: Msg = m("arith.zero-division", "ZeroDivisionError: division by zero");

pub const FILE_NOT_FOUND: Msg = m(
    "file.not-found",
    "FileNotFoundError: can't open '{name}' — it isn't one of this program's available files",
);

pub const INT_OVERFLOW: Msg = fatal(
    "arith.int-overflow",
    "OverflowError: this calculation went outside the range of whole numbers we can store (-2147483648 to 2147483647)",
);

/// `round(x, n)` of a finite float whose rounded value is past the largest
/// float (round(1.7976931348623157e308, -308)): CPython's words.
pub const ROUND_OVERFLOW: Msg = m(
    "arith.round-overflow",
    "OverflowError: rounded value too large to represent",
);

/// `next(it)` on an iterator with nothing left (and no default): CPython
/// prints the bare class name.
pub const STOP_ITERATION: Msg = m("iter.stop", "StopIteration");

/// `next(x)` on something that is iterable but not an iterator (a list).
pub const TYPE_NOT_AN_ITERATOR: Msg = m(
    "type.not-an-iterator",
    "TypeError: '{type}' object is not an iterator",
);

/// A loop, iter() or list() over an instance with no __iter__ (and no
/// __getitem__): CPython's words.
pub const TYPE_OBJ_NOT_ITERABLE: Msg = m(
    "type.obj-not-iterable",
    "TypeError: '{type}' object is not iterable",
);

/// Going through an instance whose iteration would end by an exception p2w
/// can't raise or catch yet: its __iter__ gives an object with __next__
/// (ended by StopIteration), or it has only __getitem__ (ended by
/// IndexError). CPython runs these; p2w says why it can't, and what works.
pub const ITER_NEEDS_EXCEPTIONS: Msg = fatal(
    "iter.needs-exceptions",
    "TypeError: going through a '{type}' would end with an exception (StopIteration or IndexError), which p2w can't catch yet; give the class an __iter__ that returns iter(...) of a list",
);

/// An __iter__ that returns something that isn't an iterator (a list, or
/// an instance without __next__): CPython's words.
pub const TYPE_ITER_NON_ITERATOR: Msg = m(
    "type.iter-non-iterator",
    "TypeError: iter() returned non-iterator of type '{type}'",
);

/// `s.ljust(5, "ab")`: a fill that isn't exactly one character. CPython's
/// words.
pub const TYPE_FILL_CHAR: Msg = m(
    "type.fill-char",
    "TypeError: The fill character must be exactly one character long",
);

/// `s.strip(5)`: the characters to strip must be a string (or None).
/// CPython's words.
pub const TYPE_STRIP_ARG: Msg = m("type.strip-arg", "TypeError: strip arg must be None or str");

/// A `math` function given a number it has no answer for (`math.sqrt(-1.0)`,
/// `math.log(0.0)`). CPython's words before 3.14, which names the input.
pub const MATH_DOMAIN: Msg = m("math.domain", "ValueError: math domain error");

/// A `math` function or a float `**` whose answer is past the largest float.
pub const MATH_RANGE: Msg = m("math.range", "OverflowError: math range error");

/// `int()`, `round()`, `math.floor()`... of an infinite float: CPython's words.
pub const INT_FROM_INFINITY: Msg = m(
    "value.int-from-infinity",
    "OverflowError: cannot convert float infinity to integer",
);

/// The same of a float that is not a number: CPython's words.
pub const INT_FROM_NAN: Msg = m(
    "value.int-from-nan",
    "ValueError: cannot convert float NaN to integer",
);

/// `x << n` or `x >> n` with `n` below 0: CPython's words.
pub const SHIFT_NEGATIVE: Msg = m("value.negative-shift", "ValueError: negative shift count");

/// `(-8.0) ** 0.5`: CPython answers with a complex number, which p2w has no
/// type for.
pub const POW_COMPLEX: Msg = fatal(
    "arith.pow-complex",
    "ValueError: a negative number to a fractional power is a complex number, which isn't supported here",
);

/// `text.split("")`: CPython's words.
pub const VALUE_EMPTY_SEPARATOR: Msg = m("value.empty-separator", "ValueError: empty separator");

/// `",".join(xs)` with an item that isn't text: CPython's words.
pub const TYPE_JOIN_ITEM: Msg = m(
    "type.join-item",
    "TypeError: sequence item {index}: expected str instance, {type} found",
);

/// A whole number was needed (`range(x)`, `xs.insert(i, x)`, `__len__`) and
/// this isn't one: CPython's words.
pub const TYPE_NOT_AN_INTEGER: Msg = m(
    "type.not-an-integer",
    "TypeError: '{type}' object cannot be interpreted as an integer",
);

/// The native runtime's form of `type.unsupported-operand` for an instance: it
/// has neither the operator nor the class name at hand.
pub const TYPE_OPERANDS: Msg = m(
    "type.operands",
    "TypeError: these two values can't be combined with this operator",
);

/// A file's name, its mode or what is written to it isn't text.
pub const TYPE_FILE_TEXT: Msg = m(
    "type.file-text",
    "TypeError: {what} must be text, not {type}",
);

/// `d.update([(k, v)])`: CPython takes the pairs.
pub const TYPE_UPDATE_PAIRS: Msg = fatal(
    "type.update-pairs",
    "TypeError: update() needs a dict here; a list of pairs isn't supported yet",
);

/// `a.union(b, c)`: CPython takes several sets at once.
pub const TYPE_SET_ONE_ARGUMENT: Msg = fatal(
    "type.set-one-argument",
    "TypeError: a set method takes one argument here; call it once for each, or use | & - ^",
);

/// Every message above, in order: the registry (`codes.rs`) and its tests
/// check each is registered with a stable number.
pub const ALL: &[&Msg] = &[
    &NAME_USE_BEFORE_ASSIGN,
    &TYPE_EXPECTED_NUMBER,
    &TYPE_NO_LEN,
    &TYPE_NOT_SUBSCRIPTABLE,
    &TYPE_PACKED_ELEMENT,
    &TYPE_NO_ITEM_ASSIGN,
    &TYPE_ARG_NOT_ITERABLE,
    &TYPE_IN_STRING_LEFT,
    &TYPE_STR_UNSUPPORTED,
    &TYPE_UNHASHABLE,
    &TYPE_FOR_NOT_ITERABLE,
    &TYPE_METHOD_AS_VALUE,
    &TYPE_SET_OP,
    &TYPE_METHOD_ARITY,
    &TYPE_POW_FRACTIONAL,
    &ATTR_MISSING,
    &ATTR_NO_APPEND,
    &ATTR_NOT_FOUND,
    &ATTR_NOT_OBJECT,
    &ATTR_NO_SLOT,
    &ATTR_SLOT_RANGE,
    &INDEX_OUT_OF_RANGE,
    &INDEX_POP_EMPTY,
    &INDEX_POP_RANGE,
    &KEY_POP_EMPTY_SET,
    &INDEX_CHOICE_EMPTY,
    &KEY_MISSING,
    &VALUE_INT_PARSE,
    &VALUE_FLOAT_PARSE,
    &VALUE_NOT_IN_SEQUENCE,
    &VALUE_LIST_REMOVE,
    &VALUE_EMPTY_SEQUENCE,
    &VALUE_UNPACK_COUNT,
    &VALUE_SLICE_STEP_ZERO,
    &VALUE_RANDINT_ORDER,
    &ZERO_DIVISION,
    &FILE_NOT_FOUND,
    &INT_OVERFLOW,
    &TYPE_FLOAT_RETURNED_NON_FLOAT,
    &TYPE_UNSUPPORTED_OPERAND,
    &TYPE_INDEX_NOT_INT,
    &ROUND_OVERFLOW,
    &STOP_ITERATION,
    &TYPE_NOT_AN_ITERATOR,
    &TYPE_OBJ_NOT_ITERABLE,
    &ITER_NEEDS_EXCEPTIONS,
    &TYPE_ITER_NON_ITERATOR,
    &TYPE_FILL_CHAR,
    &TYPE_STRIP_ARG,
    &INPUT_END,
    &MATH_DOMAIN,
    &MATH_RANGE,
    &INT_FROM_INFINITY,
    &INT_FROM_NAN,
    &SHIFT_NEGATIVE,
    &POW_COMPLEX,
    &VALUE_EMPTY_SEPARATOR,
    &TYPE_JOIN_ITEM,
    &TYPE_NOT_AN_INTEGER,
    &TYPE_OPERANDS,
    &TYPE_FILE_TEXT,
    &TYPE_UPDATE_PAIRS,
    &TYPE_SET_ONE_ARGUMENT,
];
