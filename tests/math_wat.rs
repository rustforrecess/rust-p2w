//! The vendored libm WAT (src/math_wat.rs) against the libm crate itself.
//!
//! The whole point of extracting from libm — rather than adopting any of the
//! existing wasm math libraries — is that the browser module and the native
//! runtime compute from the SAME source and therefore agree to the last bit.
//! These tests hold that claim to `f64::to_bits` equality, not tolerance:
//! the float formatter is shortest-round-trip exact, so a one-ULP difference
//! between backends would print different digits and show up in the
//! differential harness as a phantom language divergence.

use wasmtime::{Engine, Instance, Module, Store, TypedFunc};

/// The correctly rounded functions (src/crmath_core.rs, ported from
/// CORE-MATH), the oracle for those the WAT now takes from there.
#[allow(dead_code)]
mod crmath {
    #[inline(always)]
    fn fma(a: f64, b: f64, c: f64) -> f64 {
        libm::fma(a, b, c)
    }
    /// IEEE square root, correctly rounded.
    #[inline(always)]
    fn sqrt(x: f64) -> f64 {
        libm::sqrt(x)
    }
    include!("../src/crmath_core.rs");
}

fn instantiate() -> (Store<()>, Instance) {
    // Compose exactly what the emitter will append, plus exports so the test
    // can reach the entry points.
    let wat = format!(
        "(module\n{}\n{}\n{}\n{}\n\
         (export \"pow\" (func $mw_m_pow))\n\
         (export \"exp\" (func $mw_m_exp))\n\
         (export \"log\" (func $mw_m_log))\n\
         (export \"log2\" (func $mw_m_log2))\n\
         (export \"log10\" (func $mw_m_log10))
         (export \"sin\" (func $mw_m_sin))
         (export \"cos\" (func $mw_m_cos))
         (export \"tan\" (func $mw_m_tan))
         (export \"asin\" (func $mw_m_asin))
         (export \"acos\" (func $mw_m_acos))
         (export \"atan\" (func $mw_m_atan))
         (export \"atan2\" (func $mw_m_atan2))
         (export \"tanh\" (func $mw_m_tanh))
         (export \"hypot\" (func $mw_m_hypot)))",
        rust_p2w::MATH_MEMORY,
        rust_p2w::MATH_GLOBALS,
        rust_p2w::MATH_FUNCS,
        rust_p2w::MATH_DATA,
    );
    let wasm = wat::parse_str(&wat).expect("vendored WAT is invalid");
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("module");
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[]).expect("instantiate");
    (store, instance)
}

/// Inputs that walk the interesting regions: exact cases, subnormal-adjacent,
/// huge, tiny, negative, the curriculum's own idioms (cube root, sigmoid
/// arguments, entropy probabilities).
#[allow(clippy::approx_constant)] // ln(2), e, pi as inputs: hard mantissas, not constants
const XS: &[f64] = &[
    1e-300,
    1e-10,
    0.001,
    0.1,
    0.5,
    0.6931471805599453,
    1.0,
    1.5,
    2.0,
    2.718281828459045,
    3.14159265358979,
    10.0,
    42.0,
    1e5,
    1e10,
    1e300,
];

#[test]
fn exp_log_log2_log10_are_bit_identical_to_their_sources() {
    let (mut store, instance) = instantiate();
    #[allow(clippy::type_complexity)] // (name, oracle) pairs — the shape is the point
    let cases: &[(&str, fn(f64) -> f64)] = &[
        ("exp", crmath::cr_exp),
        ("log", crmath::cr_log),
        ("log2", crmath::cr_log2),
        ("log10", crmath::cr_log10),
    ];
    for (name, oracle) in cases {
        let f: TypedFunc<f64, f64> = instance.get_typed_func(&mut store, name).unwrap();
        for &x in XS {
            let got = f.call(&mut store, x).unwrap();
            let want = oracle(x);
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "{name}({x:e}): wasm {got:e} != libm {want:e}"
            );
        }
        // Negative input: log family returns NaN, exp returns a real value.
        let got = f.call(&mut store, -2.5).unwrap();
        let want = oracle(-2.5);
        assert_eq!(got.is_nan(), want.is_nan(), "{name}(-2.5) NaN-ness");
        if !want.is_nan() {
            assert_eq!(got.to_bits(), want.to_bits(), "{name}(-2.5)");
        }
    }
}

#[test]
fn pow_is_bit_identical_to_its_source() {
    let (mut store, instance) = instantiate();
    let f: TypedFunc<(f64, f64), f64> = instance.get_typed_func(&mut store, "pow").unwrap();
    // The exponents students actually reach for, plus adversarial ones.
    let ys = [
        0.3333333333333333,
        0.5,
        1.5,
        2.0,
        -1.0,
        -0.5,
        10.0,
        100.0,
        0.0,
        2.5,
        -2.5,
        1e-3,
    ];
    for &x in XS {
        for &y in &ys {
            let got = f.call(&mut store, (x, y)).unwrap();
            let want = crmath::cr_pow(x, y);
            assert_eq!(
                got.to_bits(),
                want.to_bits(),
                "pow({x:e}, {y}): wasm {got:e} != crmath {want:e}"
            );
        }
    }
    // Sign/zero/inf edge cases pow defines specially.
    for (a, b) in [
        (-8.0, 3.0),
        (-8.0, 0.3333333333333333),
        (0.0, -1.0),
        (f64::INFINITY, -2.0),
        (-1.0, f64::INFINITY),
    ] {
        let got = f.call(&mut store, (a, b)).unwrap();
        let want = crmath::cr_pow(a, b);
        assert!(
            same(got, want),
            "pow({a}, {b}): wasm {got:e} != crmath {want:e}"
        );
    }
}

/// Angles a robot program meets (whole degrees in radians, quarter turns,
/// tiny and huge arguments that exercise argument reduction) plus the
/// [-1, 1] domain of asin/acos and values outside it (NaN on both sides).
#[allow(clippy::approx_constant)] // pi/2, pi, 2pi as inputs, not constants
const ANGLES: &[f64] = &[
    0.0,
    -0.0,
    1e-9,
    0.017453292519943295,
    0.5,
    0.7853981633974483,
    1.0,
    1.5707963267948966,
    2.0,
    3.141592653589793,
    -2.5,
    6.283185307179586,
    100.0,
    1e6,
    1e22,
    0.99,
    -1.0,
    1.5,
];

fn same(got: f64, want: f64) -> bool {
    got.to_bits() == want.to_bits() || (got.is_nan() && want.is_nan())
}

#[test]
fn trig_is_bit_identical_to_its_sources() {
    let (mut store, instance) = instantiate();
    #[allow(clippy::type_complexity)] // (name, oracle) pairs — the shape is the point
    let one: &[(&str, fn(f64) -> f64)] = &[
        ("sin", crmath::cr_sin),
        ("cos", crmath::cr_cos),
        ("tan", crmath::cr_tan),
        ("asin", crmath::cr_asin),
        ("acos", crmath::cr_acos),
        ("atan", crmath::cr_atan),
        ("tanh", crmath::cr_tanh),
    ];
    for (name, oracle) in one {
        let f: TypedFunc<f64, f64> = instance.get_typed_func(&mut store, name).unwrap();
        for &x in ANGLES.iter().chain(&[-7.5, f64::INFINITY]) {
            let (got, want) = (f.call(&mut store, x).unwrap(), oracle(x));
            assert!(
                same(got, want),
                "{name}({x:e}): wasm {got:e} != libm {want:e}"
            );
        }
    }
    #[allow(clippy::type_complexity)]
    let two: &[(&str, fn(f64, f64) -> f64)] =
        &[("atan2", crmath::cr_atan2), ("hypot", crmath::cr_hypot)];
    for (name, oracle) in two {
        let f: TypedFunc<(f64, f64), f64> = instance.get_typed_func(&mut store, name).unwrap();
        for &a in ANGLES {
            for &b in [3.0, -4.0, 0.0, -0.0, 1e-300, 1e300, 0.5].iter() {
                let (got, want) = (f.call(&mut store, (a, b)).unwrap(), oracle(a, b));
                assert!(
                    same(got, want),
                    "{name}({a:e}, {b:e}): wasm {got:e} != libm {want:e}"
                );
            }
        }
    }
}

/// The regeneration gate: if tools/mathwat's pinned libm and the dev-dep
/// oracle ever drift apart, every assertion above would be comparing two
/// different libms and could pass while the BACKENDS disagree. Pin them
/// together here so the drift is loud.
#[test]
fn the_three_libm_pins_agree() {
    let mathwat = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/mathwat/Cargo.toml"),
    )
    .unwrap();
    let runtime = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("runtime/Cargo.toml"),
    )
    .unwrap();
    let own = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"),
    )
    .unwrap();
    for (name, text) in [
        ("mathwat", &mathwat),
        ("runtime", &runtime),
        ("rust-p2w", &own),
    ] {
        assert!(
            text.contains("libm = \"=0.2.16\""),
            "{name}: libm pin drifted from =0.2.16 — regenerate math_wat.rs and \
             update all three manifests together"
        );
    }
}
