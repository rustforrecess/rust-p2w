//! Execution tests: compile to WAT, run the WASM for real (wasmtime with
//! WASM-GC enabled, with the same `env.write_char` / `env.write_i32` host
//! imports the browser harness provides), and compare stdout against what
//! CPython prints.
//!
//! WAT-validation tests can't catch miscompiles that produce well-formed but
//! wrong code (bitwise `and`, truncating `//`, re-evaluated range bounds…) —
//! these can.

use std::sync::OnceLock;
mod common;

use wasmtime::{Caller, Config, Engine, Linker, Module, OptLevel, Store};

/// One shared Engine for the whole suite: Engine is internally refcounted
/// and Send+Sync (sharing is the documented pattern), and opt-level None
/// skips Cranelift optimization — these programs run in microseconds, so
/// compile time dominates the suite.
fn engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut config = Config::new();
        config.wasm_gc(true);
        config.wasm_function_references(true);
        config.wasm_exceptions(true);
        config.cranelift_opt_level(OptLevel::None);
        Engine::new(&config).expect("engine")
    })
}

/// Host I/O state: the output buffer plus a stdin byte buffer with a cursor
/// (so `env.read_char` can serve `input()`).
struct Io {
    out: Vec<u8>,
    input: Vec<u8>,
    pos: usize,
    /// String-marshalling scratch + the pushed-arg stack (for s_*/report).
    args: Vec<String>,
    /// Field store + reverse-marshalling result buffer (set_field/get_field).
    fields: std::collections::HashMap<String, String>,
}

/// Compile and execute `src` with no stdin.
fn execute(src: &str) -> (String, Result<i32, wasmtime::Error>) {
    execute_io(src, "")
}

/// Compile and execute `src`, feeding `stdin` to `input()`; returns everything
/// written via the host imports plus `_start`'s result (Err = trapped).
fn execute_io(src: &str, stdin: &str) -> (String, Result<i32, wasmtime::Error>) {
    let wat = rust_p2w::compile_to_wat(src).unwrap_or_else(|e| panic!("compile failed: {e}"));
    let wasm = wat::parse_str(&wat).unwrap_or_else(|e| panic!("invalid WAT: {e}\n---\n{wat}"));

    let module = Module::new(engine(), &wasm[..]).expect("module");
    let mut store: Store<Io> = Store::new(
        engine(),
        Io {
            out: Vec::new(),
            input: stdin.as_bytes().to_vec(),
            pos: 0,
            args: Vec::new(),
            fields: std::collections::HashMap::new(),
        },
    );
    let mut linker: Linker<Io> = Linker::new(engine());
    define_host_stand_ins(&mut linker, engine());
    linker
        .func_wrap("env", "write_char", {
            // Fn+Send+Sync required: surrogate state as an atomic (0 = none).
            let hi = std::sync::atomic::AtomicU32::new(0);
            move |mut caller: Caller<'_, Io>, c: i32| {
                // UTF-16 code units in (surrogate pairs across calls),
                // UTF-8 bytes out (see common/mod.rs).
                let u = c as u32 as u16;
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
                let c = char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER);
                let mut buf = [0u8; 4];
                caller
                    .data_mut()
                    .out
                    .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        })
        .unwrap();
    linker
        .func_wrap(
            "env",
            "write_str",
            |mut caller: Caller<'_, Io>, s: Option<wasmtime::Rooted<wasmtime::ExternRef>>| {
                let text = common::js_str(&mut caller, &s);
                caller.data_mut().out.extend_from_slice(text.as_bytes());
            },
        )
        .unwrap();
    linker
        .func_wrap("env", "write_i32", |mut caller: Caller<'_, Io>, v: i32| {
            caller
                .data_mut()
                .out
                .extend_from_slice(v.to_string().as_bytes());
        })
        .unwrap();
    linker
        .func_wrap("env", "write_f64", |mut caller: Caller<'_, Io>, v: f64| {
            // CPython-exact float repr (same helper the IDE host and the native
            // runtime use), so the differential oracle agrees on every value.
            let s = rust_p2w::py_float_repr(v);
            caller.data_mut().out.extend_from_slice(s.as_bytes());
        })
        .unwrap();
    // read_char: next stdin byte, or -1 at EOF (matches the browser harness).
    linker
        .func_wrap("env", "read_char", |mut caller: Caller<'_, Io>| -> i32 {
            let d = caller.data_mut();
            if d.pos < d.input.len() {
                let b = d.input[d.pos];
                d.pos += 1;
                b as i32
            } else {
                -1
            }
        })
        .unwrap();
    // seed: host-provided per-attempt integer (fixed in tests for determinism).
    linker
        .func_wrap("env", "seed", |_caller: Caller<'_, Io>| -> i32 { 42 })
        .unwrap();
    linker
        .func_wrap("env", "read_temperature", |_: Caller<'_, Io>| -> f64 {
            rust_p2w::SIMULATED_TEMPERATURE_C
        })
        .unwrap();
    // String marshalling + report (the platform REPORT capability): build each
    // pushed string from bytes; report() drains [score, trace] and echoes them.
    // Zero-copy arg push: the externref IS the string.
    linker
        .func_wrap(
            "env",
            "s_str",
            |mut caller: Caller<'_, Io>, s: Option<wasmtime::Rooted<wasmtime::ExternRef>>| {
                let text = s
                    .expect("s_str: null")
                    .data(&mut caller)
                    .expect("externref data")
                    .expect("host data")
                    .downcast_ref::<String>()
                    .expect("s_str: not a string")
                    .clone();
                caller.data_mut().args.push(text);
            },
        )
        .unwrap();
    linker
        .func_wrap("env", "report", |mut caller: Caller<'_, Io>, score: f64| {
            let d = caller.data_mut();
            let trace = d.args.pop().unwrap_or_default();
            d.out
                .extend_from_slice(format!("report: score={score:.1} trace={trace}").as_bytes());
        })
        .unwrap();
    // evidence(key, value): a structured observable; the test host drains
    // [key, value] and echoes each (accumulates across calls).
    linker
        .func_wrap("env", "evidence", |mut caller: Caller<'_, Io>| {
            let d = caller.data_mut();
            let value = d.args.pop().unwrap_or_default();
            let key = d.args.pop().unwrap_or_default();
            d.out
                .extend_from_slice(format!("evidence: {key}={value}\n").as_bytes());
        })
        .unwrap();
    // Field storage: set_field stores [key, value]; get_field reads via
    // gf_fetch (length, after popping the key) + gf_read (chunks into scratch).
    linker
        .func_wrap("env", "set_field", |mut caller: Caller<'_, Io>| {
            let d = caller.data_mut();
            let value = d.args.pop().unwrap_or_default();
            let key = d.args.pop().unwrap_or_default();
            d.fields.insert(key, value);
        })
        .unwrap();
    linker
        .func_wrap(
            "env",
            "gf_fetch",
            |mut caller: Caller<'_, Io>| -> wasmtime::Rooted<wasmtime::ExternRef> {
                let d = caller.data_mut();
                let key = d.args.pop().unwrap_or_default();
                let value = d.fields.get(&key).cloned().unwrap_or_default();
                wasmtime::ExternRef::new(&mut caller, value).expect("alloc externref")
            },
        )
        .unwrap();

    common::add_js_string_builtins(&mut linker);
    common::add_fmt_f64(&mut linker, rust_p2w::py_float_repr);
    common::add_parse_f64(&mut linker, rust_p2w::py_parse_float);
    common::add_decimal(
        &mut linker,
        rust_p2w::py_format_float,
        rust_p2w::py_round_float,
    );
    common::define_string_literals(&mut linker, &mut store, &module);
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), i32>(&mut store, "_start")
        .expect("_start export with i32 result");
    let result = start.call(&mut store, ());
    let out = String::from_utf8(store.into_data().out).expect("output is UTF-8");
    (out, result)
}

/// Run a program expected to succeed; returns its output.
fn run(src: &str) -> String {
    let (out, result) = execute(src);
    let exit = result.expect("execution trapped");
    assert_eq!(exit, 0, "_start exit code");
    out
}

#[track_caller]
fn assert_output(src: &str, expected: &str) {
    assert_eq!(run(src), expected, "program:\n{src}");
}

/// `from math import ...`: bare names route to the same lowering as
/// `math.name(...)`, and a later `def` of the same name shadows the import,
/// matching CPython's later-binding-wins.
#[test]
fn a_pass_body_class_is_a_variant_with_nothing_of_its_own() {
    // `class Buzzer(Part): pass` — the leaf of a data definition. It
    // inherits construction and attributes and adds nothing.
    assert_output(
        "class Part:\n    def __init__(self, pin: int):\n        self.pin = pin\n\
         class Motor(Part):\n    def speed(self) -> int:\n        return 3 * self.pin * self.pin\n\
         class Buzzer(Part):\n    pass\n\
         b = Buzzer(4)\nprint(b.pin)\nprint(Motor(2).speed())\n",
        "4\n12\n",
    );
}

#[test]
fn from_import_binds_bare_math_names() {
    assert_output(
        "from math import sqrt, exp
print(sqrt(2.0))
print(sqrt(16))
print(exp(1.0))
",
        "1.4142135623730951
4.0
2.718281828459045
",
    );
    assert_output(
        "from math import sqrt
def sqrt(x):
    return 99
print(sqrt(4.0))
",
        "99
",
    );
}

/// The vendored math is correctly rounded (the CORE-MATH port,
/// src/crmath_core.rs), so every row is the true value, which is also what
/// CPython prints: exp(1.0) is math.e, 2.718281828459045, and 2 ** 2.5 is
/// 5.656854249492381 (libm, used before, said 5.65685424949238).
#[test]
fn math_is_correctly_rounded() {
    assert_output(
        "import math
print(math.exp(1.0))
print(math.log(10.0))
print(math.log2(8.0))
print(math.log10(1000.0))
print(math.pow(2, 10))
print(math.pow(9, 0.5))
",
        "2.718281828459045
2.302585092994046
3.0
3.0
1024.0
3.0
",
    );
    assert_output(
        "print(2 ** 2.5)
print(2 ** -1.5)
print(8 ** 0.3333)
print(2.0 ** 2.0)
",
        "5.656854249492381
0.3535533905932738
1.999861375368307
4.0
",
    );
    // The one-instruction sqrt fast path is not disturbed by the library.
    assert_output(
        "print(2 ** 0.5)
",
        "1.4142135623730951
",
    );
}

#[track_caller]
fn assert_io(src: &str, stdin: &str, expected: &str) {
    let (out, result) = execute_io(src, stdin);
    assert_eq!(result.expect("execution trapped"), 0, "_start exit code");
    assert_eq!(out, expected, "program:\n{src}");
}

/// Run a program that is expected to raise: returns everything written
/// before the trap (which includes the runtime's error message).
fn run_expect_error(src: &str) -> String {
    let (out, result) = execute(src);
    assert!(
        result.is_err(),
        "expected a runtime error, program ran fine:\n{out}"
    );
    out
}

#[test]
fn read_temperature_is_a_float_from_the_host() {
    let src = "t: float = read_temperature()\nprint(t)\nprint(t + 1.5)\nprint(t > 20.0)";
    assert_eq!(run(src), "21.0\n22.5\nTrue\n");
    let wat = rust_p2w::compile_to_wat(src).unwrap();
    assert!(rust_p2w::capabilities(&wat).contains(&"read_temperature".to_string()));
}

/// The robot module with nothing attached: every call reaches the host and
/// the stand-ins come back, wrapped by stdlib/robot.py in their units and
/// states. The expected text is CPython's, with stdlib/ on its path.
#[test]
fn robot_module_reaches_the_host() {
    let src = "import robot\nrobot.set_motor(50, -50)\nprint(robot.distance(0))\nprint(robot.read_line(1))\nprint(robot.tilt())\nprint(robot.tilt() >= robot.Tilt.FLIPPED)\nprint(robot.Tilt.FLIPPED)\nprint(robot.tilt_state() == robot.Tilt.LEVEL)\nprint(robot.tag_state())\nprint(robot.tag_state() == robot.Tag.FREE)\nrobot.stop()\n";
    assert_eq!(
        run(src),
        "2000.0 mm\nFalse\n0.0 degrees\nFalse\nTilt.FLIPPED\nTrue\nTag.FREE\nTrue\n"
    );
    let wat = rust_p2w::compile_to_wat(src).unwrap();
    let caps = rust_p2w::capabilities(&wat);
    for name in [
        "robot_set_motor",
        "robot__distance_mm",
        "robot__tilt_deg",
        "robot_stop",
    ] {
        assert!(caps.contains(&name.to_string()), "{caps:?}");
    }
    // Only what the program calls is imported.
    assert!(!caps.contains(&"robot_on_tilt".to_string()), "{caps:?}");
    // Including through robot.py: a program that only stops reaches no
    // sensor, though the file's wrappers call them.
    let caps =
        rust_p2w::capabilities(&rust_p2w::compile_to_wat("import robot\nrobot.stop()\n").unwrap());
    assert_eq!(
        caps.iter()
            .filter(|c| c.starts_with("robot"))
            .collect::<Vec<_>>(),
        ["robot_stop"],
        "{caps:?}"
    );
}

#[test]
fn robot_module_errors_name_the_students_own_words() {
    let err = rust_p2w::compile_to_wat("import robot\nrobot.speed(5)\n").unwrap_err();
    assert!(err.contains("robot has no attribute 'speed'"), "{err}");
    let err = rust_p2w::compile_to_wat("import robot\nrobot.set_motor(5)\n").unwrap_err();
    assert!(err.contains("takes 2 argument(s), got 1"), "{err}");
    // A misspelling is matched against everything robot shares, the
    // Python-written names included.
    let err = rust_p2w::try_compile("import robot\nprint(robot.tlt())\n").unwrap_err();
    assert!(err.kid_report().contains("tilt"), "{}", err.kid_report());
    let err = rust_p2w::try_compile("import robot\nprint(robot.Tlit.FLIPPED)\n").unwrap_err();
    assert!(err.kid_report().contains("Tilt"), "{}", err.kid_report());
    let err = rust_p2w::compile_to_wat("from robot import set_motor\n").unwrap_err();
    assert!(err.contains("write `import robot`"), "{err}");
    let err = rust_p2w::compile_to_wat("import robut\n").unwrap_err();
    assert!(err.contains("math, random and robot"), "{err}");
}

/// Real programs through real WASM, so the kid layer is checked against
/// what's actually printed rather than strings written by hand.
#[test]
fn runtime_errors_get_a_kid_explanation() {
    for (src, want) in [
        ("xs = [1, 2]\nprint(xs[5])", "past the end of the list"),
        (
            "print(\"ok\")\nd = {\"speed\": 1}\nprint(d[\"sped\"])",
            "no key",
        ),
        ("a = 1\nb = 0\nprint(a // b)", "can't divide by zero"),
        ("print(int(\"abc\"))", "`abc` isn't a whole number"),
        (
            "def go(n):\n    for x in n:\n        print(x)\ngo(5)",
            "a whole number, just one value",
        ),
        (
            "class Robot:\n    def __init__(self):\n        self.speed = 1\nr = Robot()\nprint(r.wings)",
            "doesn't have a part called `wings`",
        ),
    ] {
        let output = run_expect_error(src);
        let kid = rust_p2w::explain_runtime_error(&output)
            .unwrap_or_else(|| panic!("no explanation for {output:?}"));
        assert!(kid.contains(want), "{src}: {kid}");
        assert!(kid.contains("Try: "), "{src}: {kid}");
    }
}

#[track_caller]
fn assert_raises(src: &str, message_contains: &str) {
    let out = run_expect_error(src);
    assert!(
        out.contains(message_contains),
        "expected {message_contains:?} in output, got:\n{out}\nprogram:\n{src}"
    );
}

/// CPython lets six set methods take several sets at once; here each takes
/// one, and says what to write. An instance's own method of that name is
/// still called with all its arguments.
#[test]
fn a_set_method_takes_one_argument() {
    let says = "a set method takes one argument here";
    for call in [
        "a.union({2}, {3})",
        "a.intersection({2}, {3})",
        "a.difference({2}, {3})",
        "a.update({2}, {3})",
        "a.intersection_update({2}, {3})",
        "a.difference_update({2}, {3}, {4})",
    ] {
        assert_raises(&format!("a = {{1}}\n{call}\n"), says);
    }
    assert_output(
        "class Crew:\n    def union(self, a, b):\n        return a + b\n\n\nprint(Crew().union(2, 3))\n",
        "5\n",
    );
}

/// A promise on a function that has a docstring: the checks the promise
/// adds go after the docstring, which must stay the first line.
#[test]
fn ensures_on_a_function_with_a_docstring() {
    assert_output(
        "from contracts import ensures\n\n\n@ensures(lambda n, result: result >= 0)\ndef square(n: int) -> int:\n    \"\"\"The square of n.\"\"\"\n    return n * n\n\n\nprint(square(-3))\n",
        "9\n",
    );
}

/// `match` says what to write instead, and `match` as an ordinary name
/// still works.
#[test]
fn match_is_refused_with_what_to_write_instead() {
    let err = rust_p2w::compile_to_wat("state = 1\nmatch state:\n    case 1:\n        print(1)\n")
        .expect_err("match isn't in the subset");
    let text = err.to_string();
    assert!(
        text.contains("`match` isn't supported") && text.contains("`if`, `elif` and `else`"),
        "{text}"
    );
    assert_output(
        "match = 3\ncounts = {1: match}\nif match == 3:\n    print(match, counts[1])\n",
        "3 3\n",
    );
}

// --- pass: an explicit no-op statement ---

/// `**` on an instance: __pow__, else the right operand's __rpow__
/// (`2 ** c`), before the number paths (a float exponent of 0.5 included).
#[test]
fn pow_dispatches_to_pow_and_rpow() {
    assert_output(
        "class Cell:\n    def __init__(self, v):\n        self.v = v\n    def __repr__(self):\n        return \"Cell(\" + repr(self.v) + \")\"\n    def __pow__(self, k):\n        return Cell(self.v ** k)\n    def __rpow__(self, base):\n        return Cell(base ** self.v)\nc = Cell(3)\nprint(c ** 2)\nprint(2 ** c)\nprint(c ** 0.5)\nprint(Cell(2.0) ** -1)\n",
        "Cell(9)\nCell(8)\nCell(1.7320508075688772)\nCell(0.5)\n",
    );
}

#[test]
fn pass_is_a_no_op() {
    // `pass` as an empty body in a def, a loop, and an if — all no-ops. The
    // program compiles and runs; the surrounding statements still execute.
    assert_output(
        "def greet():\n    pass\ngreet()\nfor i in range(3):\n    pass\nif True:\n    pass\nprint(\"done\")\n",
        "done\n",
    );
    // A loop whose body is only `pass` still iterates (a counter proves it).
    assert_output(
        "n = 0\nfor i in range(4):\n    pass\n    n = n + 1\nprint(n)\n",
        "4\n",
    );
}

// --- type annotations: parsed, but runtime-ignored like Python ---

#[test]
fn type_annotations_compile_and_are_ignored() {
    // Annotated params and a return type compile and run identically for
    // truthful annotations — and scalar ones now TYPE the wasm signature
    // (raw i32/f64 params/result, the typed call convention).
    assert_output(
        "def add(a: int, b: int) -> int:\n    return a + b\nprint(add(2, 3))",
        "5\n",
    );
    // A LYING scalar annotation is a COMPILE error now (type checker, phase
    // C rule 4) — it never reaches either backend's runtime. The message
    // quotes the promise and names the line it was made on.
    let err =
        rust_p2w::compile_to_wat("def label(x: str) -> int:\n    return x\nprint(label(\"hi\"))")
            .expect_err("a lying annotation must not compile");
    assert!(err.contains("promises to give back"), "{err}");
    // A subscripted type annotation (list[int]) is accepted too.
    assert_output(
        "def total(xs: list[int]) -> int:\n    s = 0\n    for v in xs:\n        s += v\n    return s\nprint(total([1, 2, 3]))",
        "6\n",
    );
}

// --- import random: seeded, guest-side, deterministic per attempt ---

#[test]
fn random_is_deterministic_from_the_host_seed() {
    // The host seed (42 in this harness) fully determines every draw: the
    // PRNG is guest-side xorshift64*, so the same program replays exactly —
    // per attempt, and identically on every backend. These digits are OURS
    // (not CPython's Mersenne Twister), pinned like the libm digits.
    assert_output(
        "import random
print(random.randint(1, 100))
print(random.random())
xs = [1, 2, 3, 4, 5]
random.shuffle(xs)
print(xs)
print(random.choice(xs))
from random import randint
print(randint(1, 6))",
        "70
0.3458877553122256
[1, 2, 3, 5, 4]
1
2
",
    );
    // random.seed(n) rebases the sequence deterministically.
    assert_output(
        "import random
random.seed(7)
print(random.randint(1, 10))
random.seed(7)
print(random.randint(1, 10))",
        "3
3
",
    );
}

#[test]
fn random_error_cases() {
    assert_raises(
        "import random
print(random.randint(5, 1))",
        "ValueError: randint(a, b) needs a <= b",
    );
    assert_raises(
        "import random
xs = []
print(random.choice(xs))",
        "IndexError: cannot choose from an empty sequence",
    );
    let err = rust_p2w::compile_to_wat("import random\nprint(random.gauss(0, 1))").unwrap_err();
    assert!(err.contains("random has no function 'gauss'"), "{err}");
    let err = rust_p2w::compile_to_wat("from random import gauss\n").unwrap_err();
    assert!(err.contains("random has no function 'gauss'"), "{err}");
}

// --- and / or: Python value semantics + short-circuit ---

#[test]
fn and_or_return_the_deciding_operand() {
    assert_output("print(2 and 1)", "1\n");
    assert_output("print(0 and 1)", "0\n");
    assert_output("print(4 or 2)", "4\n");
    assert_output("print(0 or 7)", "7\n");
}

#[test]
fn and_or_short_circuit_skips_the_right_side() {
    // The right side would trap with a division by zero if it were evaluated.
    assert_output("x = 0\nprint(x and 7 // x)", "0\n");
    assert_output("x = 0\nprint(1 or 7 // x)", "1\n");
}

// --- bit shifts (`<<`/`>>`) and bitwise invert (`~`) — the viper intersection ---

#[test]
fn bit_shifts_and_invert() {
    assert_output("print(1 << 4)", "16\n");
    assert_output("print(255 >> 2)", "63\n");
    assert_output("print(~5)", "-6\n");
    assert_output("print(~0)", "-1\n");
    // Shifts bind looser than `+`: `(1 + 1) << 2` == 8.
    assert_output("print(1 + 1 << 2)", "8\n");
    // `~` binds tight like unary minus: `(~5) + 1` == -5.
    assert_output("print(~5 + 1)", "-5\n");
    // `~` round-trips: ~~x == x.
    assert_output("print(~~42)", "42\n");
}

#[test]
fn shift_augmented_assign() {
    assert_output("x = 1\nx <<= 4\nprint(x)", "16\n");
    assert_output("x = 12\nx >>= 2\nprint(x)", "3\n");
}

#[test]
fn int_bitwise_and_set_dispatch() {
    // `|`/`&`/`^` are integer bitwise on ints...
    assert_output("print(5 | 2)", "7\n");
    assert_output("print(6 & 3)", "2\n");
    assert_output("print(5 ^ 3)", "6\n");
    // ...and still set operations when both sides are sets.
    assert_output("print({1, 2} | {2, 3})", "{1, 2, 3}\n");
    assert_output("print({1, 2, 3} & {2, 3, 4})", "{2, 3}\n");
    // augmented forms on ints.
    assert_output("x = 5\nx |= 2\nprint(x)", "7\n");
    assert_output("x = 6\nx &= 3\nprint(x)", "2\n");
}

#[test]
fn truthiness_in_conditions() {
    assert_output(
        "if 2 and 4:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "yes\n",
    );
    assert_output(
        "if 0 or 0:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "no\n",
    );
}

// --- del (item deletion) ---

#[test]
fn del_removes_list_and_dict_items() {
    assert_output("xs = [1, 2, 3, 4]\ndel xs[1]\nprint(xs)", "[1, 3, 4]\n");
    assert_output(
        "d = {\"a\": 1, \"b\": 2, \"c\": 3}\ndel d[\"b\"]\nprint(len(d))\nprint(d[\"a\"])\nprint(d[\"c\"])",
        "2\n1\n3\n",
    );
    // Multiple targets, left to right (indices shift as you go).
    assert_output(
        "xs = [10, 20, 30, 40]\ndel xs[0], xs[0]\nprint(xs)",
        "[30, 40]\n",
    );
}

// --- float display (CPython-exact repr) ---

#[test]
fn float_display_matches_cpython() {
    assert_output("print(1.5)", "1.5\n");
    assert_output("print(3.0)", "3.0\n"); // whole floats keep .0
    assert_output("print(0.1)", "0.1\n");
    assert_output("print(1234567.891)", "1234567.891\n"); // was ...061467
    assert_output("print(0.0001)", "0.0001\n");
    assert_output("print(0.00001)", "1e-05\n"); // scientific below 1e-4
    assert_output("print(10000000000000000.0)", "1e+16\n"); // scientific at/above 1e16
    assert_output("print(1000000000000000.0)", "1000000000000000.0\n"); // still fixed
    assert_output("print(-0.0)", "-0.0\n");
    assert_output("print(10.0 / 4.0)", "2.5\n");
    assert_output("print([1.5, 2.0, 0.25])", "[1.5, 2.0, 0.25]\n");
}

#[test]
fn scientific_notation_literals_run() {
    // An exponent makes it a float even without a point (Python: 1e16 is float).
    assert_output("print(1e16)", "1e+16\n");
    assert_output("print(1e15)", "1000000000000000.0\n");
    assert_output("print(1.5e-3)", "0.0015\n");
    assert_output("print(6.02e23)", "6.02e+23\n");
    assert_output("print(2E+8)", "200000000.0\n");
    assert_output("x = 1.5e3\nprint(x + 1.0)", "1501.0\n");
    // Round-trips: a literal, then its repr, agree with CPython.
    assert_output("print(1e-05)", "1e-05\n");
}

// --- nested functions (hoisted to module level) ---

#[test]
fn nested_functions_run() {
    // A helper defined inside another function, called by it.
    assert_output(
        "def outer():\n    def inner():\n        return 9\n    return inner() + 1\nprint(outer())",
        "10\n",
    );
    // Passing the outer param in as an argument (no capture needed).
    assert_output(
        "def outer(x):\n    def dbl(n):\n        return n * 2\n    return dbl(x)\nprint(outer(21))",
        "42\n",
    );
    // Triple nesting, and a nested helper calling a top-level function.
    assert_output(
        "def top():\n    return 100\ndef a():\n    def b():\n        def c():\n            return top() + 7\n        return c()\n    return b()\nprint(a())",
        "107\n",
    );
}

// --- closures (lambda-lifted: captures become leading parameters) ---

#[test]
fn closures_capture_enclosing_locals() {
    // Every expectation below matches CPython (verified against python3).
    assert_output(
        "def outer():\n    x = 5\n    def inner():\n        return x + 1\n    return inner()\nprint(outer())",
        "6\n",
    );
    // Python captures the variable, not the value: a rebind before the call is
    // seen (1 then 2 -> 1 + 2*10 = 21).
    assert_output(
        "def f():\n    x = 1\n    def show():\n        return x\n    r1 = show()\n    x = 2\n    r2 = show()\n    return r1 + r2 * 10\nprint(f())",
        "21\n",
    );
    // A captured container is shared, so mutation through it shows.
    assert_output(
        "def f():\n    xs = []\n    def add(v):\n        xs.append(v)\n    add(1)\n    add(2)\n    return len(xs)\nprint(f())",
        "2\n",
    );
    // An enclosing *parameter* is capturable too.
    assert_output(
        "def outer(n):\n    def dbl():\n        return n * 2\n    return dbl() + 1\nprint(outer(20))",
        "41\n",
    );
}

#[test]
fn closures_thread_captures_through_siblings_and_depth() {
    // `a` doesn't read x, but calls `b` which does — x must reach b.
    assert_output(
        "def f():\n    x = 3\n    def a():\n        return b() * 10\n    def b():\n        return x\n    return a()\nprint(f())",
        "30\n",
    );
    // A doubly-nested capture threads through the middle function.
    assert_output(
        "def f():\n    x = 4\n    def mid():\n        def deepest():\n            return x * 100\n        return deepest()\n    return mid()\nprint(f())",
        "400\n",
    );
    // A recursive closure keeps passing its capture along.
    assert_output(
        "def f():\n    base = 10\n    def fact(n):\n        if n <= 1:\n            return base\n        return n * fact(n - 1)\n    return fact(4)\nprint(f())",
        "240\n",
    );
}

#[test]
fn a_shadowed_pass_through_capture_is_a_clean_error() {
    // `a` must hand outer's y to `b`, but has its own y — refuse rather than
    // silently pass the wrong one.
    let err = rust_p2w::compile_to_wat(
        "def outer():\n    y = 1\n    def b():\n        return y\n    def a():\n        y = 99\n        return b()\n    return a()\n",
    )
    .unwrap_err();
    assert!(err.contains("shadows"), "{err}");
}

// --- starred unpacking ---

#[test]
fn starred_unpack_splits_leading_middle_trailing() {
    // `a, *rest = xs` — head plus the remainder as a list.
    assert_output(
        "a, *rest = [1, 2, 3, 4]\nprint(a)\nprint(rest)",
        "1\n[2, 3, 4]\n",
    );
    // `*init, last = xs` — everything but the last, plus the last.
    assert_output(
        "*init, last = [1, 2, 3, 4]\nprint(init)\nprint(last)",
        "[1, 2, 3]\n4\n",
    );
    // `a, *mid, b = xs` — both ends fixed, the middle captured.
    assert_output(
        "a, *mid, b = [1, 2, 3, 4, 5]\nprint(a)\nprint(mid)\nprint(b)",
        "1\n[2, 3, 4]\n5\n",
    );
    // The star can capture nothing (empty list), not an error.
    assert_output(
        "a, *rest, b = [1, 2]\nprint(a)\nprint(rest)\nprint(b)",
        "1\n[]\n2\n",
    );
    // The RHS is evaluated once (single side effect).
    assert_output(
        "def make():\n    print(\"made\")\n    return [1, 2, 3]\na, *rest = make()\nprint(rest)",
        "made\n[2, 3]\n",
    );
}

// --- chained assignment ---

#[test]
fn chained_assignment_binds_all_targets() {
    assert_output("x = y = z = 5\nprint(x)\nprint(y)\nprint(z)", "5\n5\n5\n");
    // The value is evaluated exactly once (the call prints a single side effect).
    assert_output(
        "def make():\n    print(\"made\")\n    return [1, 2]\na = b = make()\nprint(len(a) + len(b))",
        "made\n4\n",
    );
    // Both names refer to the SAME object (shared list); mutating through one
    // shows through the other.
    assert_output("a = b = []\na.append(9)\nprint(b)", "[9]\n");
}

// --- conditional expression (ternary) ---

#[test]
fn ternary_picks_the_right_branch() {
    assert_output("print(\"big\" if 5 > 3 else \"small\")", "big\n");
    assert_output("print(\"big\" if 1 > 3 else \"small\")", "small\n");
    // Right-associative: a b-else-c chain reads as a nested ternary.
    assert_output(
        "g = 85\nprint(\"A\" if g >= 90 else \"B\" if g >= 80 else \"C\")",
        "B\n",
    );
    // As a comprehension element.
    assert_output(
        "print([\"+\" if v > 0 else \"-\" for v in [1, -2, 3]])",
        "['+', '-', '+']\n",
    );
}

#[test]
fn ternary_evaluates_only_the_taken_branch() {
    // The untaken branch would trap (division by zero); it must not run.
    assert_output("x = 0\nprint(-1 if x == 0 else 7 // x)", "-1\n");
    assert_output("x = 2\nprint(7 // x if x != 0 else -1)", "3\n");
}

// --- set comprehensions ---

#[test]
fn set_comprehension_builds_and_dedups() {
    // 0,1,4,9 — four distinct squares.
    assert_output("print(len({x * x for x in range(4)}))", "4\n");
    // x % 3 over 0..10 collapses to {0, 1, 2}.
    assert_output("print(len({x % 3 for x in range(10)}))", "3\n");
    // Display is canonical (sorted), deduped — a set, not a list.
    assert_output("print({x for x in [3, 1, 2, 1, 3]})", "{1, 2, 3}\n");
    // With a filter clause.
    assert_output(
        "print({x for x in range(10) if x % 2 == 0})",
        "{0, 2, 4, 6, 8}\n",
    );
}

// --- booleans are a real type ---

#[test]
fn booleans_print_as_true_false() {
    assert_output("print(True)", "True\n");
    assert_output("print(False)", "False\n");
    assert_output("print(1 == 1)", "True\n");
    assert_output("print(1 > 2)", "False\n");
    assert_output("print(5 > 4 > 3)", "True\n");
    assert_output("print(not True)", "False\n");
}

#[test]
fn booleans_count_as_one_and_zero_in_arithmetic() {
    assert_output("print(True + 1)", "2\n");
    assert_output("print(False * 10)", "0\n");
    assert_output("x = True\nprint(x + x)", "2\n");
}

// --- functions ---

#[test]
fn simple_function_call() {
    assert_output(
        "def add(a, b):\n    return a + b\nprint(add(2, 3))\nprint(add(\"ab\", \"cd\"))",
        "5\nabcd\n",
    );
}

#[test]
fn recursion_factorial_and_fib() {
    assert_output(
        "def fact(n):\n    if n <= 1:\n        return 1\n    return n * fact(n - 1)\nprint(fact(10))",
        "3628800\n",
    );
    assert_output(
        "def fib(n):\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\nprint(fib(15))",
        "610\n",
    );
}

#[test]
fn mutual_recursion() {
    let src = "\
def is_even(n):
    if n == 0:
        return True
    return is_odd(n - 1)
def is_odd(n):
    if n == 0:
        return False
    return is_even(n - 1)
print(is_even(10), is_odd(7))
";
    assert_output(src, "True True\n");
}

#[test]
fn functions_read_globals_and_locals_shadow() {
    assert_output(
        "bonus = 10\ndef score(p):\n    return p + bonus\nprint(score(5))",
        "15\n",
    );
    assert_output(
        "x = 1\ndef f():\n    x = 2\n    return x\nprint(f(), x)",
        "2 1\n",
    );
}

#[test]
fn implicit_and_bare_return_give_none() {
    assert_output("def f():\n    x = 1\nprint(f())", "None\n");
    assert_output("def f():\n    return\nprint(f())", "None\n");
    assert_output("print(None)", "None\n");
    assert_output(
        "print(None == None, None == 0, None == \"\")",
        "True False False\n",
    );
    assert_output(
        "if None:\n    print(\"y\")\nelse:\n    print(\"n\")\n",
        "n\n",
    );
}

#[test]
fn bare_call_statement_runs_for_effects() {
    assert_output(
        "total = 0\ndef bump():\n    print(\"bump\")\nbump()\nbump()",
        "bump\nbump\n",
    );
}

#[test]
fn function_with_loop_and_early_return() {
    assert_output(
        "def first_div(n, d):\n    for i in range(1, n):\n        if i % d == 0:\n            return i\n    return -1\nprint(first_div(100, 7))\nprint(first_div(5, 9))",
        "7\n-1\n",
    );
}

// --- lists ---

#[test]
fn list_literals_print_like_python() {
    assert_output("print([1, 2, 3])", "[1, 2, 3]\n");
    assert_output("print([])", "[]\n");
    // Strings inside lists print with quotes (repr), like Python.
    assert_output(
        "print([1, \"a\", True, None, 2.5])",
        "[1, 'a', True, None, 2.5]\n",
    );
    assert_output("print([[1, 2], [3]])", "[[1, 2], [3]]\n");
}

#[test]
fn list_indexing_and_negative_indices() {
    assert_output(
        "xs = [10, 20, 30]\nprint(xs[0], xs[2], xs[-1], xs[-3])",
        "10 30 30 10\n",
    );
    assert_output("grid = [[1, 2], [3, 4]]\nprint(grid[1][0])", "3\n");
    assert_output("print(\"hello\"[1], \"hello\"[-1])", "e o\n");
}

#[test]
fn list_index_assignment() {
    assert_output(
        "xs = [1, 2, 3]\nxs[1] = 99\nxs[-1] = 0\nprint(xs)",
        "[1, 99, 0]\n",
    );
}

#[test]
fn append_grows_past_initial_capacity() {
    assert_output(
        "xs = []\nfor i in range(20):\n    xs.append(i * i)\nprint(len(xs), xs[0], xs[19])",
        "20 0 361\n",
    );
}

#[test]
fn len_builtin() {
    assert_output("print(len([1, 2, 3]), len([]), len(\"hello\"))", "3 0 5\n");
}

#[test]
fn for_in_list_and_string() {
    assert_output("for x in [3, 1, 2]:\n    print(x)", "3\n1\n2\n");
    assert_output("for c in \"abc\":\n    print(c)", "a\nb\nc\n");
    assert_output(
        "total = 0\nfor x in [1, 2, 3, 4]:\n    total = total + x\nprint(total)",
        "10\n",
    );
}

#[test]
fn list_equality_and_concat() {
    assert_output(
        "print([1, 2] == [1, 2], [1, 2] == [1, 3], [1] == 1)",
        "True False False\n",
    );
    assert_output("print([[1], \"a\"] == [[1], \"a\"])", "True\n");
    assert_output("print([1, 2] + [3])", "[1, 2, 3]\n");
}

#[test]
fn list_truthiness() {
    assert_output(
        "if []:\n    print(\"y\")\nelse:\n    print(\"n\")\nif [0]:\n    print(\"t\")\n",
        "n\nt\n",
    );
}

#[test]
fn lists_are_references_and_functions_take_them() {
    assert_output(
        "def push_twice(xs, v):\n    xs.append(v)\n    xs.append(v)\nys = [1]\npush_twice(ys, 7)\nprint(ys)",
        "[1, 7, 7]\n",
    );
}

// --- dicts ---

#[test]
fn dict_literals_print_like_python() {
    assert_output("print({})", "{}\n");
    assert_output("print({\"a\": 1, \"b\": 2})", "{'a': 1, 'b': 2}\n");
    assert_output(
        "print({1: \"one\", \"two\": 2, 2.5: True})",
        "{1: 'one', 'two': 2, 2.5: True}\n",
    );
}

#[test]
fn dict_get_set_update_insert() {
    assert_output(
        "d = {\"hp\": 10}\nd[\"hp\"] = d[\"hp\"] + 5\nd[\"mp\"] = 3\nprint(d[\"hp\"], d[\"mp\"], len(d))\nprint(d)",
        "15 3 2\n{'hp': 15, 'mp': 3}\n",
    );
    assert_output("d = {1: \"a\", 2: \"b\"}\nprint(d[2], d[1])", "b a\n");
}

#[test]
fn for_in_dict_iterates_keys_in_insertion_order() {
    assert_output(
        "d = {\"x\": 1, \"y\": 2, \"z\": 3}\nfor k in d:\n    print(k, d[k])",
        "x 1\ny 2\nz 3\n",
    );
}

#[test]
fn dict_equality_is_order_insensitive() {
    assert_output(
        "a = {\"x\": 1, \"y\": 2}\nb = {\"y\": 2, \"x\": 1}\nprint(a == b, a == {\"x\": 1}, {} == {})",
        "True False True\n",
    );
}

#[test]
fn dict_truthiness_and_references() {
    assert_output(
        "if {}:\n    print(\"y\")\nelse:\n    print(\"n\")\nif {\"k\": 0}:\n    print(\"t\")\n",
        "n\nt\n",
    );
    assert_output(
        "def bump(d, k):\n    d[k] = d[k] + 1\nscores = {\"sam\": 1}\nbump(scores, \"sam\")\nprint(scores)",
        "{'sam': 2}\n",
    );
}

#[test]
fn dicts_nest_with_lists() {
    assert_output(
        "d = {\"xs\": [1, 2]}\nd[\"xs\"].append(3)\nprint(d)\nprint([{\"a\": 1}])",
        "{'xs': [1, 2, 3]}\n[{'a': 1}]\n",
    );
}

// --- strings are values ---

#[test]
fn string_variables_and_printing() {
    assert_output("x = \"hello\"\nprint(x)", "hello\n");
    assert_output(
        "s = \"caf\u{e9} \u{1f980}\"\nprint(s)",
        "caf\u{e9} \u{1f980}\n",
    );
    assert_output("x = \"hi\"\nprint(x, 5, x)", "hi 5 hi\n");
}

#[test]
fn string_concatenation() {
    assert_output("print(\"ab\" + \"cd\")", "abcd\n");
    assert_output("s = \"na\"\nprint(s + s + \" batman\")", "nana batman\n");
    assert_output(
        "s = \"\"\nfor i in range(3):\n    s = s + \"ab\"\nprint(s)",
        "ababab\n",
    );
}

#[test]
fn string_equality_is_by_value() {
    assert_output("print(\"abc\" == \"abc\")", "True\n");
    assert_output("print(\"abc\" == \"abd\")", "False\n");
    assert_output("print(\"abc\" != \"abd\")", "True\n");
    assert_output("a = \"x\"\nb = \"x\"\nprint(a == b)", "True\n");
    // String vs number is False, never an error (like Python).
    assert_output("print(\"1\" == 1)", "False\n");
}

#[test]
fn string_truthiness() {
    assert_output(
        "if \"\":\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "no\n",
    );
    assert_output(
        "if \"x\":\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "yes\n",
    );
    assert_output("print(\"\" or \"fallback\")", "fallback\n");
    assert_output("print(\"first\" and \"second\")", "second\n");
}

// --- floats ---

#[test]
fn floats_print_python_style() {
    assert_output("print(3.5)", "3.5\n");
    assert_output("print(2.0)", "2.0\n"); // whole floats keep .0
    assert_output("print(-0.25)", "-0.25\n");
    assert_output("print(0.1 + 0.2)", "0.30000000000000004\n"); // IEEE, like Python
}

#[test]
fn true_division_always_returns_float() {
    assert_output("print(7 / 2)", "3.5\n");
    assert_output("print(4 / 2)", "2.0\n");
    assert_output("print(1.0 / 4)", "0.25\n");
}

#[test]
fn mixed_arithmetic_promotes_to_float() {
    assert_output("print(1.5 + 2)", "3.5\n");
    assert_output("print(2 * 1.5)", "3.0\n");
    assert_output("print(5 - 0.5)", "4.5\n");
    assert_output("x = 2.5\nprint(x * 2 - 1)", "4.0\n");
    assert_output("print(-(1.5))", "-1.5\n");
}

#[test]
fn float_floordiv_and_mod_match_python() {
    assert_output("print(7.5 // 2)", "3.0\n");
    assert_output("print(-3.5 // 1)", "-4.0\n");
    assert_output("print(7.5 % 2)", "1.5\n");
    assert_output("print(-7.5 % 2)", "0.5\n"); // sign of the divisor
}

#[test]
fn float_comparisons_and_equality() {
    assert_output("print(1.5 < 2)", "True\n");
    assert_output("print(1 == 1.0)", "True\n");
    assert_output("print(2.0 == 2)", "True\n");
    assert_output("print(0.1 + 0.2 == 0.3)", "False\n"); // the classic
    assert_output("x = 98.7\nif x > 98.6:\n    print(\"fever\")\n", "fever\n");
}

#[test]
fn float_truthiness() {
    assert_output(
        "if 0.0:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "no\n",
    );
    assert_output(
        "if 0.5:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "yes\n",
    );
}

// --- runtime errors print friendly Python-style messages ---

#[test]
fn type_errors_name_the_offending_type() {
    // Through a list element (Dyn to the checker) so the RUNTIME check is
    // what's under test — the static shape `x = "a"; x - 1` is a compile
    // error since phase C, rule 1.
    assert_raises(
        "xs = [\"a\", 1]\nprint(xs[0] - xs[1])",
        "TypeError: expected a number, got 'str'",
    );
    // `x * 2` is list repetition now; `-` keeps a list out of arithmetic.
    assert_raises(
        "x = [1]\nprint(x - 2)",
        "TypeError: expected a number, got 'list'",
    );
    assert_raises(
        "x = None\nprint(x + 1)",
        "TypeError: expected a number, got 'NoneType'",
    );
}

#[test]
fn index_and_key_errors() {
    assert_raises(
        "xs = [1, 2]\nprint(xs[5])",
        "IndexError: list index out of range",
    );
    assert_raises(
        "s = \"ab\"\nprint(s[9])",
        "IndexError: string index out of range",
    );
    assert_raises(
        "d = {\"a\": 1}\nprint(d[\"missing\"])",
        "KeyError: 'missing'",
    );
    // Via a mixed list (Dyn to the checker): the static shape `x = 5; x[0]`
    // is a compile error since phase C, rule 3.
    assert_raises(
        "xs = [5, 'a']\nprint(xs[0][0])",
        "TypeError: 'int' object is not subscriptable",
    );
    assert_raises(
        "s = \"ab\"\ns[0] = \"x\"",
        "TypeError: 'str' object does not support item assignment",
    );
}

/// Contracts (docs/CONTRACTS.md): a failing `requires` or `invariant` stops
/// the program with CPython's AssertionError and message, built from the
/// student's own text, the function or loop, the line and the values.
/// Every expected line is what CPython 3.12 prints with stdlib/ on its path.
#[test]
fn contracts_fail_with_cpythons_message() {
    for (src, want) in [
        (
            "from contracts import requires, invariant, implies\n\n\ndef half(n: int) -> int:\n    requires(n >= 0)\n    return n // 2\n\n\nprint(half(8))\nprint(half(-3))\n",
            "4\n\nAssertionError: `half` needs n >= 0, but was called with n = -3 (line 5).\n",
        ),
        (
            "from contracts import requires, invariant, implies\n\n\ndef span(lo: int, hi: int) -> int:\n    requires(lo <= hi and abs(lo) < 100)\n    return hi - lo\n\n\nprint(span(2, 9))\nprint(span(9,  2))\n",
            "7\n\nAssertionError: `span` needs lo <= hi and abs(lo) < 100, but was called with lo = 9, hi = 2 (line 5).\n",
        ),
        (
            "from contracts import requires, invariant, implies\n\n\ndef total(n: int) -> int:\n    t = 0\n    i = 0\n    while i < n:\n        invariant(t >= i)\n        t = t + i - 3\n        i = i + 1\n    return t\n\n\nprint(total(5))\n",
            "\nAssertionError: the loop on line 7 should keep t >= i, but t = -3, i = 1 (line 8).\n",
        ),
        (
            "from contracts import requires, invariant, implies\n\n\ndef walk(n: int) -> int:\n    s = 10\n    for k in range(n):\n        invariant(s > 0)\n        s = s - k\n    return s\n\n\nprint(walk(9))\n",
            "\nAssertionError: the loop on line 6 should keep s > 0, but s = 0 (line 7).\n",
        ),
        (
            "from contracts import requires, invariant, implies\n\n\ndef f(n: int, m: int) -> int:\n    requires(implies(n > 0, m > 0))\n    return n + m\n\n\nprint(f(-1, -5))\nprint(f(2, -5))\n",
            "-6\n\nAssertionError: `f` needs implies(n > 0, m > 0), but was called with n = 2, m = -5 (line 5).\n",
        ),
        (
            "from contracts import requires, invariant, implies\n\n\ndef g(a: int, b: int) -> int:\n    requires(all(x >= 0 for x in [a, b]))\n    return a + b\n\n\nprint(g(1, 2))\nprint(g(1, -2))\n",
            "3\n\nAssertionError: `g` needs all(x >= 0 for x in [a, b]), but was called with a = 1, b = -2 (line 5).\n",
        ),
        (
            "import contracts as c\n\n\ndef h(n: int) -> int:\n    c.requires(n != 7)\n    return n\n\n\nprint(h(3))\nprint(h(7))\n",
            "3\n\nAssertionError: `h` needs n != 7, but was called with n = 7 (line 5).\n",
        ),
        (
            "from contracts import requires as need\n\n\ndef h(n: int) -> int:\n    need(n < 10)\n    return n\n\n\nprint(h(3))\nprint(h(12))\n",
            "3\n\nAssertionError: `h` needs n < 10, but was called with n = 12 (line 5).\n",
        ),
        // `ensures`: checked at each return, against the arguments as
        // passed (`tri` changes `n`), nearest promise first when stacked.
        (
            "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda n, result: result * 2 == n)\ndef half(n: int) -> int:\n    return n // 2\n\n\nprint(half(8))\nprint(half(9))\n",
            "4\n\nAssertionError: `half` promised result * 2 == n, but returned 4 for n = 9 (line 4).\n",
        ),
        (
            "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda n, result: result == n * (n + 1) // 2)\ndef tri(n: int) -> int:\n    t = 0\n    while n > 0:\n        t = t + n\n        n = n - 1\n    return t + 1\n\n\nprint(tri(4))\n",
            "\nAssertionError: `tri` promised result == n * (n + 1) // 2, but returned 11 for n = 4 (line 4).\n",
        ),
        (
            "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda a, b, r: r >= a and r >= b)\ndef big(x: int, y: int) -> int:\n    if x > y:\n        return x\n    return x\n\n\nprint(big(5, 2))\nprint(big(2, 5))\n",
            "5\n\nAssertionError: `big` promised r >= a and r >= b, but returned 2 for x = 2, y = 5 (line 4).\n",
        ),
        (
            "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda n, result: result >= 0)\n@ensures(lambda n, result: result <= n)\ndef f(n: int) -> int:\n    return n - 10\n\n\nprint(f(20))\nprint(f(3))\n",
            "10\n\nAssertionError: `f` promised result >= 0, but returned -7 for n = 3 (line 4).\n",
        ),
        (
            "from contracts import requires, ensures, invariant\n\n\n@ensures(lambda n, result: result > 0)\ndef fact(n: int) -> int:\n    if n <= 1:\n        return 0\n    return n * fact(n - 1)\n\n\nprint(fact(3))\n",
            "\nAssertionError: `fact` promised result > 0, but returned 0 for n = 1 (line 4).\n",
        ),
        (
            "import contracts\n\n\n@contracts.ensures(lambda s, result: len(result) > len(s))\ndef shout(s: str) -> str:\n    return s.upper()\n\n\nprint(shout('hi'))\n",
            "\nAssertionError: `shout` promised len(result) > len(s), but returned HI for s = hi (line 4).\n",
        ),
        (
            "from contracts import ensures, implies\n\n\n@ensures(lambda n, result: implies(n > 0, result > 0))\ndef g(n: int) -> int:\n    return n - 1\n\n\nprint(g(5))\nprint(g(1))\n",
            "4\n\nAssertionError: `g` promised implies(n > 0, result > 0), but returned 0 for n = 1 (line 4).\n",
        ),
        (
            "from contracts import ensures\n\n\n@ensures(lambda xs, result: len(xs) > 0)\ndef clear(xs: list[int]) -> None:\n    while len(xs) > 0:\n        xs.pop()\n\n\nclear([1, 2])\n",
            "\nAssertionError: `clear` promised len(xs) > 0, but returned None for xs = [] (line 4).\n",
        ),
    ] {
        assert_eq!(run_expect_error(src), want, "program:\n{src}");
    }
    // All of them holding: nothing to see.
    assert_eq!(
        run(
            "from contracts import requires, invariant, implies\n\n\ndef ok(n: int) -> int:\n    requires(n >= 0)\n    t = 0\n    i = 0\n    while i < n:\n        invariant(t >= 0)\n        invariant(implies(i > 0, t > 0))\n        t = t + i + 1\n        i = i + 1\n    return t\n\n\nprint(ok(4), ok(0))\n"
        ),
        "10 0\n"
    );
    assert_eq!(
        run(
            "from contracts import ensures\n\n\n@ensures(lambda n, result: result >= 0)\ndef half(n: int) -> int:\n    return n // 2\n\n\nprint(half(9), half(0))\n"
        ),
        "4 0\n"
    );
}

/// `decreases(e)` (docs/CONTRACTS.md): the loop's measure must be 0 or more
/// and smaller than the time before, each time round; a loop that starts
/// again starts fresh. Every expected line is what CPython 3.12 prints with
/// stdlib/ on its path.
#[test]
fn decreases_fails_with_cpythons_message() {
    for (src, want) in [
        (
            "from contracts import decreases\n\n\ndef spin(n: int) -> int:\n    turns = 0\n    while turns < n:\n        decreases(n - turns)\n        if turns == 2:\n            turns = turns - 1\n        turns = turns + 1\n    return turns\n\n\nprint(spin(2))\nprint(spin(5))\n",
            "2\n\nAssertionError: the loop on line 6 should make n - turns smaller each time round, but it went from 3 to 3 (line 7).\n",
        ),
        (
            "from contracts import decreases\n\n\ndef back(n: int) -> int:\n    while n != 0:\n        decreases(n)\n        n = n - 2\n    return n\n\n\nprint(back(4))\nprint(back(3))\n",
            "0\n\nAssertionError: the loop on line 5 should keep n at 0 or more, but it is -1 (line 6).\n",
        ),
    ] {
        assert_eq!(run_expect_error(src), want, "program:\n{src}");
    }
    assert_eq!(
        run(
            "from contracts import invariant, decreases\n\n\ndef grid(rows: int, cols: int) -> int:\n    cells = 0\n    r = 0\n    while True:\n        c = 0\n        while c < cols:\n            decreases(cols - c)\n            cells = cells + 1\n            c = c + 1\n        r = r + 1\n        if r >= rows:\n            break\n    for k in range(rows):\n        for j in range(cols):\n            invariant(cells > 0)\n            decreases(cols - j)\n            cells = cells + 1\n    return cells\n\n\nprint(grid(3, 2), grid(2, 4))\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nm = 3\nwhile m > 0:\n    decreases(m)\n    m = m - 1\nprint(m)\n"
        ),
        "12 16\n0\n"
    );
}

/// `raise`: the program stops, printing the last line of CPython's
/// traceback, `Class: message`. CPython prints `str()` of the argument
/// (`repr()` for KeyError) and no colon when that is empty. Every expected
/// line below is what CPython 3.12 prints for the same program.
#[test]
fn raise_stops_with_cpythons_last_line() {
    for (src, want) in [
        (
            "print(1)\nraise ValueError(\"bad\")\nprint(2)",
            "1\n\nValueError: bad\n",
        ),
        ("raise ValueError", "\nValueError\n"),
        ("raise ValueError()", "\nValueError\n"),
        ("raise ValueError(\"\")", "\nValueError\n"),
        ("raise KeyError(\"x\")", "\nKeyError: 'x'\n"),
        ("raise KeyError(5)", "\nKeyError: 5\n"),
        ("raise IndexError(42)", "\nIndexError: 42\n"),
        ("raise ValueError(3.5)", "\nValueError: 3.5\n"),
        (
            "n = 7\nraise ZeroDivisionError(f\"{n} pieces\")",
            "\nZeroDivisionError: 7 pieces\n",
        ),
        (
            "def check(n):\n    if n > 3:\n        raise ValueError(\"too big: \" + str(n))\n    return n\nprint(check(2))\nprint(check(7))\nprint(\"never\")",
            "2\n\nValueError: too big: 7\n",
        ),
    ] {
        assert_eq!(run_expect_error(src), want, "program:\n{src}");
    }
}

/// What `raise` refuses: each is real Python, so each is a "not supported"
/// refusal with advice, not a syntax error. (What `try` refuses is in
/// tests/exceptions/refused.)
#[test]
fn raise_forms_not_supported_say_what_to_write() {
    for (src, says) in [
        ("raise\n", "Name an error"),
        (
            "raise ValueError(\"a\") from None\n",
            "raise the error on its own",
        ),
        (
            "class Oops(Exception):\n    pass\nraise Oops(\"x\")\n",
            "own error classes",
        ),
        (
            "raise Banana(\"x\")\n",
            "isn't one of Python's built-in errors",
        ),
        ("raise ValueError(\"a\", \"b\")\n", "one message"),
        ("raise ValueError(msg=\"a\")\n", "without a name"),
    ] {
        let err = rust_p2w::try_compile(src).expect_err(src);
        assert!(err.to_string().contains(says), "{src}: got {err}");
        assert_eq!(
            err.kind,
            rust_p2w::ErrorKind::NotSupported,
            "{src}: a refusal of real Python, not a syntax error"
        );
    }
    let err = rust_p2w::compile_to_wat("raise 5\n").expect_err("raise 5");
    assert!(err.to_string().contains("needs an error to raise"), "{err}");
}

#[test]
fn zero_division_errors() {
    assert_raises(
        "a = 7\nb = 0\nprint(a // b)",
        "ZeroDivisionError: division by zero",
    );
    assert_raises("a = 7\nb = 0\nprint(a % b)", "ZeroDivisionError");
    assert_raises("a = 7.5\nb = 0\nprint(a / b)", "ZeroDivisionError");
}

#[test]
fn len_and_method_errors() {
    assert_raises(
        "xs = [5, 'a']\nprint(len(xs[0]))",
        "TypeError: object of type 'int' has no len()",
    );
    assert_raises(
        "x = 5\nx.append(1)",
        "AttributeError: 'int' object has no attribute 'append'",
    );
}

#[test]
fn unassigned_function_local_is_a_name_error() {
    assert_raises(
        "def f(flag):\n    if flag:\n        x = 1\n    return x\nprint(f(False))",
        "NameError: a variable was used before it was given a value",
    );
}

#[test]
fn output_before_the_error_is_preserved() {
    let out = run_expect_error("print(\"step 1\")\nprint(\"step 2\")\nxs = []\nprint(xs[0])");
    assert!(out.starts_with("step 1\nstep 2\n"));
    assert!(out.contains("IndexError"));
}

// --- f-strings and conversion builtins ---

#[test]
fn str_builtin_converts() {
    assert_output("print(str(42) + \"!\", str(-7), str(0))", "42! -7 0\n");
    assert_output(
        "print(str(True), str(False), str(None))",
        "True False None\n",
    );
    assert_output(
        "print(str(\"already\") + \" a string\")",
        "already a string\n",
    );
    assert_output("print(str(-2147483648))", "-2147483648\n"); // INT_MIN
    assert_output("print(len(str(12345)))", "5\n");
}

#[test]
fn fstrings_interpolate() {
    assert_output(
        "name = \"Felicia\"\nprint(f\"Hello, {name}!\")",
        "Hello, Felicia!\n",
    );
    assert_output(
        "a = 3\nb = 4\nprint(f\"{a} + {b} = {a + b}\")",
        "3 + 4 = 7\n",
    );
    assert_output("print(f\"\")\nprint(f\"plain\")", "\nplain\n");
    assert_output("print(f\"{{literal braces}}\")", "{literal braces}\n");
    assert_output(
        "score = 8\nprint(f\"Score: {score}/10 ({score * 10}%)\")",
        "Score: 8/10 (80%)\n",
    );
    assert_output(
        "xs = [1, 2]\nprint(f\"first={xs[0]} len={len(xs)}\")",
        "first=1 len=2\n",
    );
}

#[test]
fn abs_min_max_int_builtins() {
    assert_output("print(abs(-5), abs(5), abs(-2.5))", "5 5 2.5\n");
    assert_output(
        "print(min(3, 7), max(3, 7), min(2, 1.5), max(-1, -2))",
        "3 7 1.5 -1\n",
    );
    // min/max return the original value: int stays int.
    assert_output("print(min(1, 2.0), max(2.0, 1))", "1 2.0\n");
    assert_output(
        "print(int(3.7), int(-3.7), int(5), int(True))",
        "3 -3 5 1\n",
    );
    assert_output("print(abs(-2147483647))", "2147483647\n");
}

#[test]
fn fstring_and_str_error_cases() {
    // str(float) works: the host formats it (`p2w:float.fmt_f64`).
    assert_output("print(str(2.5), f\"{1.0}\", str([0.5]))", "2.5 1.0 [0.5]\n");
    assert_output("print(str([1, 2]))", "[1, 2]\n");
    // float(text) is correctly rounded, and text that isn't a number raises.
    assert_output(
        "print(float(\"0.3\") == 0.3, float(\"1_0.5\"))",
        "True 10.5\n",
    );
    assert_raises(
        "print(float(\"abc\"))",
        "ValueError: could not convert string to float: 'abc'",
    );
}

// --- the in operator ---

#[test]
fn in_lists_dicts_strings() {
    assert_output("print(2 in [1, 2, 3], 5 in [1, 2, 3])", "True False\n");
    assert_output(
        "d = {\"a\": 1}\nprint(\"a\" in d, \"b\" in d, \"b\" not in d)",
        "True False True\n",
    );
    assert_output(
        "print(\"cad\" in \"abracadabra\", \"xyz\" in \"abracadabra\", \"\" in \"a\")",
        "True False True\n",
    );
    assert_output("print(None in [None], [1] in [[1], [2]])", "True True\n");
}

#[test]
fn not_binds_looser_than_in() {
    // `not x in xs` is `not (x in xs)`, like Python.
    assert_output("print(not 5 in [1, 2])", "True\n");
}

#[test]
fn the_idiomatic_counter_finally_works() {
    let src = "\
counts = {}
for c in \"abracadabra\":
    if c in counts:
        counts[c] = counts[c] + 1
    else:
        counts[c] = 1
print(counts)
";
    assert_output(src, "{'a': 5, 'b': 2, 'r': 2, 'c': 1, 'd': 1}\n");
}

#[test]
fn in_error_cases() {
    assert_raises(
        "print(1 in 5)",
        "TypeError: argument of type 'int' is not iterable",
    );
    assert_raises(
        "print(1 in \"abc\")",
        "TypeError: 'in <string>' requires string as left operand, not 'int'",
    );
}

// --- chained comparisons ---

#[test]
fn chained_comparisons_match_python() {
    assert_output(
        "if 5 > 4 > 3:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "yes\n",
    );
    assert_output(
        "if 1 < 3 < 2:\n    print(\"yes\")\nelse:\n    print(\"no\")\n",
        "no\n",
    );
    assert_output(
        "x = 5\nif 0 <= x <= 10:\n    print(\"in range\")\n",
        "in range\n",
    );
}

// --- floor division and modulo ---

#[test]
fn floordiv_and_mod_use_floor_semantics() {
    assert_output("print(7 // 2)", "3\n");
    assert_output("print(-7 // 2)", "-4\n");
    assert_output("print(7 // -2)", "-4\n");
    assert_output("print(-7 // -2)", "3\n");
    assert_output("print(7 % 2)", "1\n");
    assert_output("print(-7 % 2)", "1\n");
    assert_output("print(7 % -2)", "-1\n");
    assert_output("print(-7 % -2)", "-1\n");
}

// --- range() semantics ---

#[test]
fn range_bounds_are_evaluated_once() {
    // Mutating the bound variable in the body must not extend the loop.
    assert_output(
        "n = 3\nfor i in range(0, n):\n    n = n + 1\nprint(n)",
        "6\n",
    );
}

#[test]
fn reassigning_the_loop_variable_does_not_change_iteration() {
    assert_output("for i in range(3):\n    i = 100\nprint(i)", "100\n");
}

#[test]
fn negative_step_counts_down() {
    assert_output("for i in range(5, 0, -1):\n    print(i)", "5\n4\n3\n2\n1\n");
    assert_output("for i in range(10, 0, -3):\n    print(i)", "10\n7\n4\n1\n");
}

// --- while / break / continue ---

#[test]
fn while_countdown() {
    assert_output(
        "i = 3\nwhile i > 0:\n    print(i)\n    i = i - 1",
        "3\n2\n1\n",
    );
}

#[test]
fn while_true_with_break() {
    assert_output(
        "i = 0\nwhile True:\n    i = i + 1\n    if i == 3:\n        break\nprint(i)",
        "3\n",
    );
}

#[test]
fn continue_in_for_still_increments() {
    // If continue skipped the counter increment, this would loop forever.
    assert_output(
        "for i in range(5):\n    if i % 2 == 0:\n        continue\n    print(i)",
        "1\n3\n",
    );
}

#[test]
fn continue_in_while_retests_condition() {
    assert_output(
        "i = 0\nwhile i < 5:\n    i = i + 1\n    if i % 2 == 0:\n        continue\n    print(i)",
        "1\n3\n5\n",
    );
}

#[test]
fn break_exits_only_the_inner_loop() {
    assert_output(
        "for i in range(2):\n    for j in range(5):\n        if j == 1:\n            break\n        print(i, j)",
        "0 0\n1 0\n",
    );
}

// --- integer literals ---

#[test]
fn i32_boundary_literals() {
    assert_output("print(2147483647)", "2147483647\n");
    assert_output("print(-2147483648)", "-2147483648\n");
}

// --- lexer: CRLF line continuation ---

#[test]
fn backslash_continuation_with_crlf() {
    assert_output("x = 1 + \\\r\n2\r\nprint(x)\r\n", "3\n");
}

// --- whole programs ---

#[test]
fn fizzbuzz_matches_python() {
    let src = "\
for i in range(1, 16):
    if i % 15 == 0:
        print(\"FizzBuzz\")
    elif i % 3 == 0:
        print(\"Fizz\")
    elif i % 5 == 0:
        print(\"Buzz\")
    else:
        print(i)
";
    assert_output(
        src,
        "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n",
    );
}

#[test]
fn sum_of_evens_matches_python() {
    let src = "\
total = 0
for i in range(1, 6):
    if i % 2 == 0:
        total = total + i
print(\"sum of evens:\", total)
";
    assert_output(src, "sum of evens: 6\n");
}

// --- classes (slice 1: construction, attrs, methods, dispatch, inheritance) ---

#[test]
fn class_construction_attrs_and_methods() {
    assert_output(
        "class Point:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def total(self):\n        return self.x + self.y\np = Point(3, 4)\nprint(p.x, p.y, p.total())",
        "3 4 7\n",
    );
}

#[test]
fn class_method_mutates_attribute() {
    assert_output(
        "class Counter:\n    def __init__(self):\n        self.n = 0\n    def inc(self):\n        self.n = self.n + 1\nc = Counter()\nc.inc()\nc.inc()\nprint(c.n)",
        "2\n",
    );
}

#[test]
fn class_inheritance_resolves_methods_along_the_chain() {
    // Dog has no __init__ — construction finds Animal.__init__; speak is
    // overridden, kind is inherited.
    assert_output(
        "class Animal:\n    def __init__(self, name):\n        self.name = name\n    def speak(self):\n        return self.name + \" makes a sound\"\n    def kind(self):\n        return \"animal\"\nclass Dog(Animal):\n    def speak(self):\n        return self.name + \" barks\"\nd = Dog(\"Rex\")\nprint(d.speak())\nprint(d.kind())",
        "Rex barks\nanimal\n",
    );
}

#[test]
fn instances_have_reference_semantics() {
    assert_output(
        "class Box:\n    def __init__(self, v):\n        self.v = v\ndef bump(box):\n    box.v = box.v + 1\nb = Box(1)\nbump(b)\nbump(b)\nprint(b.v)",
        "3\n",
    );
}

#[test]
fn print_uses_str_then_repr() {
    // __str__ wins for print/str(); __repr__ is the fallback and the form
    // used inside containers.
    assert_output(
        "class Q:\n    def __init__(self, n):\n        self.n = n\n    def __str__(self):\n        return \"str-\" + str(self.n)\n    def __repr__(self):\n        return \"repr-\" + str(self.n)\nq = Q(5)\nprint(q)\nprint([q, Q(6)])",
        "str-5\n[repr-5, repr-6]\n",
    );
}

#[test]
fn repr_only_is_used_by_print_and_containers() {
    assert_output(
        "class P:\n    def __init__(self, x):\n        self.x = x\n    def __repr__(self):\n        return \"P(\" + str(self.x) + \")\"\nprint(P(3))\nprint([P(1), P(2)])",
        "P(3)\n[P(1), P(2)]\n",
    );
}

#[test]
fn instance_without_repr_prints_default() {
    assert_output(
        "class Empty:\n    def __init__(self):\n        self.x = 1\ne = Empty()\nprint(e)",
        "<Empty object>\n",
    );
}

#[test]
fn missing_attribute_raises_attribute_error() {
    assert_raises(
        "class A:\n    def __init__(self):\n        self.x = 1\na = A()\nprint(a.y)",
        "AttributeError",
    );
    assert_raises(
        "class A:\n    def __init__(self):\n        self.x = 1\na = A()\nprint(a.y)",
        "has no attribute 'y'",
    );
}

#[test]
fn missing_method_raises_attribute_error() {
    assert_raises(
        "class A:\n    def __init__(self):\n        self.x = 1\na = A()\nprint(a.nope())",
        "has no attribute 'nope'",
    );
}

#[test]
fn wrong_method_arity_raises_type_error() {
    assert_raises(
        "class A:\n    def __init__(self):\n        self.x = 1\n    def m(self, a):\n        return a\na = A()\nprint(a.m())",
        "wrong number of arguments",
    );
}

#[test]
fn super_init_chains_to_the_base() {
    assert_output(
        "class Animal:\n    def __init__(self, name):\n        self.name = name\nclass Dog(Animal):\n    def __init__(self, name):\n        super().__init__(name)\n        self.tricks = []\n    def learn(self, t):\n        self.tricks.append(t)\nd = Dog(\"Rex\")\nd.learn(\"sit\")\nprint(d.name, d.tricks)",
        "Rex ['sit']\n",
    );
}

#[test]
fn super_method_calls_the_overridden_base_method() {
    assert_output(
        "class Animal:\n    def speak(self):\n        return \"some sound\"\nclass Dog(Animal):\n    def speak(self):\n        return super().speak() + \" (woof)\"\nd = Dog()\nprint(d.speak())",
        "some sound (woof)\n",
    );
}

#[test]
fn super_outside_a_method_is_an_error() {
    let err = rust_p2w::compile_to_wat("x = super()").unwrap_err();
    assert!(err.to_string().contains("super()"), "{err}");
}

#[test]
fn super_without_a_base_is_an_error() {
    let err = rust_p2w::compile_to_wat("class A:\n    def m(self):\n        return super().m()")
        .unwrap_err();
    assert!(err.to_string().contains("base class"), "{err}");
}

#[test]
fn operator_dunders_drive_arithmetic_and_equality() {
    assert_output(
        "class V:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def __add__(self, o):\n        return V(self.x + o.x, self.y + o.y)\n    def __eq__(self, o):\n        return self.x == o.x and self.y == o.y\n    def __repr__(self):\n        return \"V(\" + str(self.x) + \", \" + str(self.y) + \")\"\nprint(V(1, 2) + V(3, 4))\nprint(V(1, 2) == V(1, 2))",
        "V(4, 6)\nTrue\n",
    );
}

#[test]
fn len_and_getitem_dunders() {
    assert_output(
        "class Deck:\n    def __init__(self):\n        self.cards = [7, 8, 9]\n    def __len__(self):\n        return len(self.cards)\n    def __getitem__(self, i):\n        return self.cards[i]\nd = Deck()\nprint(len(d))\nprint(d[1])",
        "3\n8\n",
    );
}

#[test]
fn objects_without_eq_compare_by_identity() {
    assert_output(
        "class A:\n    def __init__(self):\n        self.n = 1\na = A()\nb = A()\nprint(a == a, a == b)",
        "True False\n",
    );
}

#[test]
fn class_variables_are_shared_and_shadowed_by_instance_attrs() {
    // Read falls back to the class; writing creates an instance attr that
    // shadows it (Python semantics).
    assert_output(
        "class C:\n    x = 10\na = C()\nb = C()\nprint(a.x, b.x)\na.x = 99\nprint(a.x, b.x)",
        "10 10\n99 10\n",
    );
}

#[test]
fn reading_a_method_as_a_value_is_an_error() {
    assert_raises(
        "class A:\n    def m(self):\n        return 1\na = A()\nf = a.m",
        "can't be used as a value",
    );
}

#[test]
fn class_redefinition_is_an_error() {
    let err = rust_p2w::compile_to_wat("class A:\n    def m(self):\n        return 1\nclass A:\n    def m(self):\n        return 2").unwrap_err();
    assert!(err.to_string().contains("defined twice"), "{err}");
}

#[test]
fn unknown_base_class_is_an_error() {
    let err =
        rust_p2w::compile_to_wat("class Dog(Animal):\n    def speak(self):\n        return 1")
            .unwrap_err();
    assert!(err.to_string().contains("unknown base class"), "{err}");
}

// --- slicing ---

#[test]
fn list_and_string_slices() {
    assert_output("print([0, 1, 2, 3, 4][1:3])", "[1, 2]\n");
    assert_output("print(\"abcdef\"[2:])", "cdef\n");
    assert_output("print([1, 2, 3, 4, 5][::-1])", "[5, 4, 3, 2, 1]\n");
    assert_output("print(\"hello\"[::-1])", "olleh\n");
    assert_output("print([0, 1, 2, 3, 4, 5][1:5:2])", "[1, 3]\n");
}

#[test]
fn slice_negative_and_out_of_range_bounds() {
    assert_output("print([1, 2, 3, 4][-2:])", "[3, 4]\n");
    assert_output("print([1, 2, 3][5:])", "[]\n");
    assert_output("print([1, 2, 3][3:1])", "[]\n");
    assert_output("print(\"abc\"[-10:2])", "ab\n");
}

#[test]
fn slice_step_zero_raises() {
    assert_raises("print([1, 2, 3][::0])", "slice step cannot be zero");
}

#[test]
fn slice_assignment_is_rejected() {
    let err = rust_p2w::compile_to_wat("xs = [1, 2, 3]\nxs[0:1] = [9]").unwrap_err();
    assert!(err.to_string().contains("slice assignment"), "{err}");
}

#[test]
fn slicing_a_non_sequence_errors() {
    assert_raises("x = 5\nprint(x[1:2])", "subscriptable");
}

// --- iterable builtins (range value, enumerate, zip, dict views, sum, sorted) ---

#[test]
fn range_as_a_value() {
    assert_output("print(sum(range(5)))", "10\n");
    assert_output(
        "r = range(1, 4)\nprint(len(r))\nfor x in r:\n    print(x)",
        "3\n1\n2\n3\n",
    );
    assert_output("print(sorted(range(5, 0, -1)))", "[1, 2, 3, 4, 5]\n");
}

#[test]
fn enumerate_and_zip() {
    assert_output(
        "for i, c in enumerate(\"ab\"):\n    print(i, c)",
        "0 a\n1 b\n",
    );
    assert_output(
        "for i, x in enumerate([9, 8], 1):\n    print(i, x)",
        "1 9\n2 8\n",
    );
    assert_output(
        "print([a + b for a, b in zip([1, 2, 3], [10, 20])])",
        "[11, 22]\n",
    );
}

#[test]
fn dict_views() {
    assert_output(
        "d = {\"x\": 1, \"y\": 2}\nfor k, v in d.items():\n    print(k, v)",
        "x 1\ny 2\n",
    );
    assert_output(
        "d = {\"a\": 3, \"b\": 1}\nprint(sorted(d.values()))",
        "[1, 3]\n",
    );
}

#[test]
fn sum_and_sorted() {
    assert_output("print(sum([10, 20, 30]))", "60\n");
    assert_output("print(sorted([5, 2, 8, 1]))", "[1, 2, 5, 8]\n");
    assert_output("print(sorted(\"ceab\"))", "['a', 'b', 'c', 'e']\n");
}

// --- tuples and unpacking ---

#[test]
fn tuples_print_distinctly_from_lists() {
    assert_output("print((1, 2, 3))", "(1, 2, 3)\n");
    assert_output("print([1, 2, 3])", "[1, 2, 3]\n");
    assert_output("print((1,))", "(1,)\n"); // singleton keeps the comma
    assert_output("print(())", "()\n");
    assert_output("print((1, 2) == (1, 2), (1, 2) == [1, 2])", "True False\n");
}

#[test]
fn tuple_indexing_and_len() {
    assert_output("t = (10, 20, 30)\nprint(t[1], t[-1], len(t))", "20 30 3\n");
}

#[test]
fn tuple_is_immutable() {
    // Item assignment to a tuple is a TypeError, not a silent mutation.
    assert_raises("t = (1, 2)\nt[0] = 9", "does not support item assignment");
}

#[test]
fn sets_reject_mutable_elements() {
    // A list isn't hashable, so it can't be a set member; a tuple can.
    assert_raises("s = {[1, 2]}", "unhashable type");
    assert_output("print(len({(1, 2), (3, 4)}))", "2\n");
}

#[test]
fn unpacking_and_swap() {
    assert_output("a, b = 1, 2\nprint(a, b)", "1 2\n");
    assert_output("a, b = 1, 2\na, b = b, a\nprint(a, b)", "2 1\n");
    assert_output("x, y, z = [7, 8, 9]\nprint(x + y + z)", "24\n");
}

#[test]
fn unpacking_length_mismatch_raises() {
    assert_raises("a, b = [1, 2, 3]", "values to unpack");
    assert_raises("a, b, c = (1, 2)", "values to unpack");
}

#[test]
fn for_loop_tuple_target() {
    assert_output(
        "for i, c in [(0, \"a\"), (1, \"b\")]:\n    print(i, c)",
        "0 a\n1 b\n",
    );
}

// --- augmented assignment ---

#[test]
fn augmented_assignment_forms() {
    assert_output("x = 10\nx += 5\nprint(x)", "15\n");
    assert_output("x = 10\nx -= 3\nx *= 2\nprint(x)", "14\n");
    assert_output("xs = [1, 2, 3]\nxs[1] += 100\nprint(xs)", "[1, 102, 3]\n");
    assert_output("s = \"go\"\ns += \"!\"\nprint(s)", "go!\n");
}

#[test]
fn augmented_assignment_to_non_target_is_an_error() {
    let err = rust_p2w::compile_to_wat("5 += 1").unwrap_err();
    assert!(err.to_string().contains("can only use +="), "{err}");
}

// --- comprehensions ---

#[test]
fn list_comprehensions() {
    assert_output("print([x * x for x in range(5)])", "[0, 1, 4, 9, 16]\n");
    assert_output(
        "print([x for x in range(8) if x % 2 == 1])",
        "[1, 3, 5, 7]\n",
    );
    assert_output("print([c for c in \"abc\"])", "['a', 'b', 'c']\n");
    assert_output(
        "xs = [10, 20, 30]\nprint([x + 1 for x in xs])",
        "[11, 21, 31]\n",
    );
}

#[test]
fn nested_comprehensions_and_clauses() {
    assert_output(
        "print([x + y for x in range(2) for y in range(3)])",
        "[0, 1, 2, 1, 2, 3]\n",
    );
    assert_output(
        "print([[y for y in range(x)] for x in range(3)])",
        "[[], [0], [0, 1]]\n",
    );
}

#[test]
fn dict_comprehension() {
    assert_output(
        "print({x: x * x for x in range(4)})",
        "{0: 0, 1: 1, 2: 4, 3: 9}\n",
    );
}

#[test]
fn comprehension_in_function_does_not_leak() {
    // Python 3 scopes the loop variable to the comprehension; a fresh name is
    // undefined afterward.
    let err = rust_p2w::compile_to_wat(
        "def f():\n    ys = [i for i in range(3)]\n    return i\nprint(f())",
    )
    .unwrap_err();
    assert!(err.to_string().contains("unknown name"), "{err}");
}

#[test]
fn comprehension_tuple_target() {
    assert_output("print([a + b for a, b in [(1, 2), (3, 4)]])", "[3, 7]\n");
    assert_output(
        "print([a * b for a, b in zip([1, 2, 3], [4, 5, 6])])",
        "[4, 10, 18]\n",
    );
}

// --- any() / all() and default arguments ---

#[test]
fn any_and_all() {
    assert_output("print(any([0, 1, 0]), all([1, 1]))", "True True\n");
    assert_output("print(any([0, 0]), all([1, 0]))", "False False\n");
    assert_output("print(any([]), all([]))", "False True\n");
}

#[test]
fn default_arguments() {
    assert_output(
        "def f(a, b=10):\n    return a + b\nprint(f(5), f(5, 1))",
        "15 6\n",
    );
    assert_output(
        "def g(x, y=2, z=3):\n    return x * 100 + y * 10 + z\nprint(g(1), g(1, 5), g(1, 5, 9))",
        "123 153 159\n",
    );
}

#[test]
fn default_arguments_arity_errors() {
    let err = rust_p2w::compile_to_wat("def f(a, b=1):\n    return a\nprint(f())").unwrap_err();
    assert!(
        err.to_string().contains("missing a required argument"),
        "{err}"
    );
    let err =
        rust_p2w::compile_to_wat("def f(a, b=1):\n    return a\nprint(f(1, 2, 3))").unwrap_err();
    assert!(err.to_string().contains("too many positional"), "{err}");
}

// --- str() / repr() of collections ---

#[test]
fn str_of_collections() {
    assert_output("print(str([1, 2, 3]))", "[1, 2, 3]\n");
    assert_output("print(str((1,)))", "(1,)\n");
    assert_output("print(str({\"a\": 1}))", "{'a': 1}\n");
    assert_output(
        "print(str([1, \"x\", True, None]))",
        "[1, 'x', True, None]\n",
    );
    assert_output("print(\"v=\" + str([1, 2]))", "v=[1, 2]\n");
    assert_output("print(f\"{[1, 2, 3]}\")", "[1, 2, 3]\n"); // bare f-string of a list
}

#[test]
fn set_display_is_sorted_when_orderable() {
    // Sets display in canonical sorted order when homogeneously orderable (all
    // numbers, or all strings); mixed-type sets fall back to insertion order.
    assert_output("print(str(set([3, 1, 2])))", "{1, 2, 3}\n");
    assert_output("print(set([\"c\", \"a\", \"b\"]))", "{'a', 'b', 'c'}\n");
    assert_output("print(set([2, \"a\", 1]))", "{2, 'a', 1}\n"); // mixed -> insertion
    assert_output("print(repr(\"hi\"), repr(5))", "'hi' 5\n");
}

#[test]
fn str_of_object_uses_dunder() {
    assert_output(
        "class P:\n    def __repr__(self):\n        return \"P!\"\nprint(str(P()))\nprint(f\"{P()}\")",
        "P!\nP!\n",
    );
}

/// `str()` of a float, and of a collection holding one: CPython's text, from
/// the host's formatter. (Until 2026-11-14 both were TypeErrors on WASM.)
#[test]
fn str_of_float_matches_cpython() {
    assert_output("print(str(3.14))", "3.14\n");
    assert_output("print(str([1.5]))", "[1.5]\n"); // float element
    assert_output(
        "print(str(1e16), str(1.5e-7), str(0.1 + 0.2), str(100.0))",
        "1e+16 1.5e-07 0.30000000000000004 100.0\n",
    );
}

// --- more string methods ---

#[test]
fn string_case_strip_zfill() {
    assert_output("print(\"hello WORLD\".capitalize())", "Hello world\n");
    assert_output("print(\"a nice day\".title())", "A Nice Day\n");
    assert_output("print(\"[\" + \"  x  \".lstrip() + \"]\")", "[x  ]\n");
    assert_output("print(\"[\" + \"  x  \".rstrip() + \"]\")", "[  x]\n");
    assert_output("print(\"42\".zfill(5), \"-3\".zfill(4))", "00042 -003\n");
}

// --- str.format() ---

#[test]
fn str_format_method() {
    assert_output("print(\"{} and {}\".format(1, 2))", "1 and 2\n");
    assert_output("print(\"{1}-{0}\".format(\"a\", \"b\"))", "b-a\n");
    assert_output("print(\"{:.2f}\".format(2.5))", "2.50\n");
    assert_output("print(\"[{:>4}]\".format(7))", "[   7]\n");
    assert_output("print(\"{{}} {}\".format(9))", "{} 9\n");
}

#[test]
fn str_format_errors_and_class_fallback() {
    let err = rust_p2w::compile_to_wat("print(\"{} {}\".format(1))").unwrap_err();
    assert!(err.to_string().contains("not enough arguments"), "{err}");
    let err = rust_p2w::compile_to_wat("print(\"{name}\".format(1))").unwrap_err();
    assert!(err.to_string().contains("named format fields"), "{err}");
    // a class method named `format` still dispatches
    assert_output(
        "class F:\n    def format(self):\n        return \"custom\"\nprint(F().format())",
        "custom\n",
    );
}

// --- dict and set methods ---

#[test]
fn dict_update_clear_setdefault() {
    assert_output(
        "d = {\"a\": 1}\nd.update({\"a\": 9, \"b\": 2})\nprint(d)",
        "{'a': 9, 'b': 2}\n",
    );
    assert_output(
        "d = {}\nprint(d.setdefault(\"x\", 5), d.setdefault(\"x\", 7))",
        "5 5\n",
    );
    assert_output(
        "d = {\"a\": 1, \"b\": 2}\nd.clear()\nprint(d, len(d))",
        "{} 0\n",
    );
}

#[test]
fn set_algebra_methods() {
    assert_output("print(sorted({1, 2, 3}.union({3, 4})))", "[1, 2, 3, 4]\n");
    assert_output(
        "print(sorted({1, 2, 3}.intersection([2, 3, 4])))",
        "[2, 3]\n",
    );
    assert_output("print(sorted({1, 2, 3}.difference({2})))", "[1, 3]\n");
    assert_output(
        "print({1, 2}.issubset({1, 2, 3}), {1, 2, 3}.issuperset({1, 2}), {1, 5}.issubset({1, 2}))",
        "True True False\n",
    );
}

// --- list methods ---

#[test]
fn list_sort_reverse() {
    assert_output("xs = [3, 1, 2]\nxs.sort()\nprint(xs)", "[1, 2, 3]\n");
    assert_output("xs = [1, 2, 3]\nxs.reverse()\nprint(xs)", "[3, 2, 1]\n");
    assert_output(
        "w = [\"pear\", \"apple\", \"fig\"]\nw.sort()\nprint(w)",
        "['apple', 'fig', 'pear']\n",
    );
}

#[test]
fn list_insert_extend() {
    assert_output(
        "xs = [1, 2, 3]\nxs.insert(1, 99)\nprint(xs)",
        "[1, 99, 2, 3]\n",
    );
    assert_output(
        "xs = [1]\nxs.insert(0, 0)\nxs.insert(99, 5)\nprint(xs)",
        "[0, 1, 5]\n",
    );
    assert_output(
        "xs = [1, 2]\nxs.extend([3, 4])\nprint(xs)",
        "[1, 2, 3, 4]\n",
    );
}

#[test]
fn list_count_index() {
    assert_output("print([1, 2, 2, 3, 2].count(2))", "3\n");
    assert_output("print([10, 20, 30].index(20))", "1\n");
    assert_raises("print([1, 2, 3].index(9))", "not in the sequence");
}

#[test]
fn str_index_and_count_still_work() {
    assert_output(
        "print(\"banana\".count(\"a\"), \"banana\".index(\"nan\"))",
        "3 2\n",
    );
    assert_raises("print(\"abc\".index(\"z\"))", "not in the sequence");
}

// --- set operations ---

#[test]
fn set_operations() {
    assert_output("print(sorted({1, 2, 3} | {3, 4, 5}))", "[1, 2, 3, 4, 5]\n");
    assert_output("print(sorted({1, 2, 3} & {2, 3, 4}))", "[2, 3]\n");
    assert_output("print(sorted({1, 2, 3} - {2}))", "[1, 3]\n");
    assert_output("print(sorted({1, 2, 3} ^ {3, 4}))", "[1, 2, 4]\n");
}

#[test]
fn set_op_augmented_and_precedence() {
    assert_output("s = {1}\ns |= {2, 3}\nprint(sorted(s))", "[1, 2, 3]\n");
    // & binds tighter than |
    assert_output("print(sorted({1, 2} | {3} & {3, 9}))", "[1, 2, 3]\n");
}

#[test]
fn set_op_on_non_set_is_an_error() {
    // `1 | 2` is now integer bitwise (see int_bitwise_and_set_dispatch); but
    // mixing a set with a non-set operand is still invalid.
    run_expect_error("print({1, 2} | 3)");
}

// --- f-string format specs ---

#[test]
fn fstring_format_specs() {
    assert_output("print(f\"{3.14159:.2f}\")", "3.14\n");
    assert_output("print(f\"{1.5:.0f}\")", "2\n"); // ties to even
    assert_output("print(f\"[{42:5}]\")", "[   42]\n");
    assert_output("print(f\"[{42:<5}]\")", "[42   ]\n");
    assert_output("print(f\"[{42:^5}]\")", "[ 42  ]\n");
    assert_output("print(f\"[{7:03}]\")", "[007]\n");
    assert_output("print(f\"[{'hi':>6}]\")", "[    hi]\n");
}

#[test]
fn format_builtin_and_slice_colon_not_a_spec() {
    assert_output("print(format(255, \"d\"))", "255\n");
    assert_output("print(format(3.14159, \".3f\"))", "3.142\n");
    // a slice colon inside an f-string field is NOT a format spec
    assert_output("xs = [1, 2, 3, 4]\nprint(f\"{xs[1:3][0]}\")", "2\n");
}

#[test]
fn bad_format_spec_is_an_error() {
    let err = rust_p2w::compile_to_wat("x = 1\nprint(f\"{x:q}\")").unwrap_err();
    assert!(err.to_string().contains("unsupported format"), "{err}");
}

// --- sets ---

#[test]
fn set_basics() {
    // Insertion order is deterministic here (our sets iterate in insertion
    // order — a documented divergence from CPython's hash order).
    assert_output("print(set([1, 2, 3]))", "{1, 2, 3}\n");
    assert_output("print(set())", "set()\n");
    assert_output("print(len({1, 1, 2}))", "2\n");
    assert_output("print(3 in {1, 2, 3}, 9 in {1, 2, 3})", "True False\n");
}

#[test]
fn set_empty_is_falsy() {
    assert_output(
        "if set():\n    print(\"y\")\nelse:\n    print(\"n\")",
        "n\n",
    );
}

#[test]
fn set_add_discard_remove() {
    assert_output(
        "s = set()\ns.add(5)\ns.add(5)\ns.add(7)\nprint(sorted(s))",
        "[5, 7]\n",
    );
    assert_output(
        "s = set([1, 2, 3])\ns.discard(2)\ns.discard(9)\nprint(sorted(s))",
        "[1, 3]\n",
    );
    assert_raises("s = set([1])\ns.remove(2)", "KeyError");
}

// --- keyword arguments ---

#[test]
fn keyword_arguments() {
    assert_output(
        "def f(a, b=2, c=3):\n    return a * 100 + b * 10 + c\nprint(f(1), f(1, c=9), f(c=9, a=1))",
        "123 129 129\n",
    );
}

#[test]
fn keyword_argument_errors() {
    let err = rust_p2w::compile_to_wat("def f(a):\n    return a\nprint(f(b=1))").unwrap_err();
    assert!(
        err.to_string().contains("unexpected keyword argument"),
        "{err}"
    );
    let err = rust_p2w::compile_to_wat("def f(a, b):\n    return a\nprint(f(1, a=2))").unwrap_err();
    assert!(err.to_string().contains("multiple values"), "{err}");
    let err = rust_p2w::compile_to_wat("def f(a, b):\n    return a\nprint(f(b=2))").unwrap_err();
    assert!(
        err.to_string().contains("missing a required argument"),
        "{err}"
    );
    let err = rust_p2w::compile_to_wat("def f(a, b):\n    return a\nprint(f(a=1, 2))").unwrap_err();
    assert!(
        err.to_string().contains("positional argument can't follow"),
        "{err}"
    );
}

// --- generator expressions ---

#[test]
fn generator_expression_call_args() {
    assert_output("print(sum(x * x for x in range(4)))", "14\n");
    assert_output("print(max(x % 5 for x in [7, 12, 3]))", "3\n");
    assert_output("print(\",\".join(str(i) for i in range(3)))", "0,1,2\n");
}

#[test]
fn parenthesized_generator_expression() {
    assert_output("g = (x + 1 for x in [10, 20])\nprint(sum(g))", "32\n");
}

// --- math module ---

#[test]
fn math_module() {
    assert_output("import math\nprint(math.sqrt(9.0))", "3.0\n");
    assert_output(
        "import math\nprint(math.floor(2.9), math.ceil(2.1))",
        "2 3\n",
    );
    assert_output(
        "import math\nprint(math.trunc(-4.8), math.fabs(-3.0))",
        "-4 3.0\n",
    );
    assert_output("import math\nprint(math.pi)", "3.141592653589793\n");
}

#[test]
fn math_errors() {
    let err = rust_p2w::compile_to_wat("import os").unwrap_err();
    assert!(err.to_string().contains("isn't available"), "{err}");
    let err = rust_p2w::compile_to_wat("import math\nprint(math.nope(1))").unwrap_err();
    assert!(err.to_string().contains("no function"), "{err}");
}

// --- min/max iterable, bool, round ---

#[test]
fn min_max_over_iterable_and_args() {
    assert_output("print(min([4, 2, 7, 1]), max([4, 2, 7, 1]))", "1 7\n");
    assert_output("print(min(3, 9, 1), max(3, 9, 1))", "1 9\n");
    assert_output("print(min(\"cat\", \"ant\"))", "ant\n");
}

#[test]
fn min_of_empty_raises() {
    assert_raises("print(min([]))", "empty sequence");
}

#[test]
fn bool_builtin() {
    assert_output(
        "print(bool(0), bool(3), bool(\"\"), bool([1]))",
        "False True False True\n",
    );
}

#[test]
fn round_builtin() {
    assert_output("print(round(2.5), round(3.5), round(-0.5))", "2 4 0\n"); // ties to even
    assert_output("print(round(2.7), round(2.4))", "3 2\n");
    assert_output("print(round(3.14159, 2))", "3.14\n");
}

// --- float() ---

#[test]
fn float_builtin() {
    assert_output("print(float(\"3.5\"))", "3.5\n");
    assert_output("print(float(\"-2\"))", "-2.0\n");
    assert_output("print(float(5), float(2.5))", "5.0 2.5\n");
    assert_output("print(float(\"1.5e2\"))", "150.0\n");
}

#[test]
fn float_of_bad_string_raises() {
    assert_raises(
        "print(float(\"1.2.3\"))",
        "could not convert string to float",
    );
    assert_raises("print(float(\"abc\"))", "could not convert string to float");
}

// --- dict .get/.pop and list .pop ---

#[test]
fn dict_get_and_pop() {
    assert_output(
        "d = {\"a\": 1}\nprint(d.get(\"a\"), d.get(\"x\"), d.get(\"x\", 0))",
        "1 None 0\n",
    );
    assert_output(
        "d = {\"a\": 1, \"b\": 2}\nprint(d.pop(\"a\"))\nprint(d)",
        "1\n{'b': 2}\n",
    );
    assert_output("d = {}\nprint(d.pop(\"x\", -1))", "-1\n");
}

#[test]
fn dict_pop_missing_without_default_raises() {
    assert_raises("d = {}\nd.pop(\"x\")", "KeyError");
}

#[test]
fn list_pop() {
    assert_output("xs = [1, 2, 3]\nprint(xs.pop())\nprint(xs)", "3\n[1, 2]\n");
    assert_output("xs = [1, 2, 3]\nprint(xs.pop(0))\nprint(xs)", "1\n[2, 3]\n");
}

// --- power operator ---

#[test]
fn power_operator() {
    assert_output("print(2 ** 10)", "1024\n");
    assert_output("print(3 ** 0, 2 ** 1)", "1 2\n");
    assert_output("print(2 ** -1)", "0.5\n");
    assert_output("print(2.0 ** 3)", "8.0\n");
}

#[test]
fn power_precedence_and_associativity() {
    assert_output("print(-2 ** 2)", "-4\n"); // -(2 ** 2)
    assert_output("print((-2) ** 2)", "4\n");
    assert_output("print(2 ** 3 ** 2)", "512\n"); // right-assoc
    assert_output("print(2 * 3 ** 2)", "18\n"); // ** tighter than *
}

// --- string methods ---

#[test]
fn string_split() {
    assert_output("print(\"a b c\".split())", "['a', 'b', 'c']\n");
    assert_output("print(\"  x   y \".split())", "['x', 'y']\n");
    assert_output("print(\"a,b,,c\".split(\",\"))", "['a', 'b', '', 'c']\n");
    assert_output("print(\"\".split())", "[]\n");
    assert_output("print(\"\".split(\",\"))", "['']\n");
}

#[test]
fn string_strip_case_join() {
    assert_output("print(\"  hi  \".strip())", "hi\n");
    assert_output(
        "print(\"MixEd\".upper(), \"MixEd\".lower())",
        "MIXED mixed\n",
    );
    assert_output("print(\"-\".join([\"a\", \"b\", \"c\"]))", "a-b-c\n");
    assert_output("print(\"\".join([\"a\", \"b\"]))", "ab\n");
}

#[test]
fn string_count_find_classify() {
    assert_output(
        "print(\"banana\".count(\"a\"), \"banana\".count(\"na\"))",
        "3 2\n",
    );
    assert_output(
        "print(\"hello\".find(\"ll\"), \"hello\".find(\"x\"))",
        "2 -1\n",
    );
    assert_output(
        "print(\"42\".isdigit(), \"4a\".isdigit(), \"abc\".isalpha())",
        "True False True\n",
    );
}

#[test]
fn string_replace_and_affix_tests() {
    assert_output("print(\"a.b.c\".replace(\".\", \"/\"))", "a/b/c\n");
    assert_output("print(\"aaaa\".replace(\"aa\", \"b\"))", "bb\n");
    assert_output(
        "print(\"file.py\".endswith(\".py\"), \"file.py\".startswith(\"file\"))",
        "True True\n",
    );
    assert_output("print(\"hi\".startswith(\"hello\"))", "False\n");
}

#[test]
fn string_method_name_falls_back_to_class_method() {
    // A class defining `upper` still dispatches there (not the string helper).
    assert_output(
        "class Shout:\n    def __init__(self, s):\n        self.s = s\n    def upper(self):\n        return self.s + \"!!!\"\nprint(Shout(\"hi\").upper())",
        "hi!!!\n",
    );
}

// --- seed() (host capability) ---

#[test]
fn seed_capability() {
    // seed() returns the host-provided per-attempt integer (42 in tests).
    assert_output("print(seed())", "42\n");
}

#[test]
fn report_capability() {
    // report(score, trace): score is passed as an f64 param; only trace is
    // marshalled as a string (drained from the arg stack). The test host echoes
    // both, formatting the score to one decimal (1.0 -> "1.0").
    assert_output(r#"report(1.0, "ok")"#, "report: score=1.0 trace=ok");
}

#[test]
fn evidence_capability() {
    // evidence(key, value): structured ECD observables that accumulate across
    // calls, alongside the summary report().
    assert_output(
        "evidence(\"used_loop\", \"yes\")\nevidence(\"attempts\", str(3))\nreport(1.0, \"done\")",
        "evidence: used_loop=yes\nevidence: attempts=3\nreport: score=1.0 trace=done",
    );
}

#[test]
fn field_capabilities() {
    // set_field stores; get_field reads it back ("" when absent).
    assert_output(
        "set_field(\"name\", \"Ada\")\nprint(get_field(\"name\"))\nprint(get_field(\"missing\"))",
        "Ada\n\n",
    );
}

// --- input() / stdin ---

#[test]
fn input_reads_a_line() {
    assert_io(
        "name = input()\nprint(\"Hello, \" + name + \"!\")",
        "World\n",
        "Hello, World!\n",
    );
}

#[test]
fn int_of_input_and_str_parsing() {
    assert_io("n = int(input())\nprint(n * n)", "7\n", "49\n");
    assert_io("print(int(\"  -42  \"))", "", "-42\n");
}

#[test]
fn int_of_bad_string_raises() {
    assert_raises("print(int(\"12x\"))", "invalid literal for int");
}

#[test]
fn input_loop_sums_n_numbers() {
    assert_io(
        "total = 0\nfor i in range(int(input())):\n    total += int(input())\nprint(total)",
        "3\n10\n20\n30\n",
        "60\n",
    );
}

#[test]
fn input_prompt_is_printed() {
    assert_io("x = input(\"name? \")\nprint(x)", "Sam\n", "name? Sam\n");
}

#[test]
fn no_input_means_no_read_char_import() {
    // A program that never calls input() must not import read_char (so existing
    // hosts that don't provide it keep working).
    let wat = rust_p2w::compile_to_wat("print(1)").unwrap();
    assert!(
        !wat.contains("read_char"),
        "read_char imported without input()"
    );
    let wat = rust_p2w::compile_to_wat("x = input()\nprint(x)").unwrap();
    assert!(wat.contains("read_char"), "read_char missing with input()");
}

// --- differential testing against real CPython, when available ---

/// Programs that print ints, bools, and strings (`/` is still rejected, so it
/// stays out of the corpus). All intermediate values must fit in i32: runtime
/// arithmetic still wraps where Python promotes to bignum — a known
/// divergence not yet handled.
const DIFFERENTIAL_CORPUS: &[&str] = &[
    "print(True)\nprint(False)\nprint(1 == 1, 2 < 1)\nprint(5 > 4 > 3)",
    "print(True + 1, False * 10, not False)",
    "x = 7\nprint(x and True, 0 or False)",
    "x = \"hello\"\nprint(x, x + \"!\")",
    "s = \"\"\nfor i in range(4):\n    s = s + \"ab\"\nprint(s)\nprint(s == \"abababab\")",
    "print(\"abc\" == \"abc\", \"abc\" == \"abd\", \"1\" == 1)",
    "print(7 / 2, 4 / 2, 1.0 / 4)",
    "print(0.1 + 0.2)\nprint(0.1 + 0.2 == 0.3)",
    "print(1.5 + 2, 2 * 1.5, 5 - 0.5, -(1.5))",
    "print(7.5 // 2, -3.5 // 1, 7.5 % 2, -7.5 % 2)",
    "print(1.5 < 2, 1 == 1.0, 2.0 == 2)",
    "x = 0.0\nif x:\n    print(\"t\")\nelse:\n    print(\"f\")",
    "def fib(n):\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\nprint(fib(12))",
    "def greet(name):\n    return \"hi \" + name\nprint(greet(\"Felicia\"))",
    "bonus = 10\ndef score(p):\n    return p + bonus\nprint(score(5), score(0.5))",
    "def f():\n    x = 1\nprint(f(), None == None, not None)",
    "def is_even(n):\n    if n == 0:\n        return True\n    return is_odd(n - 1)\ndef is_odd(n):\n    if n == 0:\n        return False\n    return is_even(n - 1)\nprint(is_even(8), is_odd(8))",
    "print([1, \"a\", True, None, 2.5])\nprint([[1, 2], []])",
    "xs = [10, 20, 30]\nxs[1] = 99\nprint(xs[0], xs[-1], len(xs), xs)",
    "xs = []\nfor i in range(12):\n    xs.append(i)\nprint(len(xs), xs[-1], xs == [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11])",
    "total = 0\nfor x in [2, 4, 6]:\n    total = total + x\nfor c in \"ab\":\n    print(c)\nprint(total, [1] + [2, 3])",
    "def tail(xs):\n    return xs[-1]\nprint(tail([5, 6, 7]), tail(\"xyz\"))",
    "d = {\"a\": 1, \"b\": 2}\nd[\"a\"] = 10\nd[\"c\"] = 3\nprint(d, len(d), d[\"c\"])",
    "d = {\"x\": 1, \"y\": 2}\nfor k in d:\n    print(k, d[k])\nprint(d == {\"y\": 2, \"x\": 1})",
    "print({})\nprint({1: \"one\", \"two\": [2, 2.5]})",
    "counts = {}\nfor c in \"abracadabra\":\n    if c in counts:\n        counts[c] = counts[c] + 1\n    else:\n        counts[c] = 1\nprint(counts)",
    "print(2 in [1, 2], \"a\" in {\"a\": 1}, \"cad\" in \"abracadabra\", 9 not in [1], not 5 in [1])",
    "name = \"sam\"\nscore = 8\nprint(f\"{name}: {score}/10 = {score * 10}%\")",
    "print(str(42) + str(0) + str(-7), str(True), str(None))",
    "print(abs(-5), abs(-2.5), min(3, 7), max(3, 7), min(1, 2.0), int(3.7), int(-3.7), int(True))",
    "for i in range(3):\n    print(f\"line {i}: {i * i}\")",
    "if \"\":\n    print(\"y\")\nelse:\n    print(\"n\")\nprint(\"\" or \"fb\", \"a\" and \"b\")",
    "print(2 and 1)\nprint(0 and 1)\nprint(4 or 2)\nprint(0 or 7)",
    "print(7 // 2, -7 // 2, 7 // -2, -7 // -2)",
    "print(7 % 2, -7 % 2, 7 % -2, -7 % -2)",
    "n = 3\nfor i in range(0, n):\n    n = n + 1\nprint(n)",
    "for i in range(3):\n    i = i * 10\nprint(i)",
    "for i in range(5, 0, -1):\n    print(i)",
    "x = 5\nif 0 <= x <= 10:\n    print(\"in\")\nelse:\n    print(\"out\")",
    "print(-(-2147483647) - 1)",
    "total = 0\nfor i in range(1, 101):\n    total = total + i\nprint(total)",
    "i = 3\nwhile i > 0:\n    print(i)\n    i = i - 1",
    "i = 0\nwhile True:\n    i = i + 1\n    if i == 3:\n        break\nprint(i)",
    "for i in range(6):\n    if i % 2 == 0:\n        continue\n    if i == 5:\n        break\n    print(i)",
    "i = 0\nwhile i < 5:\n    i = i + 1\n    if i % 2 == 0:\n        continue\n    print(i)",
    // --- classes (bare-object printing is excluded: CPython's default repr
    //     includes a module path and address we don't reproduce) ---
    "class Point:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def total(self):\n        return self.x + self.y\np = Point(3, 4)\nprint(p.x, p.y, p.total())",
    "class Counter:\n    def __init__(self):\n        self.n = 0\n    def inc(self):\n        self.n = self.n + 1\nc = Counter()\nc.inc()\nc.inc()\nc.inc()\nprint(c.n)",
    "class Animal:\n    def __init__(self, name):\n        self.name = name\n    def speak(self):\n        return self.name + \" makes a sound\"\n    def kind(self):\n        return \"animal\"\nclass Dog(Animal):\n    def speak(self):\n        return self.name + \" barks\"\nd = Dog(\"Rex\")\nprint(d.speak(), d.kind(), d.name)",
    "class Bag:\n    def __init__(self):\n        self.items = []\n    def add(self, x):\n        self.items.append(x)\n    def total(self):\n        t = 0\n        for it in self.items:\n            t = t + it\n        return t\nb = Bag()\nb.add(10)\nb.add(20)\nb.add(5)\nprint(b.items, b.total())",
    "class Box:\n    def __init__(self, v):\n        self.v = v\ndef bump(box):\n    box.v = box.v + 1\nboxes = [Box(1), Box(2)]\nbump(boxes[0])\nbump(boxes[1])\nprint(boxes[0].v, boxes[1].v)",
    "class Animal:\n    def __init__(self, name):\n        self.name = name\n    def speak(self):\n        return self.name + \" makes a sound\"\nclass Dog(Animal):\n    def __init__(self, name):\n        super().__init__(name)\n        self.tricks = []\n    def speak(self):\n        return super().speak() + \"; \" + self.name + \" barks\"\n    def learn(self, t):\n        self.tricks.append(t)\nd = Dog(\"Rex\")\nd.learn(\"sit\")\nd.learn(\"roll\")\nprint(d.speak())\nprint(d.tricks)",
    "class Q:\n    def __init__(self, n):\n        self.n = n\n    def __str__(self):\n        return \"str-\" + str(self.n)\n    def __repr__(self):\n        return \"repr-\" + str(self.n)\nq = Q(5)\nprint(q)\nprint([q, Q(6)])\nprint({1: Q(7)})",
    // operator dunders: arithmetic, ==, repr
    "class V:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n    def __add__(self, o):\n        return V(self.x + o.x, self.y + o.y)\n    def __sub__(self, o):\n        return V(self.x - o.x, self.y - o.y)\n    def __mul__(self, k):\n        return V(self.x * k, self.y * k)\n    def __eq__(self, o):\n        return self.x == o.x and self.y == o.y\n    def __repr__(self):\n        return \"V(\" + str(self.x) + \", \" + str(self.y) + \")\"\na = V(1, 2)\nb = V(3, 4)\nprint(a + b)\nprint(b - a)\nprint(a * 3)\nprint(a == V(1, 2), a == b)",
    // ordered comparisons
    "class T:\n    def __init__(self, c):\n        self.c = c\n    def __lt__(self, o):\n        return self.c < o.c\n    def __le__(self, o):\n        return self.c <= o.c\n    def __gt__(self, o):\n        return self.c > o.c\n    def __ge__(self, o):\n        return self.c >= o.c\na = T(10)\nb = T(20)\nprint(a < b, a > b, a <= T(10), b >= a)",
    // __len__ and __getitem__
    "class Deck:\n    def __init__(self):\n        self.cards = [10, 20, 30]\n    def __len__(self):\n        return len(self.cards)\n    def __getitem__(self, i):\n        return self.cards[i]\nd = Deck()\nprint(len(d), d[0], d[2])",
    // default __eq__ is identity; __eq__ also drives `in`
    "class A:\n    def __init__(self):\n        self.x = 1\na = A()\nb = A()\nprint(a == a, a == b, a != b)",
    "class P:\n    def __init__(self, n):\n        self.n = n\n    def __eq__(self, o):\n        return self.n == o.n\nps = [P(1), P(2), P(3)]\nprint(P(2) in ps, P(9) in ps)",
    // class variables: shared default, instance read falls back to class
    "class Dog:\n    species = \"Canis familiaris\"\n    legs = 4\n    def __init__(self, name):\n        self.name = name\nd = Dog(\"Rex\")\ne = Dog(\"Fido\")\nprint(d.name, d.species, d.legs)\nprint(e.species, e.legs)",
    // class variable inherited through the base, and shadowed per instance
    "class Base:\n    kind = \"base\"\nclass Sub(Base):\n    def __init__(self):\n        self.n = 1\ns = Sub()\nprint(s.kind)\ns.kind = \"local\"\nt = Sub()\nprint(s.kind, t.kind)",
    // list slicing: bounds, steps, negatives, reversal, empties
    "xs = [0, 1, 2, 3, 4, 5]\nprint(xs[1:4], xs[:3], xs[3:], xs[:])\nprint(xs[::2], xs[::-1], xs[1:5:2])\nprint(xs[-2:], xs[:-2], xs[-3:-1])",
    "xs = [1, 2, 3]\nprint(xs[5:], xs[1:1], xs[3:1], xs[-10:2], xs[::-2])",
    "xs = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]\nprint(xs[8:2:-1], xs[::-3], xs[7:0:-2])",
    // string slicing
    "s = \"abcdef\"\nprint(s[1:4], s[::-1], s[::2], s[2:], s[:3], s[-2:])\nprint(s[1:5:2] + s[::-1])",
    // slices compose with other features (function, len, concat)
    "def mid(xs):\n    return xs[1:-1]\nprint(mid([10, 20, 30, 40]), mid(\"hello\"), len([1,2,3,4][::2]))",
    // list comprehensions: range, filters, sequences, nesting
    "print([x * x for x in range(6)])\nprint([x for x in range(10) if x % 2 == 0])",
    "print([c for c in \"hello\" if c != \"l\"])\nxs = [1, 2, 3, 4, 5]\nprint([x * 10 for x in xs], [x for x in xs if x > 2])",
    "print([x + y for x in range(3) for y in range(3)])\nprint([[y for y in range(x)] for x in range(4)])",
    "print([x for x in range(10) if x in [2, 4, 6]])\nprint([x for x in range(20, 0, -5)])",
    // dict comprehensions
    "print({x: x * x for x in range(5)})\nprint({c: 1 for c in \"aba\"})",
    // comprehension inside a function (fresh loop var, doesn't leak)
    "def squares(n):\n    return [i * i for i in range(n)]\nprint(squares(4), squares(0))",
    // comprehension composed with len / concat / slice
    "ns = [x for x in range(8) if x % 3 != 0]\nprint(ns, len(ns), ns[::-1])",
    // augmented assignment on variables, indices, attributes
    "x = 5\nx += 3\nx *= 2\nx -= 1\nprint(x)\nn = 17\nn //= 5\nn %= 2\nprint(n)\ny = 10.0\ny /= 4\nprint(y)",
    "xs = [1, 2, 3]\nxs[0] += 10\nxs[-1] *= 2\nprint(xs)\ns = \"a\"\ns += \"bc\"\nprint(s)",
    "counts = {}\nfor c in \"abracadabra\":\n    if c in counts:\n        counts[c] += 1\n    else:\n        counts[c] = 1\nprint(counts)",
    "class C:\n    def __init__(self):\n        self.n = 0\n    def add(self, k):\n        self.n += k\nc = C()\nc.add(5)\nc.add(3)\nprint(c.n)",
    // tuples: literals, indexing, len, singleton/empty, equality, membership
    "t = (1, 2, 3)\nprint(t, t[0], t[-1], len(t))\nprint((1,), (), (1, 2))",
    "print((1, 2) == (1, 2), (1, 2) == (1, 3), (1,) == [1])\nprint(2 in (1, 2, 3), 5 in (1, 2, 3))",
    // unpacking assignment, swap, from a list, to index/attr targets
    "a, b = 10, 20\nprint(a, b)\na, b = b, a\nprint(a, b)\nx, y, z = [1, 2, 3]\nprint(x, y, z)",
    "xs = [0, 0]\nxs[0], xs[1] = 5, 6\nprint(xs)",
    "class P:\n    def __init__(self):\n        self.x = 0\n        self.y = 0\np = P()\np.x, p.y = 3, 4\nprint(p.x, p.y)",
    // for-loop tuple targets + tuple element comprehension
    "for k, v in [(1, \"a\"), (2, \"b\")]:\n    print(k, v)\nprint([(x, x * x) for x in range(4)])",
    "total = 0\nfor a, b in [(1, 2), (3, 4), (5, 6)]:\n    total += a + b\nprint(total)",
    // returning a tuple, then unpacking it
    "def minmax(xs):\n    lo = xs[0]\n    hi = xs[0]\n    for v in xs:\n        if v < lo:\n            lo = v\n        if v > hi:\n            hi = v\n    return lo, hi\nlow, high = minmax([4, 1, 8, 3])\nprint(low, high)",
    // range as a value: iterate, sum, len, membership
    "r = range(3)\nfor x in r:\n    print(x)\nprint(sum(range(5)), len(range(10)), 2 in range(5), 9 in range(5))\nprint(sum(range(1, 101)))",
    // enumerate (default and custom start)
    "for i, c in enumerate(\"abc\"):\n    print(i, c)\nfor i, x in enumerate([10, 20], 1):\n    print(i, x)",
    // zip (stops at the shorter input)
    "for a, b in zip([1, 2, 3], \"ab\"):\n    print(a, b)\nprint([a + b for a, b in zip([1, 2], [10, 20])])",
    // dict views: iterate keys / values / items
    "d = {\"a\": 1, \"b\": 2, \"c\": 3}\nfor k in d.keys():\n    print(k)\nfor v in d.values():\n    print(v)\nfor k, v in d.items():\n    print(k, v)\nprint(sorted(d.keys()))",
    // sum and sorted
    "print(sum([1, 2, 3, 4]), sum([1.5, 2.5]))\nprint(sorted([3, 1, 2]), sorted([3, 1.5, 2]))\nprint(sorted(\"dcba\"), sorted([\"banana\", \"apple\", \"cherry\"]))",
    // tuple-target comprehensions over items()/zip
    "d = {\"a\": 1, \"b\": 2}\nprint({v: k for k, v in d.items()})\nprint([k for k, v in d.items() if v > 1])",
    "print([a * b for a, b in zip([1, 2, 3], [4, 5, 6])])",
    // string methods: split, strip, upper/lower, join
    "print(\"hello world\".split())\nprint(\"a,b,,c\".split(\",\"))\nprint(\"a b c\".split(\" \"))",
    "print(\"  trim me  \".strip(), \"Hello\".upper(), \"Hello\".lower())",
    "print(\"-\".join([\"a\", \"b\", \"c\"]), \",\".join([str(i) for i in range(4)]))",
    "print(\"\".split(), \"\".split(\",\"))\nwords = \"the quick brown fox\".split()\nprint(len(words), words[0], words[-1])",
    "print(sum([int(x) for x in \"1 2 3 4\".split()]))",
    // power operator (** binds tighter than unary minus, right-associative)
    "print(2 ** 10, 3 ** 0, 5 ** 1)\nprint(2 ** -1, 2.0 ** 3, 10 ** -2)\nprint(-2 ** 2, (-2) ** 2, 2 ** 3 ** 2)",
    "n = 5\nprint(n ** 2 + 1)\nb = 2\nb **= 5\nprint(b)\nprint([i ** 2 for i in range(5)])",
    // string replace / startswith / endswith
    "print(\"a-b-c\".replace(\"-\", \"+\"))\nprint(\"hello\".replace(\"l\", \"LL\"))\nprint(\"aaa\".replace(\"a\", \"\"))",
    "print(\"hello.py\".endswith(\".py\"), \"hello.py\".startswith(\"he\"), \"x\".startswith(\"xy\"))",
    // float() — strings (exactly-representable values) and numbers
    "print(float(\"2.5\"), float(\"-0.25\"), float(\"100\"), float(\"3.0\"))",
    "print(float(\"1e3\"), float(\"2.5e2\"), float(\"1.25e2\"))\nprint(float(5), float(True), float(2.5))",
    // dict .get / .pop and list .pop
    "d = {\"a\": 1, \"b\": 2}\nprint(d.get(\"a\"), d.get(\"z\"), d.get(\"z\", -1))\nprint(d.pop(\"a\"), d)\nprint(d.pop(\"z\", 99))",
    "xs = [10, 20, 30, 40]\nprint(xs.pop(), xs)\nprint(xs.pop(0), xs)",
    // any() / all()
    "print(any([0, 0, 1]), any([0, 0]), all([1, 1, 1]), all([1, 0]))\nprint(any([]), all([]))",
    "print(any([x > 2 for x in [1, 2, 3]]), all([x > 0 for x in [1, 2, 3]]))",
    // default arguments
    "def greet(name, greeting=\"Hello\"):\n    return greeting + \", \" + name + \"!\"\nprint(greet(\"Sam\"))\nprint(greet(\"Sam\", \"Hi\"))",
    "def f(a, b=1, c=2):\n    return a + b + c\nprint(f(10), f(10, 20), f(10, 20, 30))",
    // min/max over an iterable or several args; bool(); round() to int
    "print(min([3, 1, 2]), max([3, 1, 2]), min(5, 2, 8), max(5, 2, 8))\nprint(min(\"banana\", \"apple\"), max([1.5, 2, 0.5]))",
    "print(bool(0), bool(1), bool(\"\"), bool(\"x\"), bool([]), bool([1]))",
    "print(round(2.5), round(3.5), round(2.4), round(-2.5), round(0.5))",
    // math module (sqrt is correctly-rounded in both WASM and CPython)
    "import math\nprint(math.sqrt(16), math.sqrt(2))\nprint(math.floor(3.7), math.ceil(3.2), math.trunc(-3.7))\nprint(math.fabs(-5.5))",
    "import math\nprint(round(math.pi, 5), round(math.e, 5), int(math.sqrt(144)))",
    // generator expressions as sole call arguments (materialized as lists)
    "print(sum(x * x for x in range(5)))\nprint(any(x > 3 for x in [1, 2, 3, 4]), all(x > 0 for x in [1, 2, 3]))",
    "print(max(len(w) for w in [\"a\", \"bbb\", \"cc\"]))\nprint(sorted(x % 3 for x in range(6)))",
    "words = [\"hi\", \"world\"]\nprint(\" \".join(w.upper() for w in words))",
    // string count / find / isdigit / isalpha
    "print(\"abracadabra\".count(\"a\"), \"abracadabra\".count(\"bra\"), \"xyz\".count(\"q\"))",
    "print(\"hello world\".find(\"world\"), \"hello\".find(\"z\"))",
    "print(\"123\".isdigit(), \"12a\".isdigit(), \"abc\".isalpha(), \"ab1\".isalpha(), \"\".isdigit())",
    // capitalize / title / lstrip / rstrip / zfill
    "print(\"hello world\".capitalize(), \"hello world\".title())\nprint(\"the QUICK fox\".title())",
    "print(\"  hi  \".lstrip() + \"|\", \"|\" + \"  hi  \".rstrip())\nprint(\"5\".zfill(3), \"-5\".zfill(3), \"+7\".zfill(4))",
    // keyword arguments (order-independent; can skip a middle default)
    "def rect(w, h=1, label=\"r\"):\n    return label + str(w * h)\nprint(rect(5), rect(5, 2), rect(5, label=\"x\"))\nprint(rect(w=4, h=3), rect(h=3, w=4))",
    "def f(a, b, c):\n    return a * 100 + b * 10 + c\nprint(f(1, c=3, b=2), f(c=3, a=1, b=2))",
    // sets — only order-independent operations (CPython set order is hash-based)
    "print(len(set([3, 1, 2, 1, 3])))\ns = set([1, 2, 3])\nprint(2 in s, 5 in s)",
    "print(set([1, 2]) == set([2, 1]), set([1]) == set([1, 2]))\nprint(sorted(set([3, 1, 2, 1])))",
    "seen = set()\nfor x in [1, 2, 2, 3, 1]:\n    seen.add(x)\nprint(len(seen), sorted(seen))",
    "print(sorted({x % 3 for x in range(10)}))\nprint(sorted(set(\"mississippi\")))",
    "print(len({1, 1, 2, 3, 3}), sorted({c for c in \"hello\"}))",
    // set operations: union | / intersection & / difference - / sym-diff ^
    "a = set([1, 2, 3, 4])\nb = set([3, 4, 5, 6])\nprint(sorted(a | b), sorted(a & b))\nprint(sorted(a - b), sorted(b - a), sorted(a ^ b))",
    "s = {1, 2}\ns |= {2, 3, 4}\nprint(sorted(s))\nprint(sorted({1, 2, 3} - {2} | {5}))",
    "print(sorted({1, 2, 3, 4} & {2, 4, 6}), sorted({1, 2} | {3} & {3, 4}))",
    // list methods: sort, reverse, insert, extend, count, index
    "xs = [3, 1, 2]\nxs.sort()\nprint(xs)\nxs.reverse()\nprint(xs)\nxs.insert(1, 99)\nprint(xs)\nxs.extend([7, 8])\nprint(xs)",
    "print([1, 2, 2, 3, 2].count(2), [\"a\", \"b\", \"c\"].index(\"b\"))\nprint((1, 2, 3).count(2), (5, 6, 7).index(7))",
    "words = [\"banana\", \"apple\", \"cherry\"]\nwords.sort()\nprint(words)\nnums = [5, 3, 8, 1]\nnums.sort()\nprint(nums, nums.index(8))",
    "print(\"banana\".count(\"a\"), \"banana\".find(\"na\"), \"banana\".index(\"ana\"))",
    // set methods (accept iterables) + subset/superset
    "a = {1, 2, 3}\nb = {2, 3, 4}\nprint(sorted(a.union(b)), sorted(a.intersection(b)))\nprint(sorted(a.difference(b)), sorted(a.symmetric_difference(b)))",
    "print({1, 2, 3}.issubset({1, 2, 3, 4}), {1, 2, 3}.issuperset({1, 2}), {1, 2}.issubset({1, 2, 3}))\nprint(sorted({1, 2}.union([3, 4, 2])))",
    // dict methods
    "d = {\"a\": 1}\nd.update({\"b\": 2, \"a\": 10})\nprint(d)\nd.setdefault(\"c\", 3)\nd.setdefault(\"a\", 99)\nprint(d, d.setdefault(\"a\"))\nd.clear()\nprint(d, len(d))",
    // str.format(): auto/indexed fields, specs, literal braces
    "print(\"{} + {} = {}\".format(2, 3, 5))\nprint(\"{0} {1} {0}\".format(\"a\", \"b\"))",
    "print(\"{:.2f}\".format(3.14159), \"[{:>5}]\".format(42))\nprint(\"{{x}} {} {}\".format(7, 8))",
    "print(\"name={}, score={:.1f}\".format(\"Sam\", 9.5))\nprint(\"{} items\".format(len([1, 2, 3])))",
    // f-string format specs: precision, width, alignment, zero-pad
    "print(f\"{3.14159:.2f}\", f\"{3.14159:.4f}\")\nprint(f\"pi is about {3.14159:.3f}\")",
    "print(f\"[{42:5}]\", f\"[{42:<5}]\", f\"[{42:^5}]\", f\"[{7:03}]\")",
    "print(f\"[{'hi':>6}]\", f\"[{'hi':<6}]\", f\"[{'hi':^6}]\")",
    "n = 5\nprint(f\"{n} squared is {n * n:d}\")\nprint(f\"{255:d} {0:03d}\")",
    "print(format(7, \"03\"), format(3.5, \".1f\"), format(\"ab\", \">5\"))",
    // str() / repr() of collections (no floats inside — str(float) unsupported)
    "print(str([1, 2, 3]), str((1, 2)), str((9,)))\nprint(str({\"a\": 1, \"b\": 2}))",
    "print(str([1, \"two\", True, None]), str([[1, 2], [3]]))",
    "print(\"nums: \" + str([1, 2, 3]))\nprint(f\"list is {[1, 2, 3]} and dict {{'k': 1}}\")",
    "d = {\"x\": [1, 2], \"y\": 3}\nprint(str(d))\nprint(repr(\"hi\"), repr([1, \"a\"]))",
    "print(str(sorted(set([3, 1, 2, 1]))))",
];

fn find_python() -> Option<&'static str> {
    for candidate in ["python", "python3"] {
        let ok = std::process::Command::new(candidate)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(candidate);
        }
    }
    None
}

#[test]
fn differential_against_cpython() {
    let Some(python) = find_python() else {
        eprintln!("skipping: no python on PATH");
        return;
    };
    for src in DIFFERENTIAL_CORPUS {
        let out = std::process::Command::new(python)
            .args(["-c", src])
            .output()
            .expect("run python");
        assert!(
            out.status.success(),
            "CPython rejected corpus program:\n{src}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected = String::from_utf8(out.stdout)
            .expect("python output is UTF-8")
            .replace("\r\n", "\n");
        assert_eq!(run(src), expected, "differs from CPython for:\n{src}");
    }
}

/// `(program, stdin)` pairs exercising `input()` / `int(input())`.
const STDIN_CORPUS: &[(&str, &str)] = &[
    ("print(\"Hello, \" + input() + \"!\")", "World\n"),
    ("n = int(input())\nprint(n * n)", "9\n"),
    ("print(input()[::-1])", "stressed\n"),
    (
        "total = 0\nfor i in range(int(input())):\n    total += int(input())\nprint(total)",
        "4\n1\n2\n3\n4\n",
    ),
    (
        "names = [input() for i in range(int(input()))]\nprint(sorted(names))",
        "3\ncharlie\nalice\nbob\n",
    ),
    ("print(int(input()) + int(input()))", "40\n2\n"),
    // the classic "two ints on one line", now possible via split()
    ("a, b = input().split()\nprint(int(a) + int(b))", "20 22\n"),
    (
        "print(sum([int(x) for x in input().split()]))",
        "5 10 15 20\n",
    ),
];

#[test]
fn differential_stdin_against_cpython() {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let Some(python) = find_python() else {
        eprintln!("skipping: no python on PATH");
        return;
    };
    for (src, stdin) in STDIN_CORPUS {
        let mut child = Command::new(python)
            .args(["-c", src])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn python");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        let out = child.wait_with_output().expect("run python");
        assert!(
            out.status.success(),
            "CPython rejected:\n{src}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected = String::from_utf8(out.stdout)
            .expect("python output is UTF-8")
            .replace("\r\n", "\n");
        let (got, result) = execute_io(src, stdin);
        assert_eq!(result.expect("trapped"), 0);
        assert_eq!(got, expected, "differs from CPython for:\n{src}");
    }
}

#[test]
fn reversed_iterates_and_prints_in_reverse() {
    assert_output("for x in reversed([1, 2, 3]):\n    print(x)", "3\n2\n1\n");
    assert_output("for c in reversed(\"abc\"):\n    print(c)", "c\nb\na\n");
    assert_output("print(reversed([1, 2, 3]))", "[3, 2, 1]\n");
}

#[test]
fn sequence_repetition_str_and_list() {
    assert_output("print(\"ab\" * 3)", "ababab\n");
    assert_output("print(3 * \"ab\")", "ababab\n");
    assert_output("print(\"=\" * 5)", "=====\n");
    assert_output("print(\"x\" * 0)", "\n");
    assert_output("print([0] * 3)", "[0, 0, 0]\n");
    assert_output("print(2 * [1, 2])", "[1, 2, 1, 2]\n");
    assert_output("row = [\"_\"] * 3\nprint(row)", "['_', '_', '_']\n");
}

#[test]
fn list_tuple_dict_constructors() {
    assert_output("print(list(\"abc\"))", "['a', 'b', 'c']\n");
    assert_output("print(list(range(4)))", "[0, 1, 2, 3]\n");
    assert_output("print(list())", "[]\n");
    assert_output(
        "xs = [1, 2, 3]\nys = list(xs)\nys.append(4)\nprint(xs)\nprint(ys)",
        "[1, 2, 3]\n[1, 2, 3, 4]\n",
    );
    assert_output("print(tuple([1, 2, 3]))", "(1, 2, 3)\n");
    assert_output("print(tuple())", "()\n");
    assert_output("d = dict()\nd[\"a\"] = 1\nprint(d)", "{'a': 1}\n");
    assert_output("print(len(dict()))", "0\n");
    assert_output("print(sorted(list(\"cba\")))", "['a', 'b', 'c']\n");
}

#[test]
fn sorted_reverse_keyword() {
    assert_output("print(sorted([3, 1, 2]))", "[1, 2, 3]\n");
    assert_output("print(sorted([3, 1, 2], reverse=True))", "[3, 2, 1]\n");
    assert_output("print(sorted([3, 1, 2], reverse=False))", "[1, 2, 3]\n");
    assert_output(
        "print(sorted(\"cabd\", reverse=True))",
        "['d', 'c', 'b', 'a']\n",
    );
    assert_output(
        "flip = True\nprint(sorted([1, 3, 2], reverse=flip))",
        "[3, 2, 1]\n",
    );
}

#[test]
fn first_class_functions_monomorphic_case() {
    // A plain alias: calling through it is exactly calling the function.
    assert_output(
        "def double(x):\n    return x * 2\ng = double\nprint(g(7))\n",
        "14\n",
    );
    // A callback parameter: every call to `apply` passes the same concrete
    // function, so the call inside `apply` resolves to a direct call.
    assert_output(
        "def double(x):\n    return x * 2\ndef apply(f, x):\n    return f(x)\nprint(apply(double, 5))\n",
        "10\n",
    );
}

#[test]
fn sorted_key_decorate_sort_undecorate() {
    // A builtin key (the headline motivating example): sort by string length.
    assert_output(
        "words = ['kiwi', 'fig', 'banana', 'ox']\nprint(sorted(words, key=len))\n",
        "['ox', 'fig', 'kiwi', 'banana']\n",
    );
    // key= and reverse= together.
    assert_output(
        "words = ['kiwi', 'fig', 'banana', 'ox']\nprint(sorted(words, key=len, reverse=True))\n",
        "['banana', 'kiwi', 'fig', 'ox']\n",
    );
    // A user-defined key function.
    assert_output(
        "def neg(x):\n    return 0 - x\nnums = [3, 1, 4, 1, 5]\nprint(sorted(nums, key=neg))\n",
        "[5, 4, 3, 1, 1]\n",
    );
}

#[test]
fn non_ascii_text_survives_both_print_paths() {
    // The literal fast path (one write_str of the interned literal) and the
    // boxed-value path must both carry text beyond ASCII: é is two UTF-8
    // bytes, 🦀 is a surrogate pair in UTF-16. The fast path emitted
    // write_char per BYTE until 2026-08-17 — mojibake once the hosts started
    // decoding UTF-16 code units — and nothing pinned it.
    assert_output("print('café 🦀')", "café 🦀\n");
    assert_output(
        "s = 'café 🦀'\nprint(s)\nprint(s + '!')\nprint(len('é'))",
        "café 🦀\ncafé 🦀!\n1\n",
    );
}

/// Every host-module import (`robot_tilt`, ...) answering with the table's
/// stand-in, so these programs run here exactly as with nothing attached.
fn define_host_stand_ins(linker: &mut Linker<Io>, engine: &Engine) {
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

/// The probes of these groups (tests/common) in the Stepper, which must
/// print what the compiled programs do.
#[test]
fn control_flow_probes_match_in_the_stepper() {
    let mut ran = 0;
    for g in common::groups() {
        if ![
            "Leaving a with",
            "Augmented assignment works out its target once",
            "Loop variables",
            "Variables with no value yet",
            "Numbers with no answer",
            "Keys, and errors that name their class",
            "repr() and str() ask once",
            "sum() of floats",
        ]
        .contains(&g.title)
        {
            continue;
        }
        for p in g.probes {
            let (want, stops) = match common::probe(p.src) {
                common::Outcome::Value(v) => (v, false),
                common::Outcome::Trap(v) => (v, true),
                common::Outcome::CompileError(e) => panic!("{}: {e}", p.shown),
            };
            let mut vm = rust_p2w::Vm::new(p.src).expect("compiles");
            while vm.is_paused() {
                vm.step();
            }
            if stops {
                let rust_p2w::Status::Error { message, .. } = vm.status() else {
                    panic!("{}: should stop with an error", p.shown);
                };
                let last = want.trim_end().lines().last().expect("a message");
                // The Stepper names an unset variable, in CPython's words.
                let unset = last.starts_with("NameError")
                    && (message.contains("is not associated with a value")
                        || message.contains("is not defined"));
                // And it counts the arguments.
                let arity = last == "TypeError: method called with the wrong number of arguments"
                    && message.contains("but 0 were given");
                assert!(unset || arity || message == last, "{}: {message}", p.shown);
                let before = want.trim_end().strip_suffix(last).expect("ends in it");
                assert_eq!(vm.output().trim_end(), before.trim_end(), "{}", p.shown);
            } else {
                assert_eq!(*vm.status(), rust_p2w::Status::Finished, "{}", p.shown);
                assert_eq!(vm.output().trim_end(), want.trim_end(), "{}", p.shown);
            }
            ran += 1;
        }
    }
    assert_eq!(ran, 66);
}

/// The parser stores parts of `with` and `+=` under names no program can
/// write. A diagnostic must never show one to a student.
#[test]
fn diagnostics_never_show_the_parsers_own_names() {
    let src = "def at(n):\n    return n\ndef f():\n    xs = [1]\n    with open(\"a\") as g:\n        xs[at(0)] += at(1)\n        return xs\nprint(f())\n";
    let (_, lints) = rust_p2w::analyze(src);
    assert!(!lints.is_empty(), "the program should have some advice");
    for l in lints {
        assert!(!l.message.contains("`."), "{}", l.message);
    }
}

/// CPython's rule: EOFError only when nothing at all is left. A blank line is
/// `""`, and a last line without its newline still counts.
#[test]
fn input_with_nothing_left_is_an_eof_error() {
    assert_io("print(len(input()), input())", "\nend", "0 end\n");
    let src = "print(input())\nprint(input())";
    let common::Outcome::Trap(out) = common::probe("print(\"hi\")\nx = input()\nprint(x)") else {
        panic!("input() with no input should stop the program");
    };
    assert_eq!(out, "hi\n\nEOFError: EOF when reading a line");
    let mut vm = rust_p2w::Vm::new(src).expect("compiles");
    vm.set_stdin("only one");
    while vm.is_paused() {
        vm.step();
    }
    assert_eq!(vm.output(), "only one\n");
    assert!(
        matches!(vm.status(), rust_p2w::Status::Error { message, .. }
            if message == "EOFError: EOF when reading a line"),
        "{:?}",
        vm.status()
    );
}

/// `sum()` of floats gives CPython's last digit (3.12 on: what each step
/// loses to rounding is put back at the end), in the browser and in the step
/// debugger. `tools/native_run.sh` runs the same file natively.
#[test]
fn sum_of_floats_is_cpythons() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/native");
    let src = std::fs::read_to_string(dir.join("sum_of_floats.py")).expect("the program");
    let want = std::fs::read_to_string(dir.join("sum_of_floats.out"))
        .expect("CPython's output")
        .replace("\r\n", "\n");
    assert_eq!(run(&src), want, "browser");
    let mut vm = rust_p2w::Vm::new(&src).expect("compiles");
    while vm.is_paused() {
        vm.step();
    }
    assert!(
        matches!(vm.status(), rust_p2w::Status::Finished),
        "{:?}",
        vm.status()
    );
    assert_eq!(vm.output(), want, "step debugger");
}
