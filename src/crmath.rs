//! Correctly rounded math (a port of CORE-MATH; see src/crmath_core.rs and
//! NOTICE). The Stepper uses it directly; the native runtime and the
//! browser's generated math (tools/mathwat) include the same core file with
//! `libm::fma`, so all three surfaces give the same bits.

#![allow(dead_code)]

/// Exact fused multiply-add, as the ported algorithms require.
#[inline(always)]
fn fma(a: f64, b: f64, c: f64) -> f64 {
    a.mul_add(b, c)
}
/// IEEE square root, correctly rounded.
#[inline(always)]
fn sqrt(x: f64) -> f64 {
    x.sqrt()
}

include!("crmath_core.rs");
