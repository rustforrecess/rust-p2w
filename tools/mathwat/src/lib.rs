//! Exactly the transcendentals the curriculum needs, exported flat so the
//! generator can lift them: pow for `**`, exp for sigmoid/softmax, log for
//! entropy and log-loss, log2/log10 for the same in other bases, and the trig
//! family for robots (heading and distance to x/y, the bearing to a target,
//! tilt from the accelerometer, latitude/longitude to metres). sqrt is NOT
//! here — `f64.sqrt` is a WASM instruction and codegen emits it directly;
//! neither are radians/degrees, which are one multiply.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

/// Correctly rounded functions ported from CORE-MATH (src/crmath_core.rs;
/// credited in NOTICE), the same source the native runtime and the Stepper
/// use. libm supplies only the exact fused multiply-add they need.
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
    include!("../../../src/crmath_core.rs");
}

#[unsafe(no_mangle)]
pub extern "C" fn m_pow(a: f64, b: f64) -> f64 {
    crmath::cr_pow(a, b)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_exp(x: f64) -> f64 {
    crmath::cr_exp(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_log(x: f64) -> f64 {
    crmath::cr_log(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_log2(x: f64) -> f64 {
    crmath::cr_log2(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_log10(x: f64) -> f64 {
    crmath::cr_log10(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_sin(x: f64) -> f64 {
    crmath::cr_sin(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_cos(x: f64) -> f64 {
    crmath::cr_cos(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_tan(x: f64) -> f64 {
    crmath::cr_tan(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_asin(x: f64) -> f64 {
    crmath::cr_asin(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_acos(x: f64) -> f64 {
    crmath::cr_acos(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_atan(x: f64) -> f64 {
    crmath::cr_atan(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_tanh(x: f64) -> f64 {
    crmath::cr_tanh(x)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_atan2(a: f64, b: f64) -> f64 {
    crmath::cr_atan2(a, b)
}
#[unsafe(no_mangle)]
pub extern "C" fn m_hypot(a: f64, b: f64) -> f64 {
    crmath::cr_hypot(a, b)
}
