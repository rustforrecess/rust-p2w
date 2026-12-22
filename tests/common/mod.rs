//! The probe matrix, shared by the two documents generated from it:
//! `RUNTIME_SEMANTICS.md` (what the WASM-GC backend does) and
//! `BACKEND_DIVERGENCE.md` (where the linear-memory backend disagrees).
//!
//! One matrix, two backends. Every divergence found so far was found by
//! accident; the point of sharing the list is to find them on purpose.

#![allow(dead_code)]

use std::sync::OnceLock;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};

fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut config = Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        config.wasm_exceptions(true);
        config.cranelift_opt_level(wasmtime::OptLevel::None);
        Engine::new(&config).expect("engine")
    })
}

/// What happened to one probe program.
pub enum Outcome {
    /// Compiled and ran; this is what it printed.
    Value(String),
    /// The compiler refused it. Already a compile-time error today.
    CompileError(String),
    /// It compiled, then trapped. The text is what the program printed first —
    /// our runtime writes the message and then executes `unreachable`.
    Trap(String),
}

pub fn probe(src: &str) -> Outcome {
    let wat = match rust_p2w::compile_to_wat(src) {
        Ok(w) => w,
        Err(e) => return Outcome::CompileError(e.to_string()),
    };
    let wasm = wat::parse_str(&wat).expect("invalid WAT");
    let module = Module::new(engine(), &wasm[..]).expect("module");
    let mut store: Store<Vec<u8>> = Store::new(engine(), Vec::new());
    let mut linker: Linker<Vec<u8>> = Linker::new(engine());
    define_host_stand_ins(&mut linker, engine());
    linker
        .func_wrap("env", "write_char", {
            // Fn+Send+Sync required: surrogate state as an atomic (0 = none).
            let hi = std::sync::atomic::AtomicU32::new(0);
            move |mut c: Caller<'_, Vec<u8>>, ch: i32| {
                // UTF-16 code units in (surrogate pairs across calls),
                // UTF-8 bytes out.
                let u = ch as u32 as u16;
                use std::sync::atomic::Ordering;
                let prev = hi.swap(0, Ordering::Relaxed);
                let cp: u32 = match (prev, u) {
                    (0, 0xD800..=0xDBFF) => {
                        hi.store(0x1_0000 | u as u32, Ordering::Relaxed);
                        return;
                    }
                    (p, 0xDC00..=0xDFFF) if p != 0 => {
                        let h = p & 0xFFFF;
                        0x10000 + (((h - 0xD800) << 10) | (u as u32 - 0xDC00))
                    }
                    (_, _) => u as u32,
                };
                let ch = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
                let mut buf = [0u8; 4];
                c.data_mut()
                    .extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            }
        })
        .unwrap();
    linker
        .func_wrap(
            "env",
            "write_str",
            |mut c: Caller<'_, Vec<u8>>, s: Option<wasmtime::Rooted<wasmtime::ExternRef>>| {
                let text = js_str(&mut c, &s);
                c.data_mut().extend_from_slice(text.as_bytes());
            },
        )
        .unwrap();
    linker
        .func_wrap("env", "write_i32", |mut c: Caller<'_, Vec<u8>>, v: i32| {
            c.data_mut().extend_from_slice(v.to_string().as_bytes());
        })
        .unwrap();
    linker
        .func_wrap("env", "write_f64", |mut c: Caller<'_, Vec<u8>>, v: f64| {
            let s = rust_p2w::py_float_repr(v);
            c.data_mut().extend_from_slice(s.as_bytes());
        })
        .unwrap();
    linker
        .func_wrap("env", "read_char", |_: Caller<'_, Vec<u8>>| -> i32 { -1 })
        .unwrap();
    // The per-attempt seed (42 everywhere in tests, so `import random`
    // probes pin one reproducible sequence).
    linker
        .func_wrap("env", "read_temperature", |_: Caller<'_, Vec<u8>>| -> f64 {
            rust_p2w::SIMULATED_TEMPERATURE_C
        })
        .unwrap();
    linker
        .func_wrap("env", "seed", |_: Caller<'_, Vec<u8>>| -> i32 { 42 })
        .unwrap();

    add_js_string_builtins(&mut linker);
    add_fmt_f64(&mut linker, rust_p2w::py_float_repr);
    add_parse_f64(&mut linker, rust_p2w::py_parse_float);
    add_decimal(
        &mut linker,
        rust_p2w::py_format_float,
        rust_p2w::py_round_float,
    );
    define_string_literals(&mut linker, &mut store, &module);
    let instance = match linker.instantiate(&mut store, &module) {
        Ok(i) => i,
        Err(e) => return Outcome::CompileError(format!("instantiate: {e}")),
    };
    let start = instance
        .get_typed_func::<(), i32>(&mut store, "_start")
        .expect("_start");
    let result = start.call(&mut store, ());
    let out = String::from_utf8_lossy(&store.into_data()).into_owned();
    match result {
        Ok(_) => Outcome::Value(out.trim_end().to_string()),
        Err(_) => Outcome::Trap(out.trim().to_string()),
    }
}

/// One row: the expression as written, wrapped in whatever makes it printable.
pub struct Probe {
    /// What to show in the document.
    pub shown: &'static str,
    /// The program actually compiled and run.
    pub src: &'static str,
}

const fn p(shown: &'static str, src: &'static str) -> Probe {
    Probe { shown, src }
}

/// `print(<expr>)` for the common case where the shown text IS the expression.
macro_rules! e {
    ($x:expr) => {
        p($x, concat!("print(", $x, ")\n"))
    };
}

pub struct Group {
    pub title: &'static str,
    /// Why a type-system designer should care about this group.
    pub note: &'static str,
    pub probes: Vec<Probe>,
}

pub fn groups() -> Vec<Group> {
    vec![
        Group {
            title: "Arithmetic on numbers",
            note: "`int` is **32-bit**, not 64. Arithmetic that leaves that \
                   range now TRAPS on every surface — WASM, the native \
                   runtime, and the Stepper's interpreter — rather than \
                   wrapping silently and printing a wrong answer. CPython has \
                   arbitrary-precision ints, so this is still a divergence, \
                   but a loud one; widening the value model is separate work \
                   tied to the memory model. Otherwise: mixed int/float \
                   promotes and `/` is always float division, both CPython's \
                   rules, both must survive typing.",
            probes: vec![
                e!("1 + 2"),
                e!("2 - 5"),
                e!("3 * 4"),
                e!("7 / 2"),
                e!("7 // 2"),
                e!("-7 // 2"),
                e!("7 % 2"),
                e!("-7 % 2"),
                e!("2 ** 10"),
                e!("1 + 2.5"),
                e!("3 * 1.5"),
                e!("2147483647"),
                e!("2147483648"),
                e!("2147483647 + 1"),
                e!("1000000 * 1000000"),
                e!("(45).bit_count()"),
                e!("(-5).bit_count()"),
                e!("(0).bit_count()"),
            ],
        },
        Group {
            title: "Floats",
            note: "Full fractional `**` and math.exp/log/log2/log10/pow, \
                   correctly rounded: src/crmath_core.rs (a port of \
                   CORE-MATH) is compiled to WAT for the browser \
                   (src/math_wat.rs), linked into the native runtime and \
                   called by the Stepper, so all three agree to the LAST \
                   BIT. `x ** 0.5` stays one f64.sqrt instruction. CPython \
                   defers to the PLATFORM libm, which is not correctly \
                   rounded everywhere, so a last digit can differ from a \
                   given host's CPython; where it does, p2w has the \
                   correctly rounded value.",
            probes: vec![
                e!("2.5 + 1.5"),
                e!("2.5 * 2.0"),
                e!("2.5 - 1.0"),
                e!("5.0 / 2.0"),
                e!("2.0 ** 2"),
                e!("2 ** 0.5"),
                e!("9 ** 0.5"),
                e!("2.25 ** 0.5"),
                // A computed exponent, not a literal — the check is at runtime.
                p("h = 0.5; 16 ** h", "h = 0.5\nprint(16 ** h)\n"),
                // The remaining honest gap: everything that is not a half.
                e!("8 ** 0.3333"),
                e!("2 ** 2.5"),
                e!("2 ** -1.5"),
                p("math.exp(1.0)", "import math\nprint(math.exp(1.0))\n"),
                p(
                    "read_temperature() [simulated]",
                    "print(read_temperature())\n",
                ),
                p(
                    "robot module [stand-ins]",
                    "import robot\nrobot.set_motor(50, -50)\nprint(robot.distance(0))\nprint(robot.read_line(1))\nprint(robot.tilt())\nprint(robot.tilt() >= robot.Tilt.FLIPPED)\nprint(robot.Tilt.FLIPPED)\nprint(robot.tilt_state() == robot.Tilt.LEVEL)\nprint(robot.tag_state())\nprint(robot.tag_state() == robot.Tag.FREE)\nrobot.stop()\n",
                ),
                p(
                    "robot.on_tilt / on_tag [no events without hardware]",
                    "import robot\ndef tilt_changed():\n    if robot.tilt_state() == robot.Tilt.FLIPPED:\n        print(\"help!\")\ndef tag_changed():\n    if robot.tag_state() == robot.Tag.TAGGED:\n        print(\"frozen\")\ndef setup():\n    robot.on_tag(tag_changed)\nrobot.on_tilt(tilt_changed)\nsetup()\nprint(\"waiting\")\n",
                ),
                p(
                    "random.randint(1, 6) [seed 42]",
                    "import random\nprint(random.randint(1, 6))\n",
                ),
                p("math.log(10.0)", "import math\nprint(math.log(10.0))\n"),
                p("math.log2(8.0)", "import math\nprint(math.log2(8.0))\n"),
                p(
                    "math.log10(1000.0)",
                    "import math\nprint(math.log10(1000.0))\n",
                ),
                p("math.pow(2, 10)", "import math\nprint(math.pow(2, 10))\n"),
                e!("2.0 ** 2.0"),
                e!("abs(-2.5)"),
                // fabs/floor/ceil/trunc, closed on native 2026-10-23 — the
                // first gap found in this session's parity audit (a
                // compile-time "doesn't handle math.{method}() yet" error,
                // not a trap — the mildest of the gaps closed this
                // session). floor/ceil/trunc return an int, not a float
                // (CPython's rule) — pinned on a negative input too, since
                // floor/ceil round toward DIFFERENT infinities there.
                p("math.fabs(-2.5)", "import math\nprint(math.fabs(-2.5))\n"),
                p("math.floor(2.7)", "import math\nprint(math.floor(2.7))\n"),
                p("math.floor(-2.7)", "import math\nprint(math.floor(-2.7))\n"),
                p("math.ceil(2.1)", "import math\nprint(math.ceil(2.1))\n"),
                p("math.ceil(-2.1)", "import math\nprint(math.ceil(-2.1))\n"),
                p("math.trunc(-2.9)", "import math\nprint(math.trunc(-2.9))\n"),
            ],
        },
        Group {
            title: "isinstance",
            note: "The kinds are resolved at compile time (a built-in type, a \
                   class the program defines, or a tuple of them); only the \
                   test on the value runs, so no name is looked up at \
                   runtime. As in CPython, a bool is an int, a class matches \
                   its subclasses, and a typed list is a list. Any other kind \
                   is refused before running.",
            probes: vec![
                e!("isinstance(3, int)"),
                e!("isinstance(True, int)"),
                e!("isinstance(3, bool)"),
                e!("isinstance(2.5, float)"),
                e!("isinstance(3, float)"),
                e!("isinstance('a', str)"),
                e!("isinstance([1], list)"),
                e!("isinstance((1, 2), tuple)"),
                e!("isinstance({1}, set)"),
                e!("isinstance({'a': 1}, dict)"),
                e!("isinstance(None, int)"),
                e!("isinstance(3, (str, float))"),
                e!("isinstance(3.0, (str, float))"),
                p(
                    "isinstance(Wheel(), Part)",
                    "class Part:\n    def __init__(self):\n        self.n = 0\nclass Wheel(Part):\n    def __init__(self):\n        self.n = 1\nclass Tag:\n    def __init__(self):\n        self.n = 2\nprint(isinstance(Wheel(), Part))\n",
                ),
                p(
                    "isinstance(Part(), Wheel)",
                    "class Part:\n    def __init__(self):\n        self.n = 0\nclass Wheel(Part):\n    def __init__(self):\n        self.n = 1\nclass Tag:\n    def __init__(self):\n        self.n = 2\nprint(isinstance(Part(), Wheel))\n",
                ),
                p(
                    "isinstance(Wheel(), (int, Tag, Part))",
                    "class Part:\n    def __init__(self):\n        self.n = 0\nclass Wheel(Part):\n    def __init__(self):\n        self.n = 1\nclass Tag:\n    def __init__(self):\n        self.n = 2\nprint(isinstance(Wheel(), (int, Tag, Part)))\n",
                ),
                p(
                    "isinstance(3, Part)",
                    "class Part:\n    def __init__(self):\n        self.n = 0\nclass Wheel(Part):\n    def __init__(self):\n        self.n = 1\nclass Tag:\n    def __init__(self):\n        self.n = 2\nprint(isinstance(3, Part))\n",
                ),
                p(
                    "xs: list[int] = [1, 2]; isinstance(xs, list)",
                    "xs: list[int] = [1, 2]\nprint(isinstance(xs, list))\n",
                ),
                e!("isinstance(3, Robot)"),
            ],
        },
        Group {
            title: "float() through __float__",
            note: "`float(x)` on an instance runs its class's `__float__`, \
                   as in CPython; a units class (`Inches`) uses this to \
                   hand back a plain number. The result must be a float: \
                   returning an int is CPython's TypeError, and a class \
                   without `__float__` is the usual 'expected a number'.",
            probes: vec![
                p(
                    "float(Inches(10))",
                    "class Inches:\n    def __init__(self, n):\n        self.n = n\n    def __float__(self):\n        return self.n * 2.54\nprint(float(Inches(10)))\n",
                ),
                p(
                    "float(Inches(1)) + 1.0",
                    "class Inches:\n    def __init__(self, n):\n        self.n = n\n    def __float__(self):\n        return self.n * 2.54\nprint(float(Inches(1)) + 1.0)\n",
                ),
                p(
                    "float(Count(3))  # __float__ returns an int",
                    "class Count:\n    def __init__(self, n):\n        self.n = n\n    def __float__(self):\n        return self.n\nprint(float(Count(3)))\n",
                ),
                p(
                    "float(Plain())  # no __float__",
                    "class Plain:\n    def __init__(self):\n        self.n = 0\nprint(float(Plain()))\n",
                ),
            ],
        },
        Group {
            title: "Enum",
            note: "`class C(Enum)` is lowered in the shared front end \
                   (`src/enums.rs`) to an ordinary class whose members are \
                   made once, so every surface gets the same enum. Members \
                   print as `Light.RED`, compare by identity, and iterate in \
                   declaration order. Looking a member up by value \
                   (`Light(2)`) is refused for now, as are duplicate values \
                   (CPython silently makes an alias). `class E(T, Enum)` \
                   makes members that are `T`s too (a subclass of `T`), and \
                   an enum without members can be extended, as in CPython.",
            probes: vec![
                p(
                    "print(Light.RED)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(Light.RED)\n",
                ),
                p(
                    "Light.GREEN.name, Light.GREEN.value",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(Light.GREEN.name, Light.GREEN.value)\n",
                ),
                p(
                    "repr(Light.GREEN)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(repr(Light.GREEN))\n",
                ),
                p(
                    "Light.RED == Light.RED, Light.RED == Light.GREEN",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(Light.RED == Light.RED, Light.RED == Light.GREEN)\n",
                ),
                p(
                    "for l in Light: print(l.name)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nfor l in Light:\n    print(l.name)\n",
                ),
                p(
                    "len(Light)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(len(Light))\n",
                ),
                p(
                    "isinstance(Light.RED, Light)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(isinstance(Light.RED, Light))\n",
                ),
                p(
                    "Light(2)",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint(Light(2))\n",
                ),
                p(
                    "[str(m) for m in Light]",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\n    GREEN = 2\nprint([str(m) for m in Light], {m.name: m.value for m in Light})\n",
                ),
                p(
                    "class Water(TempEnum), TempEnum(Temp, Enum)",
                    "from enum import Enum\n\n\nclass Temp:\n    def __init__(self, c, unit=\"C\"):\n        self.c = c\n        self.unit = unit\n\n    def __eq__(self, other):\n        return isinstance(other, Temp) and self.c == other.c\n\n    def __lt__(self, other):\n        return self.c < other.c\n\n    def __repr__(self):\n        return \"Temp(\" + str(self.c) + \")\"\n\n\nclass TempEnum(Temp, Enum):\n    __str__ = Enum.__str__\n    __hash__ = Enum.__hash__\n\n\nclass Water(TempEnum):\n    FREEZES = 0\n    BOILS = 100\n\n\nprint(Water.BOILS, repr(Water.BOILS), Water.BOILS.value, Water.BOILS.name)\nprint(Water.BOILS == Temp(100), Temp(50) < Water.BOILS, isinstance(Water.FREEZES, Temp))\nprint(len(Water), [str(w) for w in Water], Water.BOILS.unit)\n",
                ),
                p(
                    "extending an Enum that has members",
                    "from enum import Enum\nclass Light(Enum):\n    RED = 1\nclass More(Light):\n    BLUE = 3\n",
                ),
            ],
        },
        Group {
            title: "repr()",
            note: "`repr()` quotes strings, and on an instance runs \
                   `__repr__`, not `__str__` (CPython); objects inside a \
                   list print the same way. Native gained `repr()` and this \
                   rule on 2026-11-21.",
            probes: vec![
                e!("repr('hi')"),
                e!("repr(3)"),
                e!("repr(2.5)"),
                p(
                    "repr(Both(1))  # has __str__ and __repr__",
                    "class Both:\n    def __init__(self, n):\n        self.n = n\n    def __str__(self):\n        return 'str' + str(self.n)\n    def __repr__(self):\n        return 'Both(' + str(self.n) + ')'\nprint(repr(Both(1)))\n",
                ),
                p(
                    "print(Both(1))",
                    "class Both:\n    def __init__(self, n):\n        self.n = n\n    def __str__(self):\n        return 'str' + str(self.n)\n    def __repr__(self):\n        return 'Both(' + str(self.n) + ')'\nprint(Both(1))\n",
                ),
                p(
                    "print([Both(1), Both(2)])",
                    "class Both:\n    def __init__(self, n):\n        self.n = n\n    def __str__(self):\n        return 'str' + str(self.n)\n    def __repr__(self):\n        return 'Both(' + str(self.n) + ')'\nprint([Both(1), Both(2)])\n",
                ),
            ],
        },
        Group {
            title: "The units module (Python-written)",
            note: "`stdlib/units.py` is ordinary p2w Python, spliced into \
                   the program in the shared front end (`src/modules.rs`), \
                   and the same file CPython imports. Distances are stored \
                   in tenths of a millimetre, so whole conversions are \
                   exact; a cast scales. Angles are stored in degrees \
                   (radians convert through pi), durations in \
                   milliseconds (ms, seconds, minutes, hours exact).",
            probes: vec![
                p(
                    "feet(inches(12))",
                    "from units import mm, cm, inches, feet\nprint(feet(inches(12)))\n",
                ),
                p(
                    "inches(feet(1))",
                    "from units import mm, cm, inches, feet\nprint(inches(feet(1)))\n",
                ),
                p(
                    "inches(cm(30))",
                    "from units import mm, cm, inches, feet\nprint(inches(cm(30)))\n",
                ),
                p(
                    "mm(250) + cm(5)",
                    "from units import mm, cm, inches, feet\nprint(mm(250) + cm(5))\n",
                ),
                p(
                    "mm(250) < cm(30), mm(250) == cm(25)",
                    "from units import mm, cm, inches, feet\nprint(mm(250) < cm(30), mm(250) == cm(25))\n",
                ),
                p(
                    "float(mm(250))",
                    "from units import mm, cm, inches, feet\nprint(float(mm(250)))\n",
                ),
                p(
                    "import units; units.cm(3)",
                    "import units\nprint(units.cm(3))\n",
                ),
                p(
                    "radians(degrees(90))",
                    "from units import degrees, radians\nprint(radians(degrees(90)))\n",
                ),
                p(
                    "degrees(radians(degrees(90)))",
                    "from units import degrees, radians\nprint(degrees(radians(degrees(90))))\n",
                ),
                p(
                    "degrees(45) + degrees(45) == degrees(90)",
                    "from units import degrees, radians\nprint(degrees(45) + degrees(45) == degrees(90))\n",
                ),
                p(
                    "ms(minutes(10))",
                    "from units import ms, seconds, minutes, hours\nprint(ms(minutes(10)))\n",
                ),
                p(
                    "seconds(0.05) == ms(50)",
                    "from units import ms, seconds, minutes, hours\nprint(seconds(0.05) == ms(50))\n",
                ),
                p(
                    "minutes(hours(1.5))",
                    "from units import ms, seconds, minutes, hours\nprint(minutes(hours(1.5)))\n",
                ),
                p("from units import yards", "from units import yards\n"),
            ],
        },
        Group {
            title: "Docstrings and multi-line text",
            note: "Triple-quoted strings span lines; the lexer counts the \
                   lines inside, so errors after them keep their true line \
                   numbers. A docstring (the first statement of the module, \
                   a def, a class or a method, when it is just a string) is \
                   dropped in the shared front end: nothing reads it at \
                   runtime (no `__doc__` yet).",
            probes: vec![
                p(
                    "print(\"\"\"two\\nlines\"\"\")",
                    "print(\"\"\"two\nlines\"\"\")\n",
                ),
                p("len('''a\\nb''')", "print(len('''a\nb'''))\n"),
                p(
                    "def area(w, h): \"\"\"docstring\"\"\" ...",
                    "def area(w, h):\n    \"\"\"Return the area.\"\"\"\n    return w * h\nprint(area(3, 4))\n",
                ),
                p(
                    "class with a docstring",
                    "class Lap:\n    \"\"\"Counts laps.\"\"\"\n    def __init__(self):\n        \"\"\"Start at zero.\"\"\"\n        self.n = 0\nprint(Lap().n)\n",
                ),
                p(
                    "def f(): \"\"\"only a docstring\"\"\"",
                    "def f():\n    \"\"\"Only a docstring.\"\"\"\nprint(f())\n",
                ),
                p(
                    "error after a 3-line string: line 4",
                    "x = \"\"\"a\nb\nc\"\"\"\nprint(missing_name)\n",
                ),
            ],
        },
        Group {
            title: "Operators on your own classes: /, unary -, reflected",
            note: "`a / b` runs `__truediv__`, `-a` runs `__neg__`, and when \
                   the left operand has no method for the operator, the \
                   right one's reflected method runs: `2 * v` is \
                   `v.__rmul__(2)`, as in CPython. These are what a numpy \
                   array needs (`2 * a`, `1 - a`, `a / a.max()`, `-a`).",
            probes: vec![
                p(
                    "V(6) * 2",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(V(6) * 2)\n",
                ),
                p(
                    "2 * V(6)",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(2 * V(6))\n",
                ),
                p(
                    "10 + V(6)",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(10 + V(6))\n",
                ),
                p(
                    "10 - V(6)",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(10 - V(6))\n",
                ),
                p(
                    "V(6) / 4",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(V(6) / 4)\n",
                ),
                p(
                    "12 / V(6)",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(12 / V(6))\n",
                ),
                p(
                    "-V(6)",
                    "class V:\n    def __init__(self, x):\n        self.x = x\n    def __str__(self):\n        return 'V(' + str(self.x) + ')'\n    def __mul__(self, k):\n        return V(self.x * k)\n    def __rmul__(self, k):\n        return V(k * self.x)\n    def __radd__(self, k):\n        return V(k + self.x)\n    def __rsub__(self, k):\n        return V(k - self.x)\n    def __truediv__(self, k):\n        return V(self.x / k)\n    def __rtruediv__(self, k):\n        return V(k / self.x)\n    def __neg__(self):\n        return V(-self.x)\nprint(-V(6))\n",
                ),
                p(
                    "2 * P()  # no __rmul__",
                    "class P:\n    def __init__(self):\n        self.x = 1\nprint(2 * P())\n",
                ),
            ],
        },
        Group {
            title: "The @ operator",
            note: "`a @ b` is matrix multiplication: no built-in type \
                   defines it (as in CPython), so it runs the left \
                   operand's `__matmul__`, else the right one's \
                   `__rmatmul__`; `@=` works the same way. A numpy-style \
                   array is what defines it. `@` between two plain numbers \
                   or with text can never work, so it is refused before \
                   running.",
            probes: vec![
                p(
                    "M(2) @ M(3)",
                    "class M:\n    def __init__(self, k):\n        self.k = k\n    def __matmul__(self, o):\n        return M(self.k * o.k)\n    def __rmatmul__(self, n):\n        return M(n[0] * self.k)\nprint((M(2) @ M(3)).k)\n",
                ),
                p(
                    "[5] @ M(3)  # __rmatmul__",
                    "class M:\n    def __init__(self, k):\n        self.k = k\n    def __matmul__(self, o):\n        return M(self.k * o.k)\n    def __rmatmul__(self, n):\n        return M(n[0] * self.k)\nprint(([5] @ M(3)).k)\n",
                ),
                p(
                    "m @= M(4)",
                    "class M:\n    def __init__(self, k):\n        self.k = k\n    def __matmul__(self, o):\n        return M(self.k * o.k)\n    def __rmatmul__(self, n):\n        return M(n[0] * self.k)\nm = M(2)\nm @= M(4)\nprint(m.k)\n",
                ),
                p("[1, 2] @ [3, 4]", "print([1, 2] @ [3, 4])\n"),
                p("2 @ 3", "print(2 @ 3)\n"),
            ],
        },
        Group {
            title: "Default arguments in methods",
            note: "A method's last parameters may have defaults, as in \
                   CPython: `Sensor('ir')` fills in `every_ms=100`. A \
                   default is a plain value (a number, a string, \
                   True, False or None): a list or dict default would \
                   be made once and shared by every call in Python, so \
                   it is refused with the `=None` fix.",
            probes: vec![
                p(
                    "Sensor('ir').describe()",
                    "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nprint(Sensor('ir').describe())\n",
                ),
                p(
                    "Sensor('ir', 20, 'mm').describe('*')",
                    "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nprint(Sensor('ir', 20, 'mm').describe('*'))\n",
                ),
                p(
                    "super() with defaults",
                    "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nprint(Sonar('front').describe())\n",
                ),
                p(
                    "through a list (dispatch)",
                    "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nfor s in [Sensor('a', 5), Sonar('b')]:\n    print(s.describe())\n",
                ),
                p(
                    "too many arguments",
                    "class Sensor:\n    def __init__(self, name, every_ms=100, unit='cm'):\n        self.name = name\n        self.every_ms = every_ms\n        self.unit = unit\n    def describe(self, prefix='> '):\n        return prefix + self.name + ' ' + str(self.every_ms) + self.unit\nclass Sonar(Sensor):\n    def __init__(self, name):\n        super().__init__(name)\n    def describe(self, prefix='sonar: '):\n        return super().describe(prefix) + '|' + super().describe()\nprint(Sensor('ir').describe('a', 'b'))\n",
                ),
                p(
                    "def f(self, path=[])",
                    "class Route:\n    def f(self, path=[]):\n        return path\nprint(Route().f())\n",
                ),
            ],
        },
        Group {
            title: "a[i, j] and __setitem__",
            note: "`a[i, j]` is one tuple index, `a[(i, j)]`, as in \
                   CPython: a dict takes it as a key, and a class \
                   receives it in `__getitem__` / `__setitem__` (what a \
                   grid or a numpy-style array uses). `g[i, j] = v` runs \
                   `g.__setitem__((i, j), v)`. On a list of lists it is \
                   CPython's TypeError: write `a[i][j]`. Slices inside \
                   (`a[0, 1:3]`) are refused for now.",
            probes: vec![
                p(
                    "g[1, 2] = 7.5",
                    "class Grid:\n    def __init__(self, rows, cols):\n        self.cols = cols\n        self.cells = [0.0] * (rows * cols)\n    def __getitem__(self, at):\n        r, c = at\n        return self.cells[r * self.cols + c]\n    def __setitem__(self, at, value):\n        r, c = at\n        self.cells[r * self.cols + c] = value\ng = Grid(2, 3)\ng[1, 2] = 7.5\nprint(g[1, 2], g.cells)\n",
                ),
                p(
                    "g[0, 1] += 2",
                    "class Grid:\n    def __init__(self, rows, cols):\n        self.cols = cols\n        self.cells = [0.0] * (rows * cols)\n    def __getitem__(self, at):\n        r, c = at\n        return self.cells[r * self.cols + c]\n    def __setitem__(self, at, value):\n        r, c = at\n        self.cells[r * self.cols + c] = value\ng = Grid(2, 3)\ng[0, 1] += 2\nprint(g[0, 1])\n",
                ),
                p(
                    "g[spot]",
                    "class Grid:\n    def __init__(self, rows, cols):\n        self.cols = cols\n        self.cells = [0.0] * (rows * cols)\n    def __getitem__(self, at):\n        r, c = at\n        return self.cells[r * self.cols + c]\n    def __setitem__(self, at, value):\n        r, c = at\n        self.cells[r * self.cols + c] = value\ng = Grid(2, 3)\nspot = (1, 0)\ng[spot] = 4.0\nprint(g[1, 0])\n",
                ),
                p(
                    "d[2, 3] = 'goal'",
                    "d = {}\nd[0, 0] = 'start'\nd[2, 3] = 'goal'\nprint(d, d[2, 3])\n",
                ),
                p(
                    "[[1, 2], [3, 4]][0, 1]",
                    "a = [[1, 2], [3, 4]]\nprint(a[0, 1])\n",
                ),
                p(
                    "no __setitem__",
                    "class G:\n    pass\ng = G()\ng[0, 1] = 5\n",
                ),
                p("a[0, 1:3]", "a = [[1, 2, 3]]\nprint(a[0, 1:3])\n"),
            ],
        },
        Group {
            title: "Trigonometry",
            note: "sin/cos/tan/asin/acos/atan/atan2/hypot/tanh, correctly \
                   rounded, from the same CORE-MATH port as exp/log \
                   (bit-identical on WASM, native and the Stepper); \
                   radians/degrees are CPython's own one multiply \
                   by pi/180. Robots need these for heading and distance to \
                   x/y, the bearing to a target, and latitude/longitude to \
                   metres. `from math import pi` binds a float where the \
                   import runs, as in CPython. Outside a function's domain \
                   see \"Numbers with no answer\".",
            probes: vec![
                p(
                    "math.sin(math.radians(30))",
                    "import math\nprint(math.sin(math.radians(30)))\n",
                ),
                p(
                    "math.cos(math.radians(60))",
                    "import math\nprint(math.cos(math.radians(60)))\n",
                ),
                p(
                    "math.tan(math.radians(45))",
                    "import math\nprint(math.tan(math.radians(45)))\n",
                ),
                p("math.asin(1.0)", "import math\nprint(math.asin(1.0))\n"),
                p("math.acos(0.5)", "import math\nprint(math.acos(0.5))\n"),
                p("math.atan(1.0)", "import math\nprint(math.atan(1.0))\n"),
                p(
                    "math.atan2(1.0, 1.0)",
                    "import math\nprint(math.atan2(1.0, 1.0))\n",
                ),
                p(
                    "math.degrees(math.atan2(-1, -1))",
                    "import math\nprint(math.degrees(math.atan2(-1, -1)))\n",
                ),
                p("math.hypot(3, 4)", "import math\nprint(math.hypot(3, 4))\n"),
                p(
                    "math.tanh(0.5), tanh(-2)",
                    "from math import tanh\nprint(tanh(0.5), tanh(-2))\n",
                ),
                p(
                    "math.degrees(math.pi)",
                    "import math\nprint(math.degrees(math.pi))\n",
                ),
                p(
                    "math.radians(180)",
                    "import math\nprint(math.radians(180))\n",
                ),
                p(
                    "from math import pi, e, tau",
                    "from math import pi, e, tau\nprint(pi, e, tau)\n",
                ),
                p(
                    "from math import pi, inside a function",
                    "def half_turn():\n    from math import pi\n    return pi\nprint(half_turn())\n",
                ),
                p(
                    "odometry: drive 100 mm at heading 90",
                    "from math import sin, cos, radians\nh = radians(90)\nprint(round(100 * cos(h), 6), round(100 * sin(h), 6))\n",
                ),
                p(
                    "bearing and distance to a target",
                    "from math import atan2, hypot, degrees\nprint(round(degrees(atan2(300, 400)), 3), hypot(400, 300))\n",
                ),
                p(
                    "0.001 degrees of longitude at 41.6 N, in metres",
                    "import math\nprint(round(0.001 * 111000.0 * math.cos(math.radians(41.6)), 3))\n",
                ),
            ],
        },
        Group {
            title: "Division by zero",
            note: "Traps with a clear message. Proving these away needs \
                   interval analysis or an SMT solver; the message may simply \
                   be the right answer for a beginner.",
            probes: vec![e!("1 / 0"), e!("1 // 0"), e!("1 % 0"), e!("1.0 / 0.0")],
        },
        Group {
            title: "Booleans are integers",
            note: "CPython's rule, and it means a type system cannot treat \
                   `bool` as unrelated to `int`.",
            probes: vec![
                e!("True + True"),
                e!("True * 5"),
                e!("1 == 1.0"),
                e!("True == 1"),
                e!("True.bit_count()"),
            ],
        },
        Group {
            title: "Strings",
            note: "`+` joins and `*` repeats — which is exactly why `-` on \
                   strings surprises students: two of the three arithmetic \
                   operators they know do work. Ordering comparisons ARE \
                   supported and lexicographic, matching CPython — including \
                   the two results that surprise people: uppercase sorts \
                   before lowercase, and a prefix is smaller than the word it \
                   begins.",
            probes: vec![
                e!("'ab' + 'cd'"),
                e!("'ab' * 3"),
                e!("3 * 'ab'"),
                e!("'abc'[1]"),
                e!("len('abc')"),
                e!("'a' < 'b'"),
                e!("'pear' < 'apple'"),
                e!("'a' <= 'a'"),
                e!("'b' > 'a'"),
                e!("'b' >= 'c'"),
                // Uppercase sorts before lowercase (code-point order), and a
                // prefix is smaller than the word it starts — the two results
                // that surprise people, so they are pinned.
                e!("'Zoe' < 'amy'"),
                e!("'app' < 'apple'"),
                // Non-ASCII: len/index/iteration mean CODE POINTS (CPython's
                // rule). Until 2026-08-22 the three surfaces gave three
                // different answers here (UTF-16 units / UTF-8 bytes / code
                // points) — and no probe was non-ASCII, so nothing noticed.
                e!("len('café')"),
                e!("len('🦀')"),
                e!("'café'[3]"),
                e!("'a🦀b'[1]"),
                p("for c in 'héé'", "for c in 'héé':\n    print(c)\n"),
                e!("'ab' - 'b'"),
                e!("'ab' + 1"),
                e!("1 + 'ab'"),
                e!("'ab' / 2"),
                // Case/strip methods, closed on native 2026-10-23 (previously
                // native-only had no string methods at all — WASM compiled,
                // native hit a hard "method not supported" trap). ASCII-only
                // on every surface by design (ASCII case shift is a single
                // in-range byte check; a non-ASCII UTF-8 byte is always
                // >= 0x80 and never mistaken for one), which is why 'café'
                // comes back with its accent untouched.
                e!("'  Hello World  '.strip()"),
                e!("'  Hello World  '.lstrip()"),
                e!("'  Hello World  '.rstrip()"),
                e!("'Hello World'.upper()"),
                e!("'Hello World'.lower()"),
                e!("'hELLO wORLD'.capitalize()"),
                e!("'hELLO wORLD'.title()"),
                e!("'café'.upper()"),
                // split/join, closed on native 2026-10-23 — previously the
                // one method that didn't just trap on native: it hung
                // (spin-looped), the generic "unknown method" trap's own
                // device-emulation behavior, with zero output to explain why.
                e!("'  a  bb   c  '.split()"),
                e!("'a,,b,'.split(',')"),
                e!("'xy'.split('')"),
                e!("', '.join(['a', 'bb', 'c'])"),
                e!("'-'.join([])"),
                // find/count/index/startswith/endswith/isdigit/isalpha/
                // zfill/replace, closed on native 2026-10-23 — same shape
                // as split/join: these hung rather than erroring. `count`/
                // `index` are generic (list/tuple get them for free too,
                // via the same `$py_count`/`$py_index_of` dispatch WASM
                // already used — see the List methods group below).
                e!("'abcabc'.find('bc')"),
                e!("'abcabc'.find('zz')"),
                e!("'abcabc'.count('bc')"),
                e!("'abcabc'.index('ca')"),
                e!("'hello'.startswith('he')"),
                e!("'hello'.endswith('lo')"),
                e!("'123'.isdigit()"),
                e!("'abc'.isalpha()"),
                e!("'42'.zfill(5)"),
                e!("'-42'.zfill(5)"),
                e!("'abcabc'.replace('a', 'XY')"),
                p(
                    "'abc'.index('zz') [ValueError]",
                    "print('abc'.index('zz'))\n",
                ),
            ],
        },
        Group {
            title: "Where a wrong type is caught TODAY",
            note: "⭐ The core table. Every `trap` row is a runtime failure a \
                   type checker could turn into a compile error with a span. \
                   Every `compile error` row is one that already is.",
            probes: vec![
                p("age = '12'; age + 1", "age = '12'\nprint(age + 1)\n"),
                p("n = 5; n[0]", "n = 5\nprint(n[0])\n"),
                p("n = 5; len(n)", "n = 5\nprint(len(n))\n"),
                p("n = 5; n.append(1)", "n = 5\nn.append(1)\n"),
                p("n = 5; for x in n", "n = 5\nfor x in n:\n    print(x)\n"),
                p("x: int = 'no'", "x: int = 'no'\nprint(x)\n"),
                p(
                    "def f() -> int: return 'x'",
                    "def f() -> int:\n    return 'x'\nprint(f())\n",
                ),
                p(
                    "def f(n: int) called with str",
                    "def f(n: int) -> int:\n    return n\nprint(f('x'))\n",
                ),
                p("wrong arity", "def f(a, b):\n    return a\nprint(f(1))\n"),
                p(
                    "return on some paths only",
                    "def f(n):\n    if n > 0:\n        return 1\nprint(f(0))\n",
                ),
                p(
                    "retry loop: while True with the return inside",
                    "def pick() -> int:\n    while True:\n        n = 3\n        if n > 2:\n            return n\nprint(pick())\n",
                ),
                p("call a number", "total = 5\nprint(total(3))\n"),
                p(
                    "read before assignment",
                    "def f():\n    return q + 1\nprint(f())\n",
                ),
            ],
        },
        Group {
            title: "Lists",
            note: "Index errors are the classic runtime failure. `for i in \
                   range(len(xs))` is the shape interval analysis would need \
                   to recognise to prove them away without a solver.",
            probes: vec![
                e!("[1, 2, 3][0]"),
                e!("[1, 2, 3][-1]"),
                e!("[1, 2, 3][5]"),
                e!("[1, 2, 3] + [4]"),
                e!("[0] * 3"),
                e!("len([1, 2, 3])"),
                e!("[1, 2, 3][1:3]"),
                e!("[1, 2, 3][::2]"),
                e!("[1, 2, 3][::0]"),
                e!("[1, 'two', 3.0]"),
                p(
                    "mixed list, element used",
                    "xs = [1, 'two']\nprint(xs[0] + 1)\n",
                ),
                // count/index, closed on native 2026-10-23 — the SAME
                // py_count/py_index_of dispatch that closed str.count/
                // str.index (see the Strings group above).
                e!("[1, 2, 3, 2].count(2)"),
                e!("[1, 2, 3, 2].index(2)"),
                // sort/reverse/extend/insert, closed on native 2026-10-23 —
                // same shape as the earlier string-method closures: these
                // all mutate in place and return None, so the probe mutates
                // then prints, rather than printing the call itself.
                p(
                    "xs = [3, 1, 2]; xs.sort(); xs",
                    "xs = [3, 1, 2]\nxs.sort()\nprint(xs)\n",
                ),
                p(
                    "xs = [1, 2, 3]; xs.reverse(); xs",
                    "xs = [1, 2, 3]\nxs.reverse()\nprint(xs)\n",
                ),
                p(
                    "xs = [1, 2]; xs.extend([3, 4]); xs",
                    "xs = [1, 2]\nxs.extend([3, 4])\nprint(xs)\n",
                ),
                p(
                    "xs = [1, 2, 3]; xs.insert(1, 9); xs",
                    "xs = [1, 2, 3]\nxs.insert(1, 9)\nprint(xs)\n",
                ),
            ],
        },
        Group {
            title: "Dicts and sets",
            note: "`dict.get(k, default)` is the Pythonic answer that removes \
                   the need to catch KeyError — worth teaching before \
                   exceptions are even discussed.",
            probes: vec![
                e!("{'a': 1}['a']"),
                e!("{'a': 1}['b']"),
                e!("{'a': 1}.get('b', 0)"),
                e!("'a' in {'a': 1}"),
                e!("len({1, 2, 2})"),
                e!("{1, 2} | {3}"),
                e!("{1, 2} & {2, 3}"),
                // update/clear/setdefault/keys/values/items, closed on
                // native 2026-10-23 — same shape as the list/string method
                // closures above: these used to hang on native, not error.
                p(
                    "d={'a':1}; d.update({'b':2}); d",
                    "d = {'a': 1}\nd.update({'b': 2})\nprint(d)\n",
                ),
                p(
                    "d={'a':1}; d.clear(); d",
                    "d = {'a': 1}\nd.clear()\nprint(d)\n",
                ),
                p(
                    "d={'a':1}; d.setdefault('b',2); d",
                    "d = {'a': 1}\nd.setdefault('b', 2)\nprint(d)\n",
                ),
                e!("{'a': 1, 'b': 2}.keys()"),
                e!("{'a': 1, 'b': 2}.values()"),
                e!("{'a': 1, 'b': 2}.items()"),
            ],
        },
        Group {
            title: "Conversions",
            note: "The `input()` -> `int()` path is where beginners meet types \
                   whether or not the language has them.",
            probes: vec![
                e!("int('42')"),
                e!("int('abc')"),
                // The value model is i32: a parse that doesn't fit is a LOUD
                // OverflowError on every surface (it silently wrapped once).
                e!("int('99999999999')"),
                e!("int('2147483648')"),
                e!("int('-2147483648')"),
                e!("int(3.9)"),
                e!("int(-3.9)"),
                e!("float('1.5')"),
                e!("float('abc')"),
                e!("str(42)"),
                e!("round(2.5)"),
                e!("round(3.5)"),
            ],
        },
        Group {
            title: "Truthiness and comparison across types",
            note: "Comparing unlike things is where Python's own rules are \
                   least obvious, so it is where a checker's message matters \
                   most.",
            probes: vec![
                e!("bool(0)"),
                e!("bool('')"),
                e!("bool([])"),
                e!("1 == 'one'"),
                e!("1 < 'one'"),
            ],
        },
        Group {
            title: "Unpacking",
            note: "A length mismatch is checkable statically whenever both \
                   sides are literals.",
            probes: vec![
                p("a, b = 1, 2", "a, b = 1, 2\nprint(a + b)\n"),
                p("a, b = 1, 2, 3", "a, b = 1, 2, 3\nprint(a)\n"),
                p("a, b = [1, 2]", "a, b = [1, 2]\nprint(a + b)\n"),
            ],
        },
        Group {
            title: "First-class functions (monomorphic case)",
            note: "A function value may only ever come from directly naming \
                   a known top-level `def` (never computed), so `fnval.rs` \
                   resolves every binding that provably holds exactly one \
                   function to a direct call at compile time, before either \
                   backend runs — neither sees anything but ordinary calls.",
            probes: vec![
                p(
                    "g = double; g(7)",
                    "def double(x):\n    return x * 2\ng = double\nprint(g(7))\n",
                ),
                p(
                    "apply(double, 5)",
                    "def double(x):\n    return x * 2\ndef apply(f, x):\n    return f(x)\nprint(apply(double, 5))\n",
                ),
            ],
        },
        Group {
            title: "sorted(xs, key=...)",
            note: "Decorate-sort-undecorate, built as ordinary synthesized \
                   Python AST (list literal, `.append`, `for`) run through \
                   the normal statement compiler on both backends — the \
                   sort-by-key step itself is the one new runtime primitive \
                   (`$py_sorted_by_key` / `p2w_sorted_by_key`), which \
                   mutates and returns the SAME pairs list, mirroring \
                   `sorted`'s own separation from its callers.",
            probes: vec![
                p(
                    "sorted(xs, key=len)",
                    "words = ['kiwi', 'fig', 'banana', 'ox']\nprint(sorted(words, key=len))\n",
                ),
                p(
                    "sorted(xs, key=len, reverse=True)",
                    "words = ['kiwi', 'fig', 'banana', 'ox']\nprint(sorted(words, key=len, reverse=True))\n",
                ),
                p(
                    "sorted(xs, key=<user def>)",
                    "def neg(x):\n    return 0 - x\nnums = [3, 1, 4, 1, 5]\nprint(sorted(nums, key=neg))\n",
                ),
            ],
        },
        Group {
            title: "Object attributes in fixed slots",
            note: "An object's attributes are fixed by its class \
                   (docs/CLASS_LAYOUT.md), so each has a slot: inherited ones \
                   at the base's index in every subclass, `self.x` in a method \
                   read and written directly, other objects through the \
                   attribute's id. A class variable set through an instance \
                   shadows it for that instance only.",
            probes: vec![
                p(
                    "subclass, class-variable shadow, set from outside",
                    "class Base:\n    count = 10\n    def __init__(self):\n        self.a = 1\n    def bump(self):\n        self.count = self.count + 1\n        return self.count\nclass Kid(Base):\n    def __init__(self):\n        super().__init__()\n        self.b = 2\n    def total(self):\n        return self.a + self.b\ndef poke(o):\n    o.a = 50\n    return o.a\nk = Kid()\nprint(k.total())\nprint(k.bump(), k.bump(), Base.count)\nprint(poke(k), k.total())\nother = Base()\nprint(other.count, other.a)\n",
                ),
                p(
                    "a subclass's class variable read through a base method",
                    "class M:\n    def __init__(self):\n        self.speed = 1\n    def get(self):\n        return self.speed\nclass Fast(M):\n    speed = 50\n    def __init__(self):\n        pass\nprint(M().get(), Fast().get())\n",
                ),
                p(
                    "a comprehension variable named self",
                    "class A:\n    def __init__(self, n):\n        self.m = n + \"-m\"\n        self.n = n + \"-n\"\n    def names(self, others):\n        return [self.n for self in others]\nclass Z:\n    def __init__(self):\n        self.a = \"z-a\"\n        self.m = \"z-m\"\n        self.n = \"z-n\"\nprint(A(\"A\").names([Z()]))\n",
                ),
                p(
                    "the value is evaluated before the object",
                    "class A:\n    def __init__(self):\n        self.x = 0\ng = A()\nh = g\ndef f():\n    global g\n    g = A()\n    return 5\ng.x = f()\nprint(g.x, h.x)\nxs = [1, 2, 3]\ndef k():\n    global xs\n    xs = [9, 9, 9]\n    return 7\nxs[0] = k()\nprint(xs)\n",
                ),
                p(
                    "attributes as unpacking targets",
                    "class P:\n    def __init__(self, a, b):\n        self.a, self.b = a, b\n    def swap(self):\n        self.a, self.b = self.b, self.a\np = P(\"x\", [1])\np.swap()\nprint(p.a, p.b)\n",
                ),
                p(
                    "__init__ calls a helper that sets attributes",
                    "class R:\n    def __init__(self):\n        self.reset()\n    def reset(self):\n        self.speed = 0\n        self.heading = 0\n    def go(self):\n        self.speed = 1\n        return self.speed\nr = R()\nprint(r.go(), r.heading)\n",
                ),
            ],
        },
        Group {
            title: "Method calls",
            note: "A call `obj.m(args)` goes through the class's method table \
                   on WASM (docs/CLASS_LAYOUT.md, step 4) and a class-id \
                   switch natively; both must agree with CPython on \
                   overriding, inherited methods, `super()`, operator \
                   methods, and a class that defines a method named like a \
                   builtin one (`append`, `count`, `index`, `upper`, `keys`), \
                   which must not disturb lists and strings.",
            probes: vec![
                p(
                    "overriding, super, builtin-named methods, dunders, construction in a loop",
                    "class Shape:\n    def __init__(self, name):\n        self.name = name\n    def area(self):\n        return 0\n    def describe(self):\n        return self.name + \" \" + str(self.area())\n    def scaled(self, k, extra):\n        return self.area() * k + extra\n\nclass Square(Shape):\n    def __init__(self, side):\n        super().__init__(\"square\")\n        self.side = side\n    def area(self):\n        return self.side * self.side\n\nclass Tall(Square):\n    def describe(self):\n        return \"tall \" + super().describe()\n\nclass Bag:\n    def __init__(self):\n        self.items = []\n    def append(self, x):\n        self.items.append(x * 2)\n    def count(self, x):\n        return 100\n    def index(self, x):\n        return -1\n    def upper(self):\n        return \"BAG\"\n    def keys(self):\n        return [\"k\"]\n\nclass Plain:\n    def hello(self):\n        return \"hi\"\n\nclass Vec:\n    def __init__(self, x):\n        self.x = x\n    def __add__(self, other):\n        return Vec(self.x + other.x)\n    def __eq__(self, other):\n        return self.x == other.x\n    def __str__(self):\n        return \"Vec(\" + str(self.x) + \")\"\n    def __len__(self):\n        return 3\n\nshapes = [Shape(\"blob\"), Square(3), Tall(2)]\nfor s in shapes:\n    print(s.describe(), s.scaled(2, 1))\n\nb = Bag()\nb.append(5)\nprint(b.items, b.count(1), b.index(1), b.upper(), b.keys())\nprint([1, 2, 2].count(2), \"abc\".upper(), \"abc\".index(\"b\"))\nprint(Plain().hello())\nprint(Vec(1) + Vec(2), Vec(1) == Vec(1), len(Vec(0)))\n\ndef apply(o):\n    return o.area()\nprint(apply(Square(4)), apply(Shape(\"s\")))\n\nmade = [Square(n) for n in range(3)]\nprint([m.area() for m in made])\n",
                ),
                p(
                    "a class variable set through a subclass's name",
                    "class G:\n    count = 20\n    def bump(self):\n        return self.count\nclass K(G):\n    pass\nclass L(K):\n    pass\nprint(G.count, K.count, L.count)\nK.count = 7\nprint(G.count, K.count, L.count)\nprint(G().bump(), K().bump(), L().bump())\nG.count = 30\nprint(G.count, K.count, L.count)\nL.count = L.count + 1\nprint(G.count, K.count, L.count)\n",
                ),
                p(
                    "one subclass takes a different number of arguments",
                    "class A:\n    def add(self, k):\n        return k + 1\nclass C(A):\n    def add(self, k, j):\n        return k + j\nprint(A().add(1), C().add(1, 2))\nfor o in [A(), C()]:\n    print(o.add(1))\n",
                ),
            ],
        },
        Group {
            title: "Float text and float parsing",
            note: "`str(x)`, f-strings and collections give a float's \
                   CPython-exact text, and `float(\"...\")` is correctly \
                   rounded with CPython's rules (whitespace, inf/nan, one \
                   underscore between digits). On WASM the host formats and \
                   parses (`fmt_f64`, `is_f64`, `parse_f64`); a parser in \
                   the guest made `float(\"0.3\")` 0.30000000000000004.",
            probes: vec![
                p(
                    "str(), f-strings and collections of floats",
                    "x = 3.25\nprint(str(x), str(1.0), str(-0.5), str(1e16), str(1.5e-7), str(0.1 + 0.2))\nprint(f\"x is {x}\", f\"{x} and {2.0}\", \"v=\" + str(x * 2))\nprint(str([1.5, 2.0]), str((0.5,)), str({\"k\": 2.5}))\nclass Distance:\n    def __init__(self, mm: float):\n        self.mm = mm\n    def __str__(self) -> str:\n        return str(self.mm) + \" mm\"\nprint(Distance(304.8), str(float(\"inf\")), str(2.0 ** 70))\n",
                ),
                p(
                    "float() of decimal strings is correctly rounded",
                    "print(float(\"0.3\"), float(\"1.15\"), float(\"123.456\"), float(\"2.675\"))\nprint(float(\"0.3\") == 0.3, float(\"1e22\"), float(\"1.7976931348623157e308\"), float(\"5e-324\"))\nprint(float(\"  1.5  \"), float(\"1_000.5\"), float(\"nan\"), float(\"Infinity\"), float(\"-INF\"), float(\".5\"), float(\"5.\"))\n",
                ),
                p(
                    "float() of text that isn't a number",
                    "print(float(\"abc\"))\n",
                ),
            ],
        },
        Group {
            title: "Float fields",
            note: "An attribute whose every assignment in the program is \
                   provably a float is stored raw in the object \
                   (docs/CLASS_LAYOUT.md, step 3), so `self.x + self.v` \
                   allocates nothing. One int write keeps a field boxed \
                   (`mixed` below prints 0, then 1.0), so only the \
                   representation changes, never what a program prints.",
            probes: vec![p(
                "float fields, a mixed field, a subclass, access from a function and a loop",
                "class Body:\n    def __init__(self):\n        self.x = 0.0\n        self.v = 1.5\n        self.n = 0\n        self.mixed = 0\n    def step(self):\n        self.x = self.x + self.v\n        self.n = self.n + 1\n        self.mixed = self.mixed + 0.5\n    def speed_up(self, by: float):\n        self.v = self.v * by\n    def where(self):\n        t = self.x\n        return t / 2.0\n\nclass Rocket(Body):\n    def __init__(self):\n        super().__init__()\n        self.fuel = 10.0\n    def burn(self):\n        self.fuel = self.fuel - 2.5\n        self.step()\n        return self.fuel\n\ndef nudge(b):\n    b.x = b.x + 0.25\n    return b.x\n\nb = Body()\nprint(b.x, b.v, b.n, b.mixed)\nb.step()\nb.step()\nprint(b.x, b.v, b.n, b.mixed)\nb.speed_up(2.0)\nprint(b.v, b.where())\nprint(nudge(b), b.x > 3.0, b.x == 3.25)\nprint(\"x is\", b.x, b.v, [b.x, b.v])\nr = Rocket()\nprint(r.burn(), r.x, r.fuel, nudge(r))\nbodies = [Body(), Rocket()]\ntotal = 0.0\nfor it in bodies:\n    it.step()\n    total = total + it.x\nprint(total)\nb.x = b.x * -1.0\nprint(b.x, abs(b.x), int(b.x), round(b.x))\n",
            )],
        },
        Group {
            title: "Comprehension variables have their own scope",
            note: "As in Python 3, a comprehension's loop variables don't leak: \
                   `x = 5; ys = [x * 2 for x in range(3)]` leaves `x` at 5. The \
                   shared front end renames them inside the comprehension, so \
                   both backends agree by construction. The first iterable is \
                   evaluated in the enclosing scope, and a nested \
                   comprehension can read the outer one's variables.",
            probes: vec![
                p(
                    "module, function, dict, first iterable, nesting, tuple targets, packed",
                    "x = 5\nys = [x * 2 for x in range(3)]\nprint(x, ys)\ndef f():\n    x = 7\n    ys = [x * 2 for x in range(3)]\n    d = {x: x + 1 for x in range(2)}\n    return x, ys, d\nprint(f())\nx = [1, 2, 3]\nprint([x * 10 for x in x])\nrows = [[1, 2], [3, 4]]\nprint([v for row in rows for v in row if v % 2 == 0])\nprint([[x + y for y in range(2)] for x in range(3)])\nprint([[x for x in range(x)] for x in range(3)])\npairs = [(1, \"a\"), (2, \"b\")]\na = \"outer\"\nprint([a * 2 for a, b in pairs], a)\nnums: list[int] = [1, 2, 3]\nsq: list[int] = [n * n for n in nums]\nn = 99\nprint(sq, n)\n",
                ),
                p(
                    "a comprehension variable named self leaves self alone",
                    "class A:\n    def __init__(self, n):\n        self.n = n\n    def others(self, xs):\n        ys = [self.n for self in xs]\n        return ys, self.n\nprint(A(\"a\").others([A(\"z\")]))\n",
                ),
            ],
        },
        Group {
            title: "global",
            note: "A function's `global` names are the module's variables: \
                   assigning one sets the module variable on both backends, \
                   from a def, a method, a loop variable, an unpacking and a \
                   lifted nested def. Natively they are `@g_<name>` globals, \
                   always boxed; in WASM, module globals the inference leaves \
                   boxed because a function writes them.",
            probes: vec![
                p(
                    "counter",
                    "score = 0\ndef hit():\n    global score\n    score = score + 1\nhit()\nhit()\nprint(score)\n",
                ),
                p(
                    "created",
                    "def setup():\n    global name\n    name = \"robot\"\nsetup()\nprint(name)\n",
                ),
                p(
                    "retype",
                    "x = 1\ndef f():\n    global x\n    x = \"now a string\"\nf()\nprint(x)\n",
                ),
                p(
                    "loopvar",
                    "total = 0\ndef add_all():\n    global total, i\n    for i in range(4):\n        total += i\nadd_all()\nprint(total, i)\n",
                ),
                p(
                    "method",
                    "best = 0\nclass Bot:\n    def score(self, n):\n        global best\n        if n > best:\n            best = n\nb = Bot()\nb.score(3)\nb.score(1)\nprint(best)\n",
                ),
                p(
                    "nested",
                    "x = 5\ndef outer():\n    x = 1\n    def inner():\n        global x\n        x = x + 10\n    inner()\n    return x\nprint(outer(), x)\n",
                ),
                p(
                    "unpack",
                    "a = 0\nb = 0\ndef swap():\n    global a, b\n    a, b = 1, 2\nswap()\nprint(a, b)\n",
                ),
                p("toplevel", "global q\nq = 3\nprint(q)\n"),
            ],
        },
        Group {
            title: "Leaving a with",
            note: "`__exit__` runs once on every way out of the body, after a `return`'s value is worked out, as in CPython (docs/EXCEPTIONS.md, rule 19). The parser places the calls, so both backends agree by construction.",
            probes: vec![
                p(
                    "break and continue",
                    "class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print('in', self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print('out', self.n)\nfor i in range(4):\n    with G(i) as g:\n        if i == 1:\n            continue\n        if i == 2:\n            break\n        print('body', i)\nprint('end')\n",
                ),
                p(
                    "return t(5): the value, then __exit__",
                    "class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print('in', self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print('out', self.n)\ndef t(x):\n    print('t', x)\n    return x\ndef f():\n    with G('a') as g:\n        return t(5)\nprint(f())\n",
                ),
                p(
                    "nested, inner first",
                    "class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print('in', self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print('out', self.n)\ndef f(n):\n    for i in range(2):\n        with G('a') as a:\n            with G('b') as b:\n                if n == 0:\n                    break\n                if n == 1:\n                    return 'r'\n            print('between')\n    return 'end'\nfor n in range(3):\n    print(f(n))\n",
                ),
                p(
                    "a loop inside keeps its own break",
                    "class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print('in', self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print('out', self.n)\nwith G('a') as a:\n    for i in range(5):\n        if i == 2:\n            break\n        print(i)\n    print('body')\n",
                ),
                p(
                    "returns a list[int]",
                    "class G:\n    def __init__(self, n):\n        self.n = n\n    def __enter__(self):\n        print('in', self.n)\n        return self\n    def __exit__(self, a, b, c):\n        print('out', self.n)\ndef f(n: int) -> list[int]:\n    xs: list[int] = [n]\n    with G('a') as g:\n        return xs\na = f(3)\nb = [9, 9]\nprint(a, b)\n",
                ),
            ],
        },
        Group {
            title: "Augmented assignment works out its target once",
            note: "`xs[f()] += g()` calls `f` once, before `g`, as in CPython. The parser stores the parts of the target whenever reading them again could differ.",
            probes: vec![
                p(
                    "xs[t(1)] += t(5)",
                    "def t(x):\n    print('t', x)\n    return x\nxs = [1, 2]\nxs[t(1)] += t(5)\nprint(xs)\n",
                ),
                p(
                    "b[t(1)][t(0)] += t(10)",
                    "def t(x):\n    print('t', x)\n    return x\nb = [[1, 2], [3, 4]]\nb[t(1)][t(0)] += t(10)\nprint(b)\n",
                ),
                p(
                    "c[q.pop()] += 1",
                    "q = [0, 1, 1]\nc = [0, 0]\nwhile len(q) > 0:\n    c[q.pop()] += 1\nprint(c, q)\n",
                ),
                p(
                    "the right side changes self.i",
                    "class P:\n    def __init__(self):\n        self.i = 0\n        self.xs = [10, 20]\n    def step(self):\n        self.i = 1\n        return 5\n    def go(self):\n        self.xs[self.i] += self.step()\np = P()\np.go()\nprint(p.xs, p.i)\n",
                ),
                p(
                    "the right side changes a global index",
                    "i = 0\nxs = [10, 20]\ndef step():\n    global i\n    i = 1\n    return 5\nxs[i] += step()\nprint(xs)\n",
                ),
            ],
        },
        Group {
            title: "Loop variables",
            note: "The loop keeps its own counter, so changing the variable doesn't change the loop. Afterwards it holds the last value, or what it held before if the loop never ran, as in CPython.",
            probes: vec![
                p(
                    "after a loop",
                    "def f():\n    for i in range(3):\n        pass\n    for j in range(10, 0, -3):\n        pass\n    return i, j\nprint(f())\n",
                ),
                p(
                    "changed in the body",
                    "def f():\n    for i in range(4):\n        i += 1\n        print(i)\n    return i\nprint(f())\n",
                ),
                p(
                    "a loop that never runs",
                    "def f():\n    i = 7\n    for i in range(0):\n        pass\n    return i\nprint(f())\n",
                ),
                p(
                    "a nested loop on the same variable",
                    "def f():\n    for i in range(2):\n        for i in range(3):\n            pass\n        print(i)\nf()\n",
                ),
                p(
                    "reused for text",
                    "def f():\n    i = 'a'\n    for i in range(2):\n        print(i)\n    i = 'b'\n    return i\nprint(f())\n",
                ),
                p(
                    "over a list[int]",
                    "def f(xs: list[int]):\n    v = 9\n    for v in xs:\n        v = v * 2\n    return v\nprint(f([]), f([4]))\n",
                ),
            ],
        },
        Group {
            title: "Variables with no value yet",
            note: "Reading one is a NameError wherever it happens, even when the value is only passed on. The analysis (src/unset.rs) is shared: a variable that could be read too early is checked at each read, and every other one is proved set and costs nothing.",
            probes: vec![
                p(
                    "set in one branch",
                    "def f(a):\n    if a:\n        x = 1\n    return x\nprint(f(True))\nprint(f(False))\n",
                ),
                p(
                    "typed, set in one branch",
                    "def f(a: bool) -> float:\n    if a:\n        x: float = 1.5\n    return x\nprint(f(True))\nprint(f(False))\n",
                ),
                p(
                    "a loop variable",
                    "def f(n):\n    for i in range(n):\n        pass\n    return i\nprint(f(3))\nprint(f(0))\n",
                ),
                p(
                    "only passed on",
                    "def g(v):\n    return 1\ndef f(a):\n    if a:\n        n = 0\n    return g(n)\nprint(f(True))\nprint(f(False))\n",
                ),
                p(
                    "only copied",
                    "def f(a):\n    if a:\n        s = [1]\n    t = s\n    return 5\nprint(f(True))\nprint(f(False))\n",
                ),
                p(
                    "added to",
                    "def f(a):\n    if a:\n        s = 'a'\n    s += 'b'\n    return s\nprint(f(True))\nprint(f(False))\n",
                ),
                p(
                    "a global read too early",
                    "def f():\n    return g\nprint('start')\nprint(f())\ng = 5\n",
                ),
                p(
                    "a global read too early by a method",
                    "class A:\n    def m(self):\n        return g + 1\na = A()\nprint('start')\nprint(a.m())\ng = 5\n",
                ),
                p(
                    "every branch sets it",
                    "def f(a):\n    if a == 1:\n        x = 'one'\n    elif a == 2:\n        x = 'two'\n    else:\n        return 'none'\n    return x\nprint(f(1), f(2), f(3))\n",
                ),
            ],
        },
        Group {
            title: "Numbers with no answer",
            note: "CPython's errors, not nan or a wrapped number: a math function asked for an answer it doesn't have, a float with no whole number, a shift by a negative amount. A whole number past 32 bits is an overflow however it was made. nan and infinity that go in still come out. Float powers are correctly rounded on every surface.",
            probes: vec![
                p(
                    "float powers, to the last digit",
                    "for b in [2.45, 13.1, 9.81, 0.6]:\n    print(b ** 2, b ** 21, b ** -3)\nprint(10.0 ** -320, 2 ** -3)\n",
                ),
                p(
                    "0, 1 and -1 to a huge power",
                    "n = 2000000001\nprint(1 ** n, (-1) ** n, (-1) ** (n + 1), 0 ** n)\n",
                ),
                p(
                    "inf and nan pass through",
                    "import math\nx = 1e308 * 10\nn = x - x\nprint(math.sqrt(x), math.exp(-x), math.log(x), math.sqrt(n), x ** 2, math.hypot(1.7e308, 1.7e308))\n",
                ),
                p(
                    "shifts",
                    "print(1 << 30, -1 << 31, 0 << 99, 5 >> 40, -5 >> 40)\n",
                ),
                p(
                    "math.sqrt(-1.0)",
                    "import math\nx = -1.0\nprint(math.sqrt(x))\n",
                ),
                p("math.log(0)", "import math\nx = 0\nprint(math.log(x))\n"),
                p("math.asin(2)", "import math\nx = 2\nprint(math.asin(x))\n"),
                p(
                    "math.exp(1000)",
                    "import math\nx = 1000\nprint(math.exp(x))\n",
                ),
                p(
                    "math.pow(0, -1)",
                    "import math\nx = 0\nprint(math.pow(x, -1))\n",
                ),
                p("0 ** -1", "x = 0\nn = -1\nprint(x ** n)\n"),
                p("2 ** 31", "n = 31\nprint(2 ** n)\n"),
                p("int(inf)", "x = 1e308 * 10\nprint(int(x))\n"),
                p("round(nan)", "x = 1e308 * 10\nprint(round(x - x))\n"),
                p(
                    "nan compares as False",
                    "inf = 1e308 * 10\nnan = inf - inf\nprint(nan < 1.0, nan > 1.0, nan <= nan, nan >= nan, 1 < nan, nan == nan, nan != nan)\nprint(max(2.0, inf), min(-inf, 0), inf > 1e308)\n",
                ),
                p("int(3e9)", "x = 3e9\nprint(int(x))\n"),
                p("1 << 31", "n = 31\nprint(1 << n)\n"),
                p("1 << -1", "n = -1\nprint(1 << n)\n"),
                p("(-8.0) ** 0.5", "x = -8.0\nprint(x ** 0.5)\n"),
            ],
        },
        Group {
            title: "Keys, and errors that name their class",
            note: "A dict key or set member can't be a list, a dict, a set, or a tuple holding one, whether storing or looking up. Every runtime error a program can cause starts with CPython's class, on both backends, because `except` will match on it (docs/EXCEPTIONS.md).",
            probes: vec![
                p(
                    "tuple keys and set lookups",
                    "d = {}\nk = (1, (2, 'a'))\nd[k] = 1\ns = {1, (2, 3)}\nprint(d[k], k in d, (2, 3) in s, {1} in s)\n",
                ),
                p(
                    "a dict literal, pair by pair",
                    "def t(x):\n    print(x)\n    return x\nd = {t('a'): t(1), t('b'): t(2), t('a'): t(3)}\nprint(d, len(d))\n",
                ),
                p(
                    "d.pop(key, default)",
                    "d = {1: 'a', 2: [5]}\nprint(d.pop(9, 0), d.pop(1, 0), d)\nx = d.pop(2, [])\nprint(x, d, d.pop(2, [7]))\n",
                ),
                p(
                    "set methods take any iterable",
                    "s = {1, 2}\nprint(sorted(s.union([2, 3])), s.issubset([1, 2, 3]), s.issuperset((1,)))\n",
                ),
                p("d[[2]] = 1", "d = {}\nk = [2]\nd[k] = 1\n"),
                p("{(1, [2]): 1}", "k = (1, [2])\nprint({k: 1})\n"),
                p("[2] in d", "d = {1: 1}\nk = [2]\nprint(k in d)\n"),
                p("[2] in a set", "s = {1}\nk = [2]\nprint(k in s)\n"),
                p("text.split('')", "s = ''\nprint('ab'.split(s))\n"),
                p(
                    "join() of a number",
                    "def f(a):\n    return ','.join(a)\nprint(f(['a', 2]))\n",
                ),
                p(
                    "a method text doesn't have",
                    "def f(a):\n    return a.pop()\nprint(f([[1], 'ab'][0]))\nprint(f([[1], 'ab'][1]))\n",
                ),
                p(
                    "a method with too few arguments",
                    "class A:\n    def m(self, x):\n        return x\ndef f(o):\n    return o.m()\nprint(f([1, A()][1]))\n",
                ),
                p(
                    "d.update(5)",
                    "d = {1: 1}\ndef f(a):\n    d.update(a)\nf([{2: 2}, 5][1])\n",
                ),
            ],
        },
        Group {
            title: "repr() and str() ask once",
            note: "A class's `__repr__` runs once each time its text is wanted, as in CPython. Native used to ask twice, once for the length and once for the text, and wrote past its memory when the second was longer.",
            probes: vec![
                p(
                    "repr runs once",
                    "class R:\n    def __init__(self):\n        self.n = 0\n    def __repr__(self):\n        print('asked')\n        self.n = self.n + 1\n        return 'R' * self.n\nr = R()\nprint(str([r]), repr(r), f'{(r, 1)}')\nprint([r])\n",
                ),
                p(
                    "a container's text comes whole",
                    "class R:\n    def __repr__(self):\n        print('asked')\n        return 'R'\nr = R()\nprint({'a': r})\nprint('x', [r, (r, 1)], {1: [r]}, 'y')\nclass B:\n    def __repr__(self):\n        raise ValueError('no repr')\nprint('before', [1, B()])\n",
                ),
                p(
                    "repr that grows",
                    "class G:\n    def __init__(self):\n        self.n = 1\n    def __repr__(self):\n        self.n = self.n * 40\n        return 'g' * self.n\ng = G()\nkeep = ['before']\ns = str([g])\nafter = ['after']\nprint(len(s), len(repr(g)), keep, after)\n",
                ),
                p(
                    "str of text is itself",
                    "a = 'hi'\nb = str(a)\nb += '!'\nprint(a, b, str(12), str('é' * 40) == 'é' * 40)\n",
                ),
            ],
        },
        Group {
            title: "sum() of floats",
            note: "Adding floats one at a time loses a little at each step. `sum()` keeps what was lost and puts it back at the end, as CPython does from 3.12 on, so ten 0.1s come to 1.0. A loop with `+=` still gives 0.9999999999999999, in CPython too.",
            probes: vec![
                p(
                    "ten tenths",
                    "steps = [0.1] * 10\ntotal = 0.0\nfor s in steps:\n    total += s\nprint(total, sum(steps))\n",
                ),
                p(
                    "a big number in the middle",
                    "print(sum([1e16, 1.0, -1e16]), sum([3.3, 1e17, 4.4, -1e17, 0.1]))\n",
                ),
                p(
                    "ints among the floats",
                    "print(sum([1, 0.1, 0.2, 0.3]), sum([0.1, 0.2, 1, 0.3, True, 0.4]), sum([1, 2, 3]))\n",
                ),
                p(
                    "a place to start",
                    "print(sum([0.1, 0.2], 10), sum([0.1, 0.2], start=0.3), sum([4, 5], 6), sum([], 2.5))\n",
                ),
                p(
                    "past the largest float",
                    "print(sum([1e308, 1e308, -1e308]), sum([-0.0]))\n",
                ),
                p("start must be a number", "print(sum([1, 2], 'a'))\n"),
            ],
        },
    ]
}

// --- wasm:js-string polyfill ------------------------------------------------
//
// ONE implementation, shared with the fuel harness (src/harness.rs — the
// REFERENCE HOST) by path-include: the `run` feature is off in the test
// profile, so the tests cannot reach it through the library.
#[path = "../../src/js_string_host.rs"]
mod js_string_host;
pub use js_string_host::{
    add_decimal, add_fmt_f64, add_js_string_builtins, add_parse_f64, define_string_literals, js_str,
};

/// Every host-module import (`robot_tilt`, ...) answering with the table's
/// stand-in, so these programs run here exactly as with nothing attached.
fn define_host_stand_ins(linker: &mut Linker<Vec<u8>>, engine: &Engine) {
    use rust_p2w::HostTy;
    use wasmtime::{FuncType, Val, ValType};
    let vt = |t: HostTy| {
        if t == HostTy::Float {
            ValType::F64
        } else {
            ValType::I32
        }
    };
    for m in rust_p2w::HOST_MODULES {
        for f in m.fns {
            let params: Vec<ValType> = f.params.iter().map(|(_, t)| vt(*t)).collect();
            let results: Vec<ValType> = if f.ret == HostTy::None {
                vec![]
            } else {
                vec![vt(f.ret)]
            };
            let (ret, value) = (f.ret, f.stand_in);
            linker
                .func_new(
                    "env",
                    &f.import_name(m.name),
                    FuncType::new(engine, params, results),
                    move |_, _, out| {
                        match ret {
                            HostTy::None | HostTy::Handler => {}
                            HostTy::Float => out[0] = Val::F64(value.to_bits()),
                            HostTy::Int | HostTy::Bool => out[0] = Val::I32(value as i32),
                        }
                        Ok(())
                    },
                )
                .expect("define host stand-in");
        }
    }
}
