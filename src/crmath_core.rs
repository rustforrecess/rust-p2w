// Correctly rounded elementary functions for binary64, ported to Rust from
// the CORE-MATH project (https://core-math.gitlabpages.inria.fr/).
//
// Every function here returns the correctly rounded result (round to
// nearest, ties to even): the binary64 value nearest the exact one. That
// answer is unique, so the browser build, the native build and the Stepper
// agree with each other and with any other correctly rounded library, on
// every input, by construction.
//
// Each port keeps CORE-MATH's algorithm, constants and tables unchanged.
// Constants keep CORE-MATH's hex-float spelling through `hf`, so a line here
// can be checked against the C. Each function carries its source file's
// copyright notice; the MIT license text is reproduced once below and in
// NOTICE. Differences from the C are limited to the language: no rounding
// modes but nearest, no errno, no floating-point exception flags.
//
// This file has no dependencies. The file that includes it must define
// `fn fma(a: f64, b: f64, c: f64) -> f64`, an exact fused multiply-add, and
// `fn sqrt(x: f64) -> f64`, IEEE square root: std's `mul_add` and `sqrt`
// (src/crmath.rs), or `libm::fma` and `libm::sqrt` (no_std builds).
//
// CORE-MATH license (MIT, https://spdx.org/licenses/MIT), as stated in each
// source file under its copyright line:
//
//   Permission is hereby granted, free of charge, to any person obtaining a
//   copy of this software and associated documentation files (the
//   "Software"), to deal in the Software without restriction, including
//   without limitation the rights to use, copy, modify, merge, publish,
//   distribute, sublicense, and/or sell copies of the Software, and to
//   permit persons to whom the Software is furnished to do so, subject to
//   the following conditions:
//
//   The above copyright notice and this permission notice shall be included
//   in all copies or substantial portions of the Software.
//
//   THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
//   OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
//   MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN
//   NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
//   DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
//   OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE
//   USE OR OTHER DEALINGS IN THE SOFTWARE.

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// A C hex-float literal (`"-0x1.62e42ffp-13"`) as the f64 it denotes,
/// evaluated at compile time. The literal must be exactly representable,
/// which CORE-MATH's always are; anything else fails to compile.
const fn hf(s: &str) -> f64 {
    let b = s.as_bytes();
    let mut i = 0;
    let neg = b[0] == b'-';
    if b[0] == b'-' || b[0] == b'+' {
        i = 1;
    }
    assert!(b[i] == b'0' && (b[i + 1] == b'x' || b[i + 1] == b'X'));
    i += 2;
    let mut mant: u64 = 0;
    let mut frac_digits: i32 = 0;
    let mut point = false;
    while b[i] != b'p' && b[i] != b'P' {
        let c = b[i];
        if c == b'.' {
            point = true;
        } else {
            let d = match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => panic!("bad hex digit"),
            };
            assert!(mant >> 60 == 0, "too many hex digits");
            mant = mant * 16 + d as u64;
            if point {
                frac_digits += 1;
            }
        }
        i += 1;
    }
    i += 1;
    let mut eneg = false;
    if b[i] == b'-' {
        eneg = true;
        i += 1;
    } else if b[i] == b'+' {
        i += 1;
    }
    let mut e: i32 = 0;
    while i < b.len() {
        e = e * 10 + (b[i] - b'0') as i32;
        i += 1;
    }
    if eneg {
        e = -e;
    }
    let sign: u64 = if neg { 1 << 63 } else { 0 };
    if mant == 0 {
        return f64::from_bits(sign);
    }
    // value = mant * 2^exp2; bring mant to [2^52, 2^53).
    let mut exp2 = e - 4 * frac_digits;
    let shift = 11 - mant.leading_zeros() as i32;
    if shift > 0 {
        assert!(mant & ((1u64 << shift) - 1) == 0, "not exactly representable");
        mant >>= shift;
    } else {
        mant <<= -shift;
    }
    exp2 += shift;
    let big_e = exp2 + 52;
    let bits = if big_e >= -1022 {
        assert!(big_e <= 1023, "overflow");
        (((big_e + 1023) as u64) << 52) | (mant & ((1u64 << 52) - 1))
    } else {
        let sh = -1022 - big_e;
        assert!(sh <= 52 && mant & ((1u64 << sh) - 1) == 0, "not representable");
        mant >> sh
    };
    f64::from_bits(sign | bits)
}

/// `hf!("0x1.8p-4")`: the literal as a constant, always evaluated at
/// compile time (a bare `hf(...)` call in an expression may run at run time).
macro_rules! hf {
    ($s:literal) => {{
        const V: f64 = hf($s);
        V
    }};
}

/// Round to the nearest integer, ties to even, for |x| < 2^51: adding and
/// subtracting 1.5 * 2^52 makes the hardware's round-to-nearest do it.
#[inline(always)]
fn roundeven_finite(x: f64) -> f64 {
    const M: f64 = hf!("0x1.8p+52");
    (x + M) - M
}

#[inline(always)]
fn fasttwosum(x: f64, y: f64) -> (f64, f64) {
    let s = x + y;
    let z = s - x;
    (s, y - z)
}

// ---------------------------------------------------------------------------
// exp
//
// From src/binary64/exp/exp.c:
//   Correctly rounded exponential function for binary64 values.
//   Copyright (c) 2022-2026 Alexei Sibidanov <sibid@uvic.ca>.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

#[inline(always)]
fn exp_fastsum(xh: f64, xl: f64, yh: f64, yl: f64) -> (f64, f64) {
    let (sh, sl) = fasttwosum(xh, yh);
    (sh, (xl + yl) + sl)
}

#[inline(always)]
fn exp_muldd(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let ahhh = ch * xh;
    (ahhh, (ch * xl + cl * xh) + fma(ch, xh, -ahhh))
}

/// Algorithm 4 of Jeannerod, Joldes, Louvet and Muller, "Extended-Precision
/// FMA under Parameterized Double-Word Overlap" (Arith 2026), with CORE-MATH's
/// change: the last two fma replaced by a multiply and an add.
#[inline(always)]
fn exp_fast_fma_dw(ah: f64, al: f64, bh: f64, bl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let dh = fma(ah, bh, ch);
    let t = ch - dh;
    let e = fma(ah, bh, t);
    let f = e + cl;
    let g = ah * bl + f;
    (dh, al * bh + g)
}

fn exp_opolydd(xh: f64, xl: f64, c: &[[f64; 2]]) -> (f64, f64) {
    let mut i = c.len() - 1;
    let mut ch = c[i][0];
    let mut cl = c[i][1];
    while i > 0 {
        i -= 1;
        let (h, l) = exp_fast_fma_dw(xh, xl, ch, cl, c[i][0], c[i][1]);
        ch = h;
        cl = l;
    }
    (ch, cl)
}

#[inline(always)]
fn exp_as_ldexp(x: f64, i: i64) -> f64 {
    f64::from_bits(x.to_bits().wrapping_add((i as u64) << 52))
}

/// Set the exponent field to 0 (the subnormal range).
#[inline(always)]
fn exp_as_todenormal(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & (!0u64 >> 12))
}

/// Inputs where the accurate path alone does not give the correctly rounded
/// value, with the answer as a double-double (before scaling by 2^ie).
fn exp_database(x: f64, f: f64) -> f64 {
    let mut a = 0;
    let mut b = EXP_DB.len();
    while a + 1 < b {
        let m = (a + b) / 2;
        if x < EXP_DB[m][0] {
            b = m;
        } else {
            a = m;
        }
    }
    if x == EXP_DB[a][0] {
        return EXP_DB[a][1] + EXP_DB[a][2];
    }
    f
}

const EXP_S: f64 = hf!("0x1.71547652b82fep+12");
const EXP_L2H: f64 = hf!("0x1.62e42ffp-13");
const EXP_L2L: f64 = hf!("0x1.718432a1b0e26p-47");

/// The accurate path; |x| > 2^-54 (smaller x is handled in `cr_exp`).
#[cold]
fn exp_accurate(x: f64) -> f64 {
    // Q = ch[0]*x + ... + ch[6]*x^7 approximates exp(x)-1 for |x| < 2^-13.528
    const CH: [[f64; 2]; 7] = [
        [hf!("0x1p+0"), 0.0],
        [hf!("0x1p-1"), hf!("0x1.712f72ecec2cfp-99")],
        [hf!("0x1.5555555555555p-3"), hf!("0x1.5555555554d07p-57")],
        [hf!("0x1.5555555555555p-5"), hf!("0x1.55194d28275dap-59")],
        [hf!("0x1.1111111111111p-7"), hf!("0x1.12faa0e1c0f7bp-63")],
        [hf!("0x1.6c16c16da6973p-10"), hf!("-0x1.4ba45ab25d2a3p-64")],
        [hf!("0x1.a01a019eb7f31p-13"), hf!("-0x1.9091d845ecd36p-67")],
    ];
    const L2LL: f64 = hf!("0x1.9ff0342542fc3p-102");
    let ixu = x.to_bits();
    let t = roundeven_finite(x * EXP_S);
    let jt = t as i64;
    let i0 = ((jt >> 6) & 0x3f) as usize;
    let i1 = (jt & 0x3f) as usize;
    let ie = jt >> 12;
    let (t0h, t0l) = (EXP_T0[i0][1], EXP_T0[i0][0]);
    let (t1h, t1l) = (EXP_T1[i1][1], EXP_T1[i1][0]);
    let (th, tl) = exp_muldd(t0h, t0l, t1h, t1l);

    // Cody-Waite reduction: |t| < 2^23 and l2h fits in 29 bits, so l2h*t
    // is exact.
    let dx = x - EXP_L2H * t;
    let dxl = EXP_L2L * t;
    let dxll = L2LL * t + fma(EXP_L2L, t, -dxl);
    let (dxh, dxl) = fasttwosum(dx, dxl);
    let dxl = dxl + dxll;
    let (fh, fl) = exp_opolydd(dxh, dxl, &CH);
    let (fh, fl) = exp_muldd(dxh, dxl, fh, fl);
    let (fh, fl) = exp_muldd(fh, fl, th, tl);
    let (mut fh, mut fl) = exp_fastsum(th, tl, fh, fl);
    if ixu > 0xc086232bdd7abcd2 {
        // x < -0x1.6232bdd7abcd2p+9
        let ixf = f64::from_bits(((1 - ie) as u64) << 52);
        let (h, e) = fasttwosum(ixf, fh);
        fl += e;
        fh = exp_as_todenormal(h + fl);
    } else {
        let (h, l) = fasttwosum(fh, fl);
        fh = h;
        let d = l.to_bits().wrapping_add(4) & (!0u64 >> 12);
        if d <= 4 {
            fh = exp_database(x, fh);
        }
        fh = exp_as_ldexp(fh, ie);
    }
    fh
}

/// e^x, correctly rounded.
pub fn cr_exp(x: f64) -> f64 {
    let ixu = x.to_bits();
    let aix = ixu & (!0u64 >> 1);
    // exp(x) rounds to 1 for |x| <= 2^-54
    if aix <= 0x3c90000000000000 {
        return 1.0 + x;
    }
    if aix >= 0x40862e42fefa39f0 {
        // |x| >= 0x1.62e42fefa39fp+9
        if aix > 0x7ff0000000000000 {
            return x + x; // nan
        }
        if aix == 0x7ff0000000000000 {
            return if ixu >> 63 != 0 { 0.0 } else { x };
        }
        if ixu >> 63 == 0 {
            return f64::INFINITY; // overflow
        }
        if aix >= 0x40874910d52d3052 {
            return 0.0; // x <= -0x1.74910d52d3052p+9: underflows to 0
        }
    }
    let t = roundeven_finite(x * EXP_S);
    let jt = t as i64;
    let i0 = ((jt >> 6) & 0x3f) as usize;
    let i1 = (jt & 0x3f) as usize;
    let ie = jt >> 12;
    let (t0h, t0l) = (EXP_T0[i0][1], EXP_T0[i0][0]);
    let (t1h, t1l) = (EXP_T1[i1][1], EXP_T1[i1][0]);
    let (th, tl) = exp_muldd(t0h, t0l, t1h, t1l);
    let dx = (x - EXP_L2H * t) + EXP_L2L * t;
    let dx2 = dx * dx;
    // 1 + x*(c0 + c1*x + c2*x^2 + c3*x^3): degree-4 approximation of exp on
    // [-log(2)/2^13, log(2)/2^13], absolute error below 2^-76.173 (Sollya).
    const CH: [f64; 4] = [
        hf!("0x1p+0"),
        hf!("0x1p-1"),
        hf!("0x1.55555557e54ffp-3"),
        hf!("0x1.55555553a12f4p-5"),
    ];
    let p = (CH[0] + dx * CH[1]) + dx2 * (CH[2] + dx * CH[3]);
    let mut fh = th;
    let tx = th * dx;
    let mut fl = tl + tx * p;
    const EPS: f64 = hf!("0x1.27p-62");
    if ixu > 0xc086232bdd7abcd2 {
        // subnormal result: x < -0x1.6232bdd7abcd2p+9
        let ixf = f64::from_bits(((1 - ie) as u64) << 52);
        let (h, e) = fasttwosum(ixf, fh);
        fh = h;
        fl += e;
        let ub = fh + (fl + EPS);
        let lb = fh + (fl - EPS);
        if ub != lb {
            return exp_accurate(x);
        }
        fh = exp_as_todenormal(lb);
    } else {
        let ub = fh + (fl + EPS);
        let lb = fh + (fl - EPS);
        if ub != lb {
            return exp_accurate(x);
        }
        fh = exp_as_ldexp(lb, ie);
    }
    fh
}

// exp's tables, from exp.c. EXP_T0[i] approximates 2^(i/2^6) and EXP_T1[i]
// 2^(i/2^12) as double-doubles {low, high}, some adjusted by CORE-MATH to
// minimise exceptional cases (optimize() in exp.sage).
const EXP_DB: [[f64; 3]; 21] = [
    [hf!("-0x1.8f80e06f3a04cp+4"), hf!("0x1.f80aafa92b498p+0"), hf!("-0x1.191595b7e88edp-106")],
    [hf!("-0x1.daf3afee51991p+2"), hf!("0x1.39c6240f78d7p+0"), hf!("-0x1.2b74a3833bf1p-105")],
    [hf!("-0x1.07e05e6e03b83p-2"), hf!("0x1.8bb0d03b36f1cp+0"), hf!("0x1.ffffffffffffep-54")],
    [hf!("-0x1.daf693d64fadap-4"), hf!("0x1.c7f14af0a08ebp+0"), hf!("-0x1.2aa7e4ef70195p-108")],
    [hf!("-0x1.a8f783d749a8fp-4"), hf!("0x1.cd8abd4de5c33p+0"), hf!("0x1.fffffffffffffp-54")],
    [hf!("-0x1.40a990279c2cp-6"), hf!("0x1.f613a44b93cdcp+0"), hf!("0x1.ffffffffffffdp-54")],
    [hf!("-0x1.a2fefefd580dfp-13"), hf!("0x1.ffe5d0bb7eabfp+0"), hf!("0x1.81905a57d6a44p-111")],
    [hf!("-0x1.664716b68a409p-14"), hf!("0x1.fff4cde6a0bfbp+0"), hf!("-0x1.fffffffffffffp-54")],
    [hf!("-0x1.0401ae48409b5p-28"), hf!("0x1.ffffffdf7fca3p-1"), hf!("0x1.fffffffffffffp-55")],
    [hf!("-0x1.ff171507f8ba5p-30"), hf!("0x1.fffffff007475p-1"), hf!("0x1.fffffffffffffp-55")],
    [hf!("-0x1.85e60704a3a9cp-30"), hf!("0x1.fffffff3d0cfdp-1"), hf!("-0x1.fffffffffffffp-55")],
    [hf!("-0x1.4bd46601ae1efp-31"), hf!("0x1.fffffffad0ae7p-1"), hf!("-0x1.fffffffffffffp-55")],
    [hf!("0x1p-53"), hf!("0x1.0000000000001p+0"), hf!("-0x1.fffffffffffffp-54")],
    [hf!("0x1.ffff7fffe0001p-36"), hf!("0x1.000000001ffffp+0"), hf!("0x1.fffffffffffffp-54")],
    [hf!("0x1.8cd99fffb319cp-34"), hf!("0x1.0000000063367p+0"), hf!("-0x1.fffffffffffffp-54")],
    [hf!("0x1.413f33fe6ce07p-31"), hf!("0x1.00000002827e7p+0"), hf!("-0x1.fffffffffffffp-54")],
    [hf!("0x1.f8e165f8388f7p-30"), hf!("0x1.00000007e3859p+0"), hf!("0x1.fffffffffffffp-54")],
    [hf!("0x1.282aae3169ee7p-20"), hf!("0x1.00001282ab8e7p+0"), hf!("-0x1.fffffffffffffp-54")],
    [hf!("0x1.e5ba92aa9b1efp-20"), hf!("0x1.00001e5baaf77p+0"), hf!("0x1.ffffffffffffep-54")],
    [hf!("0x1.6a4d1af9cc989p-8"), hf!("0x1.016b4df3299d7p+0"), hf!("0x1.ffffffffffffep-54")],
    [hf!("0x1.aca7ae8da5a7bp+0"), hf!("0x1.557d4acd7e557p+0"), hf!("-0x1.fffffffffffffp-54")],
];

const EXP_T0: [[f64; 2]; 64] = [
    [hf!("0x0p+0"), hf!("0x1p+0")],
    [hf!("-0x1.19083535b085cp-56"), hf!("0x1.02c9a3e778061p+0")],
    [hf!("0x1.d73e2a475b466p-55"), hf!("0x1.059b0d3158574p+0")],
    [hf!("0x1.186be4bb284fdp-57"), hf!("0x1.0874518759bc8p+0")],
    [hf!("0x1.8a62e4adc610bp-54"), hf!("0x1.0b5586cf9890fp+0")],
    [hf!("0x1.03a1727c57b55p-59"), hf!("0x1.0e3ec32d3d1a2p+0")],
    [hf!("-0x1.6c51039449b3ap-54"), hf!("0x1.11301d0125b51p+0")],
    [hf!("-0x1.32fbf9af1369ep-54"), hf!("0x1.1429aaea92dep+0")],
    [hf!("-0x1.19041b9d78a76p-55"), hf!("0x1.172b83c7d517bp+0")],
    [hf!("0x1.e5b4c7b4968e4p-55"), hf!("0x1.1a35beb6fcb75p+0")],
    [hf!("0x1.e016e00a2643cp-54"), hf!("0x1.1d4873168b9aap+0")],
    [hf!("0x1.dc775814a8496p-55"), hf!("0x1.2063b88628cd6p+0")],
    [hf!("0x1.9b07eb6c70572p-54"), hf!("0x1.2387a6e756238p+0")],
    [hf!("0x1.2bd339940e9dap-55"), hf!("0x1.26b4565e27cddp+0")],
    [hf!("0x1.612e8afad1255p-55"), hf!("0x1.29e9df51fdee1p+0")],
    [hf!("0x1.0024754db41d4p-54"), hf!("0x1.2d285a6e4030bp+0")],
    [hf!("0x1.6f46ad23182e4p-55"), hf!("0x1.306fe0a31b715p+0")],
    [hf!("0x1.32721843659a6p-54"), hf!("0x1.33c08b26416ffp+0")],
    [hf!("-0x1.63aeabf42eaep-54"), hf!("0x1.371a7373aa9cbp+0")],
    [hf!("-0x1.5e436d661f5dbp-56"), hf!("0x1.3a7db34e59ff7p+0")],
    [hf!("0x1.ada0911f09ebap-55"), hf!("0x1.3dea64c123422p+0")],
    [hf!("-0x1.ef3691c309278p-58"), hf!("0x1.4160a21f72e2ap+0")],
    [hf!("0x1.89b7a04ef80dp-59"), hf!("0x1.44e086061892dp+0")],
    [hf!("0x1.3c1a3b69062fp-56"), hf!("0x1.486a2b5c13cdp+0")],
    [hf!("0x1.d4397afec42e2p-56"), hf!("0x1.4bfdad5362a27p+0")],
    [hf!("-0x1.4b309d25957e3p-54"), hf!("0x1.4f9b2769d2ca7p+0")],
    [hf!("-0x1.07abe1db13cabp-55"), hf!("0x1.5342b569d4f82p+0")],
    [hf!("0x1.9bb2c011d93acp-54"), hf!("0x1.56f4736b527dap+0")],
    [hf!("0x1.6324c054647acp-54"), hf!("0x1.5ab07dd485429p+0")],
    [hf!("0x1.ba6f93080e65ep-54"), hf!("0x1.5e76f15ad2148p+0")],
    [hf!("-0x1.383c17e40b497p-54"), hf!("0x1.6247eb03a5585p+0")],
    [hf!("-0x1.bb60987591c34p-54"), hf!("0x1.6623882552225p+0")],
    [hf!("-0x1.bdd3413b26456p-54"), hf!("0x1.6a09e667f3bcdp+0")],
    [hf!("-0x1.bbe3a683c88aap-57"), hf!("0x1.6dfb23c651a2fp+0")],
    [hf!("-0x1.16e4786887a9ap-55"), hf!("0x1.71f75e8ec5f74p+0")],
    [hf!("-0x1.0245957316dd4p-54"), hf!("0x1.75feb564267c9p+0")],
    [hf!("-0x1.41577ee04993p-55"), hf!("0x1.7a11473eb0187p+0")],
    [hf!("0x1.05d02ba15797ep-56"), hf!("0x1.7e2f336cf4e62p+0")],
    [hf!("-0x1.d4c1dd41532d8p-54"), hf!("0x1.82589994cce13p+0")],
    [hf!("-0x1.fc6f89bd4f6bap-54"), hf!("0x1.868d99b4492edp+0")],
    [hf!("0x1.6e9f156864b29p-54"), hf!("0x1.8ace5422aa0dbp+0")],
    [hf!("0x1.5cc13a2e3976fp-55"), hf!("0x1.8f1ae99157736p+0")],
    [hf!("-0x1.75fc781b57ebcp-57"), hf!("0x1.93737b0cdc5e5p+0")],
    [hf!("-0x1.d185b7c1b85dp-54"), hf!("0x1.97d829fde4e5p+0")],
    [hf!("0x1.c7c46b071f2bep-56"), hf!("0x1.9c49182a3f09p+0")],
    [hf!("-0x1.359495d1cd532p-54"), hf!("0x1.a0c667b5de565p+0")],
    [hf!("-0x1.d2f6edb8d41e3p-54"), hf!("0x1.a5503b23e255dp+0")],
    [hf!("0x1.0fac90ef7fd32p-54"), hf!("0x1.a9e6b5579fdbfp+0")],
    [hf!("0x1.7a1cd345dcc82p-54"), hf!("0x1.ae89f995ad3adp+0")],
    [hf!("-0x1.2805e3084d708p-57"), hf!("0x1.b33a2b84f15fbp+0")],
    [hf!("-0x1.5584f7e54ac3bp-56"), hf!("0x1.b7f76f2fb5e47p+0")],
    [hf!("0x1.23dd07a2d9e84p-55"), hf!("0x1.bcc1e904bc1d2p+0")],
    [hf!("0x1.11065895048dep-55"), hf!("0x1.c199bdd85529cp+0")],
    [hf!("0x1.2884dff483cadp-54"), hf!("0x1.c67f12e57d14bp+0")],
    [hf!("0x1.503cbd1e949d9p-56"), hf!("0x1.cb720dcef9069p+0")],
    [hf!("-0x1.cbc3743797a9cp-54"), hf!("0x1.d072d4a07897cp+0")],
    [hf!("0x1.2ed02d75b3706p-55"), hf!("0x1.d5818dcfba487p+0")],
    [hf!("0x1.c2300696db533p-54"), hf!("0x1.da9e603db3285p+0")],
    [hf!("-0x1.1a5cd4f184b5cp-54"), hf!("0x1.dfc97337b9b5fp+0")],
    [hf!("0x1.39e8980a9cc9p-55"), hf!("0x1.e502ee78b3ff6p+0")],
    [hf!("-0x1.e9c23179c2894p-54"), hf!("0x1.ea4afa2a490dap+0")],
    [hf!("0x1.dc7f486a4b6b1p-54"), hf!("0x1.efa1bee615a27p+0")],
    [hf!("0x1.9d3e12dd8a18dp-54"), hf!("0x1.f50765b6e454p+0")],
    [hf!("0x1.74853f3a5931fp-55"), hf!("0x1.fa7c1819e90d8p+0")],
];

const EXP_T1: [[f64; 2]; 64] = [
    [hf!("0x0p+0"), hf!("0x1p+0")],
    [hf!("0x1.ae8e38c59c72cp-54"), hf!("0x1.000b175effdc7p+0")],
    [hf!("-0x1.7b5d0d58ea8f4p-58"), hf!("0x1.00162f3904052p+0")],
    [hf!("0x1.4115cb6b16a8dp-54"), hf!("0x1.0021478e11ce6p+0")],
    [hf!("-0x1.d7c96f201bb2ep-55"), hf!("0x1.002c605e2e8cfp+0")],
    [hf!("0x1.84711d4c35eap-54"), hf!("0x1.003779a95f959p+0")],
    [hf!("-0x1.0484245243778p-55"), hf!("0x1.0042936faa3d8p+0")],
    [hf!("-0x1.4b237da2025fap-54"), hf!("0x1.004dadb113dap+0")],
    [hf!("-0x1.5e00e62d6b30ep-56"), hf!("0x1.0058c86da1c0ap+0")],
    [hf!("0x1.a1d6cedbb948p-54"), hf!("0x1.0063e3a559473p+0")],
    [hf!("-0x1.4acf197a00141p-54"), hf!("0x1.006eff583fc3dp+0")],
    [hf!("-0x1.eaf2ea42391a6p-57"), hf!("0x1.007a1b865a8cap+0")],
    [hf!("0x1.da93f90835f7ap-56"), hf!("0x1.0085382faef83p+0")],
    [hf!("-0x1.6a79084ab0937p-55"), hf!("0x1.00905554425d4p+0")],
    [hf!("0x1.86364f8fbe8f8p-54"), hf!("0x1.009b72f41a12bp+0")],
    [hf!("-0x1.82e8e14e3110bp-55"), hf!("0x1.00a6910f3b6fdp+0")],
    [hf!("-0x1.4f6b2a7609f72p-55"), hf!("0x1.00b1afa5abcbfp+0")],
    [hf!("-0x1.e1a258ea8f71ap-56"), hf!("0x1.00bcceb7707ecp+0")],
    [hf!("0x1.4362ca5bc26f2p-56"), hf!("0x1.00c7ee448ee02p+0")],
    [hf!("0x1.095a56c919d02p-54"), hf!("0x1.00d30e4d0c483p+0")],
    [hf!("-0x1.406ac4e81a646p-57"), hf!("0x1.00de2ed0ee0f5p+0")],
    [hf!("0x1.b5a6902767e08p-54"), hf!("0x1.00e94fd0398ep+0")],
    [hf!("-0x1.91b206085932p-54"), hf!("0x1.00f4714af41d3p+0")],
    [hf!("0x1.427068ab22306p-55"), hf!("0x1.00ff93412315cp+0")],
    [hf!("0x1.c1d0660524e08p-54"), hf!("0x1.010ab5b2cbd11p+0")],
    [hf!("-0x1.e7bdfb3204be8p-54"), hf!("0x1.0115d89ff3a8bp+0")],
    [hf!("0x1.843aa8b9cbbc6p-55"), hf!("0x1.0120fc089ff63p+0")],
    [hf!("-0x1.34104ee7edae8p-56"), hf!("0x1.012c1fecd613bp+0")],
    [hf!("-0x1.2b6aeb6176892p-56"), hf!("0x1.0137444c9b5b5p+0")],
    [hf!("0x1.a8cd33b8a1bb3p-56"), hf!("0x1.01426927f5278p+0")],
    [hf!("0x1.2edc08e5da99ap-56"), hf!("0x1.014d8e7ee8d2fp+0")],
    [hf!("0x1.57ba2dc7e0c72p-55"), hf!("0x1.0158b4517bb88p+0")],
    [hf!("0x1.b61299ab8cdb8p-54"), hf!("0x1.0163da9fb3335p+0")],
    [hf!("-0x1.90565902c5f43p-54"), hf!("0x1.016f0169949edp+0")],
    [hf!("0x1.70fc41c5c2d54p-55"), hf!("0x1.017a28af25567p+0")],
    [hf!("0x1.4b9a6e145d76cp-54"), hf!("0x1.018550706ab62p+0")],
    [hf!("-0x1.008eff5142bfap-56"), hf!("0x1.019078ad6a19fp+0")],
    [hf!("-0x1.77669f033c7dep-54"), hf!("0x1.019ba16628de2p+0")],
    [hf!("-0x1.09bb78eeead0ap-54"), hf!("0x1.01a6ca9aac5f3p+0")],
    [hf!("0x1.371231477ece4p-54"), hf!("0x1.01b1f44af9f9ep+0")],
    [hf!("0x1.5e7626621eb5ap-56"), hf!("0x1.01bd1e77170b4p+0")],
    [hf!("-0x1.bc72b100828a4p-54"), hf!("0x1.01c8491f08f08p+0")],
    [hf!("-0x1.ce39cbbab8bbep-57"), hf!("0x1.01d37442d507p+0")],
    [hf!("0x1.16996709da2e5p-55"), hf!("0x1.01de9fe280ac8p+0")],
    [hf!("-0x1.c11f5239bf536p-55"), hf!("0x1.01e9cbfe113efp+0")],
    [hf!("0x1.e1d4eb5edc6b4p-55"), hf!("0x1.01f4f8958c1c6p+0")],
    [hf!("-0x1.afb99946ee3fp-54"), hf!("0x1.020025a8f6a35p+0")],
    [hf!("-0x1.8f06d8a148a32p-54"), hf!("0x1.020b533856324p+0")],
    [hf!("-0x1.2bf310fc54eb8p-55"), hf!("0x1.02168143b0281p+0")],
    [hf!("-0x1.c95a035eb4177p-54"), hf!("0x1.0221afcb09e3ep+0")],
    [hf!("-0x1.491793e46834cp-54"), hf!("0x1.022cdece68c4fp+0")],
    [hf!("-0x1.3e8d0d9c4908fp-56"), hf!("0x1.02380e4dd22adp+0")],
    [hf!("-0x1.314aa16278aa4p-54"), hf!("0x1.02433e494b755p+0")],
    [hf!("0x1.48daf888e965p-55"), hf!("0x1.024e6ec0da046p+0")],
    [hf!("0x1.56dc8046821f4p-55"), hf!("0x1.02599fb483385p+0")],
    [hf!("0x1.45b42356b9d46p-54"), hf!("0x1.0264d1244c719p+0")],
    [hf!("-0x1.082ef51b61d7ep-56"), hf!("0x1.027003103b10ep+0")],
    [hf!("0x1.2106ed0920a32p-56"), hf!("0x1.027b357854772p+0")],
    [hf!("-0x1.fd4cf26ea5d11p-54"), hf!("0x1.0286685c9e059p+0")],
    [hf!("-0x1.09f8775e78085p-54"), hf!("0x1.02919bbd1d1d8p+0")],
    [hf!("0x1.64cbba902ca25p-58"), hf!("0x1.029ccf99d720ap+0")],
    [hf!("0x1.4383ef231d208p-54"), hf!("0x1.02a803f2d170dp+0")],
    [hf!("0x1.4a47a505b3a46p-54"), hf!("0x1.02b338c811703p+0")],
    [hf!("0x1.e47120223467fp-54"), hf!("0x1.02be6e199c811p+0")],
];

// ---------------------------------------------------------------------------
// Dint: CORE-MATH's 128-bit floating point, used by the accurate paths
//
// From src/binary64/log/dint.h:
//   Copyright (c) 2022 CERN.
//   Author: Tom Hubrecht
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

/// (-1)^sgn * (hi + lo/2^64) * 2^(ex-63), with hi's top bit set (or zero).
#[derive(Clone, Copy)]
struct Dint {
    hi: u64,
    lo: u64,
    ex: i64,
    sgn: u64,
}

impl Dint {
    #[inline(always)]
    fn r(&self) -> u128 {
        ((self.hi as u128) << 64) | self.lo as u128
    }
}

const DINT_ZERO: Dint = Dint { hi: 0, lo: 0, ex: 0, sgn: 0 };
const DINT_M_ONE: Dint = Dint { hi: 0x8000000000000000, lo: 0, ex: 0, sgn: 1 };
/// log(2), absolute error below 2^-129.97.
const DINT_LOG2: Dint = Dint { hi: 0xb17217f7d1cf79ab, lo: 0xc9e3b39803f2f6af, ex: -1, sgn: 0 };

fn cmp_dint(a: &Dint, b: &Dint) -> i32 {
    if a.ex != b.ex {
        return if a.ex > b.ex { 1 } else { -1 };
    }
    if a.hi != b.hi {
        return if a.hi > b.hi { 1 } else { -1 };
    }
    if a.lo != b.lo {
        return if a.lo > b.lo { 1 } else { -1 };
    }
    0
}

fn add_dint(a: &Dint, b: &Dint) -> Dint {
    if a.hi | a.lo == 0 {
        return *b;
    }
    if b.hi | b.lo == 0 {
        return *a;
    }
    match cmp_dint(a, b) {
        0 => {
            if a.sgn ^ b.sgn != 0 {
                return DINT_ZERO;
            }
            let mut r = *a;
            r.ex += 1;
            return r;
        }
        -1 => return add_dint(b, a),
        _ => {}
    }
    // From here |A| > |B|.
    let a_r = a.r();
    let mut b_r = b.r();
    let mut m_ex = a.ex;
    if a.ex > b.ex {
        let sh = a.ex - b.ex;
        // round to nearest
        if sh <= 128 {
            b_r = b_r.wrapping_add(1 & (b_r >> (sh - 1)));
        }
        b_r = if sh < 128 { b_r >> sh } else { 0 };
    }
    let sgn = a.sgn;
    let mut c;
    if a.sgn ^ b.sgn != 0 {
        c = a_r.wrapping_sub(b_r);
    } else {
        let (s, overflow) = a_r.overflowing_add(b_r);
        c = s;
        if overflow {
            c = c.wrapping_add(c & 1);
            c = (1u128 << 127) | (c >> 1);
            m_ex += 1;
        }
    }
    let ch = (c >> 64) as u64;
    let cl = c as u64;
    let ex: u64 = if ch != 0 {
        ch.leading_zeros() as u64
    } else if cl != 0 {
        64 + cl.leading_zeros() as u64
    } else {
        64u64.wrapping_add(a.ex as u64)
    };
    c = if ex < 128 { c << ex } else { 0 };
    Dint { hi: (c >> 64) as u64, lo: c as u64, ex: (m_ex as u64).wrapping_sub(ex) as i64, sgn }
}

/// Product, with 126 bits of accuracy.
fn mul_dint(a: &Dint, b: &Dint) -> Dint {
    let mut t = (a.hi as u128) * (b.hi as u128);
    let m1 = (a.hi as u128) * (b.lo as u128);
    let m2 = (a.lo as u128) * (b.hi as u128);
    let (m, carry) = m1.overflowing_add(m2);
    if carry {
        t = t.wrapping_add(1u128 << 64);
    }
    t = t.wrapping_add(m >> 64);
    // make hi start with a 1
    let ex: u64 = if t >> 127 == 0 { 1 } else { 0 };
    if ex != 0 {
        t <<= 1;
    }
    t = t.wrapping_add((m as u64 >> 63) as u128);
    Dint { hi: (t >> 64) as u64, lo: t as u64, ex: a.ex + b.ex - ex as i64 + 1, sgn: a.sgn ^ b.sgn }
}

/// An integer times a Dint.
fn mul_dint_2(b: i64, a: &Dint) -> Dint {
    if b == 0 {
        return DINT_ZERO;
    }
    let c = b.unsigned_abs();
    let sgn = if b < 0 { (a.sgn == 0) as u64 } else { a.sgn };
    let mut t = (a.hi as u128) * (c as u128);
    let mut m: i64 = if (t >> 64) as u64 != 0 { ((t >> 64) as u64).leading_zeros() as i64 } else { 64 };
    t <<= m;
    let mut l = (a.lo as u128) * (c as u128);
    l = (l << (m - 1)) >> 63;
    let (s, overflow) = l.overflowing_add(t);
    t = s;
    if overflow {
        t = t.wrapping_add(t & 1);
        t = (1u128 << 127) | (t >> 1);
        m -= 1;
    }
    Dint { hi: (t >> 64) as u64, lo: t as u64, ex: a.ex + 64 - m, sgn }
}

/// A double as a Dint (positive normal or subnormal input).
fn dint_fromd(b: f64) -> Dint {
    let u = b.to_bits();
    let e = ((u >> 52) & 0x7ff) as i64;
    let hi = (u & (!0u64 >> 12)) + if e != 0 { 1u64 << 52 } else { 0 };
    let ex = e - 0x3ff;
    let t = hi.leading_zeros() as i64;
    Dint { hi: hi << t, lo: 0, ex: ex - if t > 11 { t - 12 } else { 0 }, sgn: (b < 0.0) as u64 }
}

/// A Dint as the nearest double, for results in the normal range. Adding
/// 2^-54 (and 2^-53 when the round bit is set) lets the hardware's
/// round-to-nearest do the rounding: the bits past the round bit are never
/// all zero for log, so ties cannot occur.
fn dint_tod(a: &Dint) -> f64 {
    let mut r = (a.hi >> 11) | (0x3ffu64 << 52);
    let mut rd = hf!("0x1p-54");
    if (a.hi >> 10) & 1 != 0 {
        rd += hf!("0x1p-53");
    }
    r |= a.sgn << 63;
    let mut rf = f64::from_bits(r);
    rf += if a.sgn == 0 { rd } else { -rd };
    let e = ((a.ex + 1023) as u64 & 0x7ff) << 52;
    rf * f64::from_bits(e)
}

// ---------------------------------------------------------------------------
// log
//
// From src/binary64/log/log.c:
//   Correctly rounded logarithm of binary64 values.
//   Copyright (c) 2022-2026 INRIA and CERN.
//   Authors: Paul Zimmermann and Tom Hubrecht.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

/// Degree-6 polynomial for log(1+z) on [-0.00202941894531250,
/// 0.00212097167968735], absolute error < 2^-70.278 (Sollya, logfast.sollya).
const LOG_P: [f64; 6] = [
    hf!("0x1p0"),
    hf!("-0x1.ffffffffffffap-2"),
    hf!("0x1.555555554f4d8p-2"),
    hf!("-0x1.0000000537df6p-2"),
    hf!("0x1.999a14758b084p-3"),
    hf!("-0x1.55362255e0f63p-3"),
];

/// h + l approximating log(2^e * x) for 1 <= x < 2 (x's bits in `v`), with
/// absolute error below 0x1.b6p-69 (Gappa).
fn log_fast(mut e: i32, v: u64) -> (f64, f64) {
    let m = 0x10000000000000 | (v & 0xfffffffffffff);
    // if x > sqrt(2), halve it to avoid cancellation
    let c = (m >= 0x16a09e667f3bcd) as usize;
    e += c as i32;
    const CY: [f64; 2] = [1.0, 0.5];
    const CM: [u32; 2] = [43, 44];
    let i = (m >> CM[c]) as usize;
    let y = f64::from_bits(v) * CY[c];
    const OFFSET: usize = 362;
    let r = LOG_INVERSE[i - OFFSET];
    let l1 = LOG_LOG_INV[i - OFFSET][0];
    let l2 = LOG_LOG_INV[i - OFFSET][1];
    let z = fma(r, y, -1.0); // exact
    let z2 = z * z;
    let p45 = fma(LOG_P[5], z, LOG_P[4]);
    let p23 = fma(LOG_P[3], z, LOG_P[2]);
    let mut ph = fma(p45, z2, p23);
    ph = fma(ph, z, LOG_P[1]);
    ph *= z2;
    // e*log2_h is exact: log2_h is a multiple of 2^-42 and |e| < 2^11.
    const LOG2_H: f64 = hf!("0x1.62e42fefa38p-1");
    const LOG2_L: f64 = hf!("0x1.ef35793c7673p-45");
    let ee = e as f64;
    let (h, mut l) = fasttwosum(fma(ee, LOG2_H, l1), z);
    l = ph + (l + l2);
    l = fma(ee, LOG2_L, l);
    (h, l)
}

/// The accurate path (Tom Hubrecht's, from CORE-MATH's pow).
#[cold]
fn log_accurate(x: f64) -> f64 {
    let mut xd = dint_fromd(x);
    let y = log_2(&mut xd);
    dint_tod(&y)
}

/// The fast path for 1 - 1/512 <= x < 1 + 1/512.
fn log_tiny(x: f64) -> f64 {
    // log(1) = +0 in every rounding mode
    if x == 1.0 {
        return 0.0;
    }
    // r + c[0]*r^2 + ... + c[5]*r^7 approximates log(1+r) for |r| <= 1/512,
    // relative error < 2^-71.173 (logtiny.sollya)
    const C: [f64; 6] = [
        hf!("-0x1p-1"),
        hf!("0x1.5555555555555p-2"),
        hf!("-0x1.fffffffff7999p-3"),
        hf!("0x1.9999999a0bbcfp-3"),
        hf!("-0x1.5555b5558ae3p-3"),
        hf!("0x1.24915abb06a9p-3"),
    ];
    let r = x - 1.0;
    let r2 = r * r;
    let p6 = C[4] + r * C[5];
    let mut p4 = C[2] + r * C[3];
    let mut p2 = C[0] + r * C[1];
    p4 += r2 * p6;
    p2 += r2 * p4;
    let (h, l) = fasttwosum(r, r2 * p2);
    const EPS: f64 = hf!("0x1.d1p-61");
    let lb = h + (l - EPS * r);
    let ub = h + (l + EPS * r);
    if lb == ub {
        return lb;
    }
    log_accurate(x)
}

/// Natural logarithm, correctly rounded.
pub fn cr_log(x: f64) -> f64 {
    let mut v = x.to_bits();
    let mut e = (v >> 52) as i32 - 0x3ff;
    if e >= 0x400 || e == -0x3ff {
        // x <= 0, NaN, infinity, or subnormal
        const MINF: u64 = 0xfff << 52;
        if e == 0x400 || (e == 0xc00 && v != MINF) {
            return x + x; // +inf or NaN
        }
        if x <= 0.0 {
            return if x < 0.0 { f64::NAN } else { f64::NEG_INFINITY };
        }
        // subnormal
        v = (f64::from_bits(v) * hf!("0x1p52")).to_bits();
        e = (v >> 52) as i32 - 0x3ff - 52;
    }
    if (0x3feff00000000000..0x3ff0080000000000).contains(&v) {
        return log_tiny(x);
    }
    // normalise v into [1, 2)
    v = (0x3ffu64 << 52) | (v & 0xfffffffffffff);
    let (h, l) = log_fast(e, v);
    const ERR: f64 = hf!("0x1.b6p-69");
    let left = h + (l - ERR);
    let right = h + (l + ERR);
    if left == right {
        return left;
    }
    // the fast path fails about once in 2^11.5
    log_accurate(x)
}

fn log_p_2(z: &Dint) -> Dint {
    let mut r = LOG_P_2[0];
    for c in &LOG_P_2[1..] {
        r = mul_dint(z, &r);
        r = add_dint(c, &r);
    }
    mul_dint(z, &r)
}

fn log_2(x: &mut Dint) -> Dint {
    let mut big_e = x.ex;
    let mut i = (x.hi >> 55) as u16;
    if x.hi > 0xb504f333f9de6484 {
        big_e += 1;
        i >>= 1;
    }
    x.ex -= big_e;
    let mut z = mul_dint(x, &LOG_INVERSE_2[i as usize - 128]);
    z = add_dint(&DINT_M_ONE, &z);
    let r = mul_dint_2(big_e, &DINT_LOG2);
    let mut p = log_p_2(&z);
    p = add_dint(&LOG_LOG_INV_2[i as usize - 128], &p);
    add_dint(&p, &r)
}

// log's tables. LOG_INVERSE[i-362] is a 10-bit approximation of 1/x for
// i*2^-9 <= x < (i+1)*2^-9; LOG_LOG_INV[i-362] is -log of it as a
// double-double. LOG_INVERSE_2, LOG_LOG_INV_2 and LOG_P_2 serve the
// accurate path.

const LOG_INVERSE: [f64; 363] = [
    hf!("0x1.698p+0"),
    hf!("0x1.688p+0"),
    hf!("0x1.678p+0"),
    hf!("0x1.668p+0"),
    hf!("0x1.658p+0"),
    hf!("0x1.648p+0"),
    hf!("0x1.638p+0"),
    hf!("0x1.63p+0"),
    hf!("0x1.62p+0"),
    hf!("0x1.61p+0"),
    hf!("0x1.6p+0"),
    hf!("0x1.5fp+0"),
    hf!("0x1.5ep+0"),
    hf!("0x1.5dp+0"),
    hf!("0x1.5cp+0"),
    hf!("0x1.5bp+0"),
    hf!("0x1.5a8p+0"),
    hf!("0x1.598p+0"),
    hf!("0x1.588p+0"),
    hf!("0x1.578p+0"),
    hf!("0x1.568p+0"),
    hf!("0x1.56p+0"),
    hf!("0x1.55p+0"),
    hf!("0x1.54p+0"),
    hf!("0x1.53p+0"),
    hf!("0x1.52p+0"),
    hf!("0x1.518p+0"),
    hf!("0x1.508p+0"),
    hf!("0x1.4f8p+0"),
    hf!("0x1.4fp+0"),
    hf!("0x1.4ep+0"),
    hf!("0x1.4dp+0"),
    hf!("0x1.4cp+0"),
    hf!("0x1.4b8p+0"),
    hf!("0x1.4a8p+0"),
    hf!("0x1.4ap+0"),
    hf!("0x1.49p+0"),
    hf!("0x1.48p+0"),
    hf!("0x1.478p+0"),
    hf!("0x1.468p+0"),
    hf!("0x1.458p+0"),
    hf!("0x1.45p+0"),
    hf!("0x1.44p+0"),
    hf!("0x1.43p+0"),
    hf!("0x1.428p+0"),
    hf!("0x1.418p+0"),
    hf!("0x1.41p+0"),
    hf!("0x1.4p+0"),
    hf!("0x1.3f8p+0"),
    hf!("0x1.3e8p+0"),
    hf!("0x1.3ep+0"),
    hf!("0x1.3dp+0"),
    hf!("0x1.3cp+0"),
    hf!("0x1.3b8p+0"),
    hf!("0x1.3a8p+0"),
    hf!("0x1.3ap+0"),
    hf!("0x1.39p+0"),
    hf!("0x1.388p+0"),
    hf!("0x1.378p+0"),
    hf!("0x1.37p+0"),
    hf!("0x1.36p+0"),
    hf!("0x1.358p+0"),
    hf!("0x1.35p+0"),
    hf!("0x1.34p+0"),
    hf!("0x1.338p+0"),
    hf!("0x1.328p+0"),
    hf!("0x1.32p+0"),
    hf!("0x1.31p+0"),
    hf!("0x1.308p+0"),
    hf!("0x1.3p+0"),
    hf!("0x1.2fp+0"),
    hf!("0x1.2e8p+0"),
    hf!("0x1.2d8p+0"),
    hf!("0x1.2dp+0"),
    hf!("0x1.2c8p+0"),
    hf!("0x1.2b8p+0"),
    hf!("0x1.2bp+0"),
    hf!("0x1.2ap+0"),
    hf!("0x1.298p+0"),
    hf!("0x1.29p+0"),
    hf!("0x1.28p+0"),
    hf!("0x1.278p+0"),
    hf!("0x1.27p+0"),
    hf!("0x1.26p+0"),
    hf!("0x1.258p+0"),
    hf!("0x1.25p+0"),
    hf!("0x1.24p+0"),
    hf!("0x1.238p+0"),
    hf!("0x1.23p+0"),
    hf!("0x1.228p+0"),
    hf!("0x1.218p+0"),
    hf!("0x1.21p+0"),
    hf!("0x1.208p+0"),
    hf!("0x1.2p+0"),
    hf!("0x1.1fp+0"),
    hf!("0x1.1e8p+0"),
    hf!("0x1.1ep+0"),
    hf!("0x1.1dp+0"),
    hf!("0x1.1c8p+0"),
    hf!("0x1.1cp+0"),
    hf!("0x1.1b8p+0"),
    hf!("0x1.1bp+0"),
    hf!("0x1.1ap+0"),
    hf!("0x1.198p+0"),
    hf!("0x1.19p+0"),
    hf!("0x1.188p+0"),
    hf!("0x1.18p+0"),
    hf!("0x1.17p+0"),
    hf!("0x1.168p+0"),
    hf!("0x1.16p+0"),
    hf!("0x1.158p+0"),
    hf!("0x1.15p+0"),
    hf!("0x1.14p+0"),
    hf!("0x1.138p+0"),
    hf!("0x1.13p+0"),
    hf!("0x1.128p+0"),
    hf!("0x1.12p+0"),
    hf!("0x1.118p+0"),
    hf!("0x1.11p+0"),
    hf!("0x1.1p+0"),
    hf!("0x1.0f8p+0"),
    hf!("0x1.0fp+0"),
    hf!("0x1.0e8p+0"),
    hf!("0x1.0ep+0"),
    hf!("0x1.0d8p+0"),
    hf!("0x1.0dp+0"),
    hf!("0x1.0c8p+0"),
    hf!("0x1.0cp+0"),
    hf!("0x1.0bp+0"),
    hf!("0x1.0a8p+0"),
    hf!("0x1.0ap+0"),
    hf!("0x1.098p+0"),
    hf!("0x1.09p+0"),
    hf!("0x1.088p+0"),
    hf!("0x1.08p+0"),
    hf!("0x1.078p+0"),
    hf!("0x1.07p+0"),
    hf!("0x1.068p+0"),
    hf!("0x1.06p+0"),
    hf!("0x1.058p+0"),
    hf!("0x1.05p+0"),
    hf!("0x1.048p+0"),
    hf!("0x1.04p+0"),
    hf!("0x1.038p+0"),
    hf!("0x1.03p+0"),
    hf!("0x1.028p+0"),
    hf!("0x1.02p+0"),
    hf!("0x1.018p+0"),
    hf!("0x1.01p+0"),
    hf!("0x1p+0"),
    hf!("0x1p+0"),
    hf!("0x1.fe8p-1"),
    hf!("0x1.fd8p-1"),
    hf!("0x1.fc8p-1"),
    hf!("0x1.fb8p-1"),
    hf!("0x1.fa8p-1"),
    hf!("0x1.f98p-1"),
    hf!("0x1.f88p-1"),
    hf!("0x1.f78p-1"),
    hf!("0x1.f68p-1"),
    hf!("0x1.f58p-1"),
    hf!("0x1.f5p-1"),
    hf!("0x1.f4p-1"),
    hf!("0x1.f3p-1"),
    hf!("0x1.f2p-1"),
    hf!("0x1.f1p-1"),
    hf!("0x1.fp-1"),
    hf!("0x1.efp-1"),
    hf!("0x1.eep-1"),
    hf!("0x1.edp-1"),
    hf!("0x1.ec8p-1"),
    hf!("0x1.eb8p-1"),
    hf!("0x1.ea8p-1"),
    hf!("0x1.e98p-1"),
    hf!("0x1.e88p-1"),
    hf!("0x1.e78p-1"),
    hf!("0x1.e7p-1"),
    hf!("0x1.e6p-1"),
    hf!("0x1.e5p-1"),
    hf!("0x1.e4p-1"),
    hf!("0x1.e3p-1"),
    hf!("0x1.e28p-1"),
    hf!("0x1.e18p-1"),
    hf!("0x1.e08p-1"),
    hf!("0x1.df8p-1"),
    hf!("0x1.dfp-1"),
    hf!("0x1.dep-1"),
    hf!("0x1.ddp-1"),
    hf!("0x1.dcp-1"),
    hf!("0x1.db8p-1"),
    hf!("0x1.da8p-1"),
    hf!("0x1.d98p-1"),
    hf!("0x1.d9p-1"),
    hf!("0x1.d8p-1"),
    hf!("0x1.d7p-1"),
    hf!("0x1.d6p-1"),
    hf!("0x1.d58p-1"),
    hf!("0x1.d48p-1"),
    hf!("0x1.d38p-1"),
    hf!("0x1.d3p-1"),
    hf!("0x1.d2p-1"),
    hf!("0x1.d1p-1"),
    hf!("0x1.d08p-1"),
    hf!("0x1.cf8p-1"),
    hf!("0x1.ce8p-1"),
    hf!("0x1.cep-1"),
    hf!("0x1.cdp-1"),
    hf!("0x1.cc8p-1"),
    hf!("0x1.cb8p-1"),
    hf!("0x1.ca8p-1"),
    hf!("0x1.cap-1"),
    hf!("0x1.c9p-1"),
    hf!("0x1.c88p-1"),
    hf!("0x1.c78p-1"),
    hf!("0x1.c68p-1"),
    hf!("0x1.c6p-1"),
    hf!("0x1.c5p-1"),
    hf!("0x1.c48p-1"),
    hf!("0x1.c38p-1"),
    hf!("0x1.c3p-1"),
    hf!("0x1.c2p-1"),
    hf!("0x1.c18p-1"),
    hf!("0x1.c08p-1"),
    hf!("0x1.bf8p-1"),
    hf!("0x1.bfp-1"),
    hf!("0x1.bep-1"),
    hf!("0x1.bd8p-1"),
    hf!("0x1.bc8p-1"),
    hf!("0x1.bcp-1"),
    hf!("0x1.bbp-1"),
    hf!("0x1.ba8p-1"),
    hf!("0x1.b98p-1"),
    hf!("0x1.b9p-1"),
    hf!("0x1.b8p-1"),
    hf!("0x1.b78p-1"),
    hf!("0x1.b68p-1"),
    hf!("0x1.b6p-1"),
    hf!("0x1.b58p-1"),
    hf!("0x1.b48p-1"),
    hf!("0x1.b4p-1"),
    hf!("0x1.b3p-1"),
    hf!("0x1.b28p-1"),
    hf!("0x1.b18p-1"),
    hf!("0x1.b1p-1"),
    hf!("0x1.bp-1"),
    hf!("0x1.af8p-1"),
    hf!("0x1.afp-1"),
    hf!("0x1.aep-1"),
    hf!("0x1.ad8p-1"),
    hf!("0x1.ac8p-1"),
    hf!("0x1.acp-1"),
    hf!("0x1.ab8p-1"),
    hf!("0x1.aa8p-1"),
    hf!("0x1.aap-1"),
    hf!("0x1.a9p-1"),
    hf!("0x1.a88p-1"),
    hf!("0x1.a8p-1"),
    hf!("0x1.a7p-1"),
    hf!("0x1.a68p-1"),
    hf!("0x1.a6p-1"),
    hf!("0x1.a5p-1"),
    hf!("0x1.a48p-1"),
    hf!("0x1.a4p-1"),
    hf!("0x1.a3p-1"),
    hf!("0x1.a28p-1"),
    hf!("0x1.a2p-1"),
    hf!("0x1.a1p-1"),
    hf!("0x1.a08p-1"),
    hf!("0x1.ap-1"),
    hf!("0x1.9fp-1"),
    hf!("0x1.9e8p-1"),
    hf!("0x1.9ep-1"),
    hf!("0x1.9dp-1"),
    hf!("0x1.9c8p-1"),
    hf!("0x1.9cp-1"),
    hf!("0x1.9bp-1"),
    hf!("0x1.9a8p-1"),
    hf!("0x1.9ap-1"),
    hf!("0x1.998p-1"),
    hf!("0x1.988p-1"),
    hf!("0x1.98p-1"),
    hf!("0x1.978p-1"),
    hf!("0x1.968p-1"),
    hf!("0x1.96p-1"),
    hf!("0x1.958p-1"),
    hf!("0x1.95p-1"),
    hf!("0x1.94p-1"),
    hf!("0x1.938p-1"),
    hf!("0x1.93p-1"),
    hf!("0x1.928p-1"),
    hf!("0x1.92p-1"),
    hf!("0x1.91p-1"),
    hf!("0x1.908p-1"),
    hf!("0x1.9p-1"),
    hf!("0x1.8f8p-1"),
    hf!("0x1.8e8p-1"),
    hf!("0x1.8ep-1"),
    hf!("0x1.8d8p-1"),
    hf!("0x1.8dp-1"),
    hf!("0x1.8c8p-1"),
    hf!("0x1.8b8p-1"),
    hf!("0x1.8bp-1"),
    hf!("0x1.8a8p-1"),
    hf!("0x1.8ap-1"),
    hf!("0x1.898p-1"),
    hf!("0x1.888p-1"),
    hf!("0x1.88p-1"),
    hf!("0x1.878p-1"),
    hf!("0x1.87p-1"),
    hf!("0x1.868p-1"),
    hf!("0x1.86p-1"),
    hf!("0x1.85p-1"),
    hf!("0x1.848p-1"),
    hf!("0x1.84p-1"),
    hf!("0x1.838p-1"),
    hf!("0x1.83p-1"),
    hf!("0x1.828p-1"),
    hf!("0x1.82p-1"),
    hf!("0x1.81p-1"),
    hf!("0x1.808p-1"),
    hf!("0x1.8p-1"),
    hf!("0x1.7f8p-1"),
    hf!("0x1.7fp-1"),
    hf!("0x1.7e8p-1"),
    hf!("0x1.7ep-1"),
    hf!("0x1.7d8p-1"),
    hf!("0x1.7c8p-1"),
    hf!("0x1.7cp-1"),
    hf!("0x1.7b8p-1"),
    hf!("0x1.7bp-1"),
    hf!("0x1.7a8p-1"),
    hf!("0x1.7ap-1"),
    hf!("0x1.798p-1"),
    hf!("0x1.79p-1"),
    hf!("0x1.788p-1"),
    hf!("0x1.78p-1"),
    hf!("0x1.778p-1"),
    hf!("0x1.77p-1"),
    hf!("0x1.76p-1"),
    hf!("0x1.758p-1"),
    hf!("0x1.75p-1"),
    hf!("0x1.748p-1"),
    hf!("0x1.74p-1"),
    hf!("0x1.738p-1"),
    hf!("0x1.73p-1"),
    hf!("0x1.728p-1"),
    hf!("0x1.72p-1"),
    hf!("0x1.718p-1"),
    hf!("0x1.71p-1"),
    hf!("0x1.708p-1"),
    hf!("0x1.7p-1"),
    hf!("0x1.6f8p-1"),
    hf!("0x1.6fp-1"),
    hf!("0x1.6e8p-1"),
    hf!("0x1.6ep-1"),
    hf!("0x1.6d8p-1"),
    hf!("0x1.6dp-1"),
    hf!("0x1.6c8p-1"),
    hf!("0x1.6cp-1"),
    hf!("0x1.6b8p-1"),
    hf!("0x1.6bp-1"),
    hf!("0x1.6a8p-1"),
    hf!("0x1.6ap-1"),
];

const LOG_LOG_INV: [[f64; 2]; 363] = [
    [hf!("-0x1.615ddb4becp-2"), hf!("-0x1.3c7ca90bc04b2p-46")],
    [hf!("-0x1.5e87b20c29p-2"), hf!("-0x1.527d18f7738fap-44")],
    [hf!("-0x1.5baf846aa2p-2"), hf!("0x1.39ae8f873fa41p-44")],
    [hf!("-0x1.58d54f86ep-2"), hf!("-0x1.791f30a795215p-45")],
    [hf!("-0x1.55f9107a44p-2"), hf!("0x1.1e64778df4a62p-46")],
    [hf!("-0x1.531ac457eep-2"), hf!("-0x1.df83b7d931501p-44")],
    [hf!("-0x1.503a682cb2p-2"), hf!("0x1.a68c8f16f9b5dp-45")],
    [hf!("-0x1.4ec97326p-2"), hf!("-0x1.34d7aaf04d104p-45")],
    [hf!("-0x1.4be5f95778p-2"), hf!("0x1.d7c92cd9ad824p-44")],
    [hf!("-0x1.4900680401p-2"), hf!("0x1.8bccffe1a0f8cp-44")],
    [hf!("-0x1.4618bc21c6p-2"), hf!("0x1.3d82f484c84ccp-46")],
    [hf!("-0x1.432ef2a04fp-2"), hf!("0x1.fb129931715adp-44")],
    [hf!("-0x1.404308686ap-2"), hf!("-0x1.f8ef43049f7d3p-44")],
    [hf!("-0x1.3d54fa5c1fp-2"), hf!("-0x1.c3e1cd9a395e3p-44")],
    [hf!("-0x1.3a64c55694p-2"), hf!("-0x1.7a71cbcd735dp-44")],
    [hf!("-0x1.3772662bfep-2"), hf!("0x1.e9436ac53b023p-44")],
    [hf!("-0x1.35f865c933p-2"), hf!("0x1.b07de4ea1a54ap-44")],
    [hf!("-0x1.3302c16586p-2"), hf!("-0x1.6217dc2a3e08bp-44")],
    [hf!("-0x1.300aead063p-2"), hf!("-0x1.42f568b75fcacp-44")],
    [hf!("-0x1.2d10dec508p-2"), hf!("-0x1.60c61f7088353p-44")],
    [hf!("-0x1.2a1499f763p-2"), hf!("0x1.0dbbf51f3aadcp-44")],
    [hf!("-0x1.2895a13de8p-2"), hf!("-0x1.a8d7ad24c13fp-44")],
    [hf!("-0x1.2596010df7p-2"), hf!("-0x1.8e7bc224ea3e3p-44")],
    [hf!("-0x1.22941fbcf8p-2"), hf!("0x1.a6976f5eb0963p-44")],
    [hf!("-0x1.1f8ff9e48ap-2"), hf!("-0x1.7946c040cbe77p-45")],
    [hf!("-0x1.1c898c169ap-2"), hf!("0x1.81410e5c62affp-44")],
    [hf!("-0x1.1b05791f08p-2"), hf!("0x1.2dd466dc55e2dp-44")],
    [hf!("-0x1.17fb98e151p-2"), hf!("0x1.a8a8ba74a2684p-44")],
    [hf!("-0x1.14ef67f887p-2"), hf!("0x1.e97a65dfc9794p-44")],
    [hf!("-0x1.136870293bp-2"), hf!("0x1.d3e8499d67123p-44")],
    [hf!("-0x1.1058bf9ae5p-2"), hf!("0x1.4ab9d817d52cdp-44")],
    [hf!("-0x1.0d46b579abp-2"), hf!("-0x1.d2c81f640e1e6p-44")],
    [hf!("-0x1.0a324e2739p-2"), hf!("-0x1.c6bee7ef4030ep-47")],
    [hf!("-0x1.08a73667c5p-2"), hf!("-0x1.ebc1d40c5a329p-44")],
    [hf!("-0x1.058f3c703fp-2"), hf!("0x1.0e866bcd236adp-44")],
    [hf!("-0x1.0402594b4dp-2"), hf!("-0x1.036b89ef42d7fp-48")],
    [hf!("-0x1.00e6c45ad5p-2"), hf!("-0x1.cc68d52e01203p-50")],
    [hf!("-0x1.fb9186d5e4p-3"), hf!("0x1.d572aab993c87p-47")],
    [hf!("-0x1.f871b28956p-3"), hf!("0x1.f75fd6a526efep-44")],
    [hf!("-0x1.f22e5e72f2p-3"), hf!("0x1.f454f1417e41fp-44")],
    [hf!("-0x1.ebe61f4dd8p-3"), hf!("0x1.3d45330fdca4dp-45")],
    [hf!("-0x1.e8c0252aa6p-3"), hf!("0x1.6805b80e8e6ffp-45")],
    [hf!("-0x1.e27076e2bp-3"), hf!("0x1.a342c2af0003cp-44")],
    [hf!("-0x1.dc1bca0abep-3"), hf!("-0x1.8fac1a628ccc6p-44")],
    [hf!("-0x1.d8ef91af32p-3"), hf!("0x1.5105fc364c784p-46")],
    [hf!("-0x1.d293581b6cp-3"), hf!("0x1.83270128aaa5fp-44")],
    [hf!("-0x1.cf6354e09cp-3"), hf!("-0x1.771239a07d55bp-45")],
    [hf!("-0x1.c8ff7c79aap-3"), hf!("0x1.7794f689f8434p-45")],
    [hf!("-0x1.c5cba543aep-3"), hf!("-0x1.0929decb454fcp-45")],
    [hf!("-0x1.bf601bb0e4p-3"), hf!("-0x1.386a947c378b5p-45")],
    [hf!("-0x1.bc286742d8p-3"), hf!("-0x1.9ac53f39d121cp-44")],
    [hf!("-0x1.b5b519e8fcp-3"), hf!("0x1.4b722ec011f31p-44")],
    [hf!("-0x1.af3c94e80cp-3"), hf!("0x1.a4e633fcd9066p-52")],
    [hf!("-0x1.abfe5ae462p-3"), hf!("0x1.b68f5395f139dp-44")],
    [hf!("-0x1.a57df28244p-3"), hf!("-0x1.b99c8ca1d9abbp-44")],
    [hf!("-0x1.a23bc1fe2cp-3"), hf!("0x1.539cd91dc9f0bp-44")],
    [hf!("-0x1.9bb362e7ep-3"), hf!("0x1.1f2a8a1ce0ffcp-45")],
    [hf!("-0x1.986d322818p-3"), hf!("-0x1.93b564dd44p-48")],
    [hf!("-0x1.91dcc8c34p-3"), hf!("-0x1.7bc6abddeff46p-44")],
    [hf!("-0x1.8e928de886p-3"), hf!("-0x1.a8154b13d72d5p-44")],
    [hf!("-0x1.87fa06520cp-3"), hf!("-0x1.22120401202fcp-44")],
    [hf!("-0x1.84abb75866p-3"), hf!("0x1.d8daadf4e2bd2p-44")],
    [hf!("-0x1.815c0a1436p-3"), hf!("0x1.02a52f9201ce8p-44")],
    [hf!("-0x1.7ab890210ep-3"), hf!("0x1.bdb9072534a58p-45")],
    [hf!("-0x1.7764c128f2p-3"), hf!("-0x1.274903479e3d1p-47")],
    [hf!("-0x1.70b8f97a1ap-3"), hf!("-0x1.4ea64f6a95befp-44")],
    [hf!("-0x1.6d60fe719ep-3"), hf!("0x1.bc6e557134767p-44")],
    [hf!("-0x1.66acd4272ap-3"), hf!("-0x1.aa1bdbfc6c785p-44")],
    [hf!("-0x1.6350a28aaap-3"), hf!("-0x1.d5ec0ab8163afp-45")],
    [hf!("-0x1.5ff3070a7ap-3"), hf!("0x1.8586f183bebf2p-44")],
    [hf!("-0x1.59338d9982p-3"), hf!("-0x1.0ba68b7555d4ap-48")],
    [hf!("-0x1.55d1ad4232p-3"), hf!("-0x1.add94dda647e8p-44")],
    [hf!("-0x1.4f099f4a24p-3"), hf!("0x1.e9bf2fafeaf27p-44")],
    [hf!("-0x1.4ba36f39a6p-3"), hf!("0x1.4354bb3f219e5p-44")],
    [hf!("-0x1.483bccce6ep-3"), hf!("-0x1.eea52723f6369p-46")],
    [hf!("-0x1.41682bf728p-3"), hf!("0x1.10047081f849dp-45")],
    [hf!("-0x1.3dfc2b0eccp-3"), hf!("-0x1.8a72a62b8c13fp-45")],
    [hf!("-0x1.371fc201e8p-3"), hf!("-0x1.ee8779b2d8abcp-44")],
    [hf!("-0x1.33af57577p-3"), hf!("-0x1.c9ecca2fe72a5p-44")],
    [hf!("-0x1.303d718e48p-3"), hf!("0x1.680b5ce3ecb05p-50")],
    [hf!("-0x1.29552f82p-3"), hf!("0x1.5b967f4471dfcp-44")],
    [hf!("-0x1.25ded0abc6p-3"), hf!("-0x1.5a3854f176449p-44")],
    [hf!("-0x1.2266f190a6p-3"), hf!("0x1.4d20ab840e7f6p-45")],
    [hf!("-0x1.1b72ad52f6p-3"), hf!("-0x1.e80a41811a396p-45")],
    [hf!("-0x1.17f6458fcap-3"), hf!("-0x1.843fad093c8dcp-45")],
    [hf!("-0x1.1478584674p-3"), hf!("-0x1.563451027c75p-46")],
    [hf!("-0x1.0d77e7cd08p-3"), hf!("-0x1.cb2cd2ee2f482p-44")],
    [hf!("-0x1.09f561ee72p-3"), hf!("0x1.8f3057157d1a8p-45")],
    [hf!("-0x1.0671512ca6p-3"), hf!("0x1.a47579cdc0a3dp-45")],
    [hf!("-0x1.02ebb42bf4p-3"), hf!("0x1.5a8fa5ce00e5dp-46")],
    [hf!("-0x1.f7b79fec38p-4"), hf!("0x1.10987e897ed01p-47")],
    [hf!("-0x1.f0a30c0118p-4"), hf!("0x1.d599e83368e91p-44")],
    [hf!("-0x1.e98b54967p-4"), hf!("-0x1.4677489c50e97p-44")],
    [hf!("-0x1.e27076e2bp-4"), hf!("0x1.a342c2af0003cp-45")],
    [hf!("-0x1.d4313d66ccp-4"), hf!("0x1.9454379135713p-45")],
    [hf!("-0x1.cd0cdbf8cp-4"), hf!("-0x1.3e14db50dd743p-44")],
    [hf!("-0x1.c5e548f5bcp-4"), hf!("-0x1.d0c57585fbe06p-46")],
    [hf!("-0x1.b78c82bb1p-4"), hf!("0x1.25ef7bc3987e7p-44")],
    [hf!("-0x1.b05b49bee4p-4"), hf!("-0x1.ff22c18f84a5ep-47")],
    [hf!("-0x1.a926d3a4acp-4"), hf!("-0x1.563650bd22a9cp-44")],
    [hf!("-0x1.a1ef1d806p-4"), hf!("-0x1.cd4176df97bcbp-44")],
    [hf!("-0x1.9ab4246204p-4"), hf!("0x1.8a64826787061p-45")],
    [hf!("-0x1.8c345d6318p-4"), hf!("-0x1.b20f5acb42a66p-44")],
    [hf!("-0x1.84ef898e84p-4"), hf!("0x1.7d5cd246977c9p-44")],
    [hf!("-0x1.7da766d7bp-4"), hf!("-0x1.2cc844480c89bp-44")],
    [hf!("-0x1.765bf23a6cp-4"), hf!("0x1.ecbc035c4256ap-48")],
    [hf!("-0x1.6f0d28ae58p-4"), hf!("0x1.4b4641b664613p-44")],
    [hf!("-0x1.60658a9374p-4"), hf!("-0x1.0c3b1dee9c4f8p-44")],
    [hf!("-0x1.590cafdfp-4"), hf!("-0x1.c284f5722abaap-44")],
    [hf!("-0x1.51b073f06p-4"), hf!("-0x1.83f69278e686ap-44")],
    [hf!("-0x1.4a50d3aa1cp-4"), hf!("0x1.f7fe1308973e2p-45")],
    [hf!("-0x1.42edcbea64p-4"), hf!("-0x1.bc0eeea7c9acdp-46")],
    [hf!("-0x1.341d7961bcp-4"), hf!("-0x1.1d0929983761p-44")],
    [hf!("-0x1.2cb0283f5cp-4"), hf!("-0x1.e1ee2ca657021p-44")],
    [hf!("-0x1.253f62f0ap-4"), hf!("-0x1.416f8fb69a701p-44")],
    [hf!("-0x1.1dcb263dbp-4"), hf!("-0x1.9444f5e9e8981p-44")],
    [hf!("-0x1.16536eea38p-4"), hf!("0x1.47c5e768fa309p-46")],
    [hf!("-0x1.0ed839b554p-4"), hf!("0x1.901f46d48abb4p-44")],
    [hf!("-0x1.075983599p-4"), hf!("0x1.b8ecfe4b59987p-44")],
    [hf!("-0x1.f0a30c0118p-5"), hf!("0x1.d599e83368e91p-45")],
    [hf!("-0x1.e19070c278p-5"), hf!("0x1.fea4664629e86p-45")],
    [hf!("-0x1.d276b8adbp-5"), hf!("-0x1.6a423c78a64bp-46")],
    [hf!("-0x1.c355dd092p-5"), hf!("-0x1.f2ccc9abf8388p-45")],
    [hf!("-0x1.b42dd71198p-5"), hf!("0x1.c827ae5d6704cp-46")],
    [hf!("-0x1.a4fe9ffa4p-5"), hf!("0x1.6e584a0402925p-44")],
    [hf!("-0x1.95c830ec9p-5"), hf!("0x1.c148297c5feb8p-45")],
    [hf!("-0x1.868a83084p-5"), hf!("0x1.2623a134ac693p-46")],
    [hf!("-0x1.77458f633p-5"), hf!("0x1.181dce586af09p-44")],
    [hf!("-0x1.58a5bafc9p-5"), hf!("0x1.b2b739570ad39p-45")],
    [hf!("-0x1.494acc34d8p-5"), hf!("-0x1.11c78a56fd247p-45")],
    [hf!("-0x1.39e87b9fe8p-5"), hf!("-0x1.eafd480ad9015p-44")],
    [hf!("-0x1.2a7ec2215p-5"), hf!("0x1.78ce77a9163fep-45")],
    [hf!("-0x1.1b0d98924p-5"), hf!("0x1.3401e9ae889bbp-44")],
    [hf!("-0x1.0b94f7c198p-5"), hf!("0x1.e89896f022783p-45")],
    [hf!("-0x1.f829b0e78p-6"), hf!("-0x1.980267c7e09e4p-45")],
    [hf!("-0x1.d91a66c54p-6"), hf!("-0x1.e61f1658cfb9ap-45")],
    [hf!("-0x1.b9fc027bp-6"), hf!("0x1.b9a010ae6922ap-44")],
    [hf!("-0x1.9ace7551dp-6"), hf!("0x1.d75d97ec7c41p-45")],
    [hf!("-0x1.7b91b07d6p-6"), hf!("0x1.3b955b602ace4p-44")],
    [hf!("-0x1.5c45a51b9p-6"), hf!("0x1.63bb6216d87d8p-45")],
    [hf!("-0x1.3cea44347p-6"), hf!("0x1.6a2c432d6a40bp-44")],
    [hf!("-0x1.1d7f7eb9fp-6"), hf!("0x1.4193a83fcc7a6p-46")],
    [hf!("-0x1.fc0a8b0fcp-7"), hf!("-0x1.f1e7cf6d3a69cp-50")],
    [hf!("-0x1.bcf712c74p-7"), hf!("-0x1.c25e097bd9771p-46")],
    [hf!("-0x1.7dc475f82p-7"), hf!("0x1.eb1245b5da1f5p-44")],
    [hf!("-0x1.3e7295d26p-7"), hf!("0x1.609c1ff29a114p-45")],
    [hf!("-0x1.fe02a6b1p-8"), hf!("-0x1.9e23f0dda40e4p-46")],
    [hf!("-0x1.7ee11ebd8p-8"), hf!("-0x1.749d3c2d23a07p-47")],
    [hf!("-0x1.ff00aa2bp-9"), hf!("-0x1.0bc04a086b56ap-45")],
    [0.0, 0.0],
    [0.0, 0.0],
    [hf!("0x1.809048288p-9"), hf!("0x1.85c0696a70c0cp-45")],
    [hf!("0x1.40c8a7478p-8"), hf!("0x1.e3871df070002p-46")],
    [hf!("0x1.c189cbb1p-8"), hf!("-0x1.d80551258856p-44")],
    [hf!("0x1.2145e939ep-7"), hf!("0x1.e3d1238c4eap-44")],
    [hf!("0x1.61e77e8b6p-7"), hf!("-0x1.8073eeaf8eaf3p-44")],
    [hf!("0x1.a2a9c6c18p-7"), hf!("-0x1.f73bc4d6d3472p-44")],
    [hf!("0x1.e38ce3034p-7"), hf!("-0x1.9de88a3da281ap-44")],
    [hf!("0x1.12487a55p-6"), hf!("0x1.fdbe5fed4b393p-44")],
    [hf!("0x1.32db0ea13p-6"), hf!("0x1.710cb130895fcp-45")],
    [hf!("0x1.537e3f45fp-6"), hf!("0x1.ab259d2d7f253p-45")],
    [hf!("0x1.63d617869p-6"), hf!("0x1.7abf389596542p-47")],
    [hf!("0x1.8492528c9p-6"), hf!("-0x1.aa0ba325a0c34p-45")],
    [hf!("0x1.a55f548c6p-6"), hf!("-0x1.de0709f2d03c9p-45")],
    [hf!("0x1.c63d2ec15p-6"), hf!("-0x1.5439ce030a687p-44")],
    [hf!("0x1.e72bf2814p-6"), hf!("-0x1.8d75149774d47p-45")],
    [hf!("0x1.0415d89e78p-5"), hf!("-0x1.dddc7f461c516p-44")],
    [hf!("0x1.149e3e4008p-5"), hf!("-0x1.2b98a9a4168fdp-44")],
    [hf!("0x1.252f32f8dp-5"), hf!("0x1.83e9ae021b67bp-45")],
    [hf!("0x1.35c8bfaa1p-5"), hf!("0x1.8357d5ef9eb35p-44")],
    [hf!("0x1.3e18c1ca08p-5"), hf!("0x1.748ed3f6e378ep-44")],
    [hf!("0x1.4ebf4334ap-5"), hf!("-0x1.d9150f73be773p-45")],
    [hf!("0x1.5f6e73079p-5"), hf!("-0x1.0485a8012494cp-45")],
    [hf!("0x1.70265a551p-5"), hf!("-0x1.888df11fd5ce7p-45")],
    [hf!("0x1.80e7023d9p-5"), hf!("-0x1.99dc16f28bf45p-44")],
    [hf!("0x1.91b073efd8p-5"), hf!("-0x1.9d7c53f76ca96p-46")],
    [hf!("0x1.9a187b574p-5"), hf!("-0x1.0c22e4ec4d90dp-44")],
    [hf!("0x1.aaef2d0fbp-5"), hf!("0x1.0fc1a353bb42ep-45")],
    [hf!("0x1.bbcebfc69p-5"), hf!("-0x1.7bf868c317c2ap-46")],
    [hf!("0x1.ccb73cddd8p-5"), hf!("0x1.965c36e09f5fep-44")],
    [hf!("0x1.dda8adc68p-5"), hf!("-0x1.1b1ac64d9e42fp-45")],
    [hf!("0x1.e624c4a0b8p-5"), hf!("-0x1.0f25c74676689p-44")],
    [hf!("0x1.f723b518p-5"), hf!("-0x1.d6eb0dd5610d3p-44")],
    [hf!("0x1.0415d89e74p-4"), hf!("0x1.111c05cf1d753p-46")],
    [hf!("0x1.0c9e615ac4p-4"), hf!("0x1.c2da80974d976p-45")],
    [hf!("0x1.10e45b3cbp-4"), hf!("-0x1.7cf69284a3465p-44")],
    [hf!("0x1.1973bd1464p-4"), hf!("0x1.566d154f930b3p-44")],
    [hf!("0x1.2207b5c784p-4"), hf!("0x1.49d8cfc10c7bfp-44")],
    [hf!("0x1.2aa04a447p-4"), hf!("0x1.7a48ba8b1cb41p-44")],
    [hf!("0x1.2eee507b4p-4"), hf!("0x1.8081edd77c86p-47")],
    [hf!("0x1.378dd7f748p-4"), hf!("0x1.7141128f1facap-44")],
    [hf!("0x1.403207b414p-4"), hf!("0x1.6fd84aa8157cp-45")],
    [hf!("0x1.4485e03dbcp-4"), hf!("0x1.fad46e8d26ab7p-44")],
    [hf!("0x1.4d3115d208p-4"), hf!("-0x1.53a2582f4e1efp-48")],
    [hf!("0x1.55e10050ep-4"), hf!("0x1.c1d740c53c72ep-47")],
    [hf!("0x1.5e95a4d978p-4"), hf!("0x1.1cb7ce1d17171p-44")],
    [hf!("0x1.62f1be7d78p-4"), hf!("-0x1.179957ed63c4ep-45")],
    [hf!("0x1.6bad83c188p-4"), hf!("0x1.daf3cc08926aep-47")],
    [hf!("0x1.746e100228p-4"), hf!("-0x1.126d16e1e21d2p-44")],
    [hf!("0x1.78d02263d8p-4"), hf!("0x1.69b5794b69fb7p-47")],
    [hf!("0x1.8197e2f41p-4"), hf!("-0x1.c0fe460d20041p-44")],
    [hf!("0x1.8a6477a91cp-4"), hf!("0x1.c28c0af9bd6dfp-44")],
    [hf!("0x1.8ecc933aecp-4"), hf!("-0x1.22f39be67f7aap-45")],
    [hf!("0x1.97a07024ccp-4"), hf!("-0x1.8bcc1732093cep-48")],
    [hf!("0x1.a0792e9278p-4"), hf!("-0x1.a9ce6c9ad51bfp-47")],
    [hf!("0x1.a4e7640b1cp-4"), hf!("-0x1.e42b6b94407c8p-47")],
    [hf!("0x1.adc77ee5bp-4"), hf!("-0x1.573b209c31904p-44")],
    [hf!("0x1.b23965a53p-4"), hf!("-0x1.ff64eea137079p-49")],
    [hf!("0x1.bb20e936d8p-4"), hf!("-0x1.68ba835459b8ep-44")],
    [hf!("0x1.c40d6425a4p-4"), hf!("0x1.cb1121d1930ddp-44")],
    [hf!("0x1.c885801bc4p-4"), hf!("0x1.646d1c65aacd3p-45")],
    [hf!("0x1.d179788218p-4"), hf!("0x1.36433b5efbeedp-44")],
    [hf!("0x1.d5f556592p-4"), hf!("0x1.0e239cc185469p-44")],
    [hf!("0x1.def0d8d468p-4"), hf!("-0x1.24750412e9a74p-44")],
    [hf!("0x1.e7f1691a34p-4"), hf!("-0x1.2c1c59bc77bfap-44")],
    [hf!("0x1.ec739830ap-4"), hf!("0x1.11fcba80cdd1p-44")],
    [hf!("0x1.f57bc7d9p-4"), hf!("0x1.76a6c9ea8b04ep-46")],
    [hf!("0x1.fa01c9db58p-4"), hf!("-0x1.8f351fa48a73p-47")],
    [hf!("0x1.0188d2ecf6p-3"), hf!("0x1.3f9651cff9dfep-47")],
    [hf!("0x1.03cdc0a51ep-3"), hf!("0x1.81a9cf169fc5cp-44")],
    [hf!("0x1.08598b59e4p-3"), hf!("-0x1.7e5dd7009902cp-45")],
    [hf!("0x1.0aa0691268p-3"), hf!("-0x1.45519d7032129p-44")],
    [hf!("0x1.0f301717dp-3"), hf!("-0x1.e09b441ae86c5p-44")],
    [hf!("0x1.13c2605c3ap-3"), hf!("-0x1.cf5fdd94f6509p-45")],
    [hf!("0x1.160c8024b2p-3"), hf!("0x1.ec2d2a9009e3dp-45")],
    [hf!("0x1.1aa2b7e24p-3"), hf!("-0x1.1ac38dde3b366p-44")],
    [hf!("0x1.1ceed09854p-3"), hf!("-0x1.15c1c39192af9p-44")],
    [hf!("0x1.2188fd9808p-3"), hf!("-0x1.b3a1e7f50c701p-44")],
    [hf!("0x1.23d712a49cp-3"), hf!("0x1.00d238fd3df5cp-46")],
    [hf!("0x1.28753bc11ap-3"), hf!("0x1.7494e359302e6p-44")],
    [hf!("0x1.2ac55095f6p-3"), hf!("-0x1.d3466d0c6c8a8p-46")],
    [hf!("0x1.2f677cbbcp-3"), hf!("0x1.52b302160f40dp-44")],
    [hf!("0x1.31b994d3a4p-3"), hf!("0x1.f098ee3a5081p-44")],
    [hf!("0x1.365fcb015ap-3"), hf!("-0x1.fd3a0afb9691bp-44")],
    [hf!("0x1.38b3e9e028p-3"), hf!("-0x1.70ef0545c17f9p-44")],
    [hf!("0x1.3d5e3126bcp-3"), hf!("0x1.3fb2f85096c4bp-46")],
    [hf!("0x1.3fb45a5992p-3"), hf!("0x1.19713c0cae559p-44")],
    [hf!("0x1.420b32741p-3"), hf!("-0x1.16282c85a0884p-46")],
    [hf!("0x1.46baf0f9f6p-3"), hf!("-0x1.249cd0790841ap-46")],
    [hf!("0x1.4913d8333cp-3"), hf!("-0x1.53e43558124c4p-44")],
    [hf!("0x1.4dc7b897bcp-3"), hf!("0x1.c79b60ae1ff0fp-47")],
    [hf!("0x1.5022b292f6p-3"), hf!("0x1.48a05ff36a25bp-44")],
    [hf!("0x1.54dabc261p-3"), hf!("0x1.746fee5c8d0d8p-45")],
    [hf!("0x1.5737cc9018p-3"), hf!("0x1.9baa7a6b887f6p-44")],
    [hf!("0x1.5bf406b544p-3"), hf!("-0x1.27023eb68981cp-46")],
    [hf!("0x1.5e533144c2p-3"), hf!("-0x1.1ce0bf3b290eap-44")],
    [hf!("0x1.60b3100b0ap-3"), hf!("-0x1.71456c988f814p-44")],
    [hf!("0x1.6574ebe8c2p-3"), hf!("-0x1.98c1d34f0f462p-44")],
    [hf!("0x1.67d6e9d786p-3"), hf!("-0x1.11e8830a706d3p-44")],
    [hf!("0x1.6c9d07d204p-3"), hf!("-0x1.c73fafd9b2dcap-50")],
    [hf!("0x1.6f0128b756p-3"), hf!("0x1.577390d31ef0fp-44")],
    [hf!("0x1.716600c914p-3"), hf!("0x1.51b157cec3838p-49")],
    [hf!("0x1.7631d82936p-3"), hf!("-0x1.5e77dc7c5f3e1p-45")],
    [hf!("0x1.7898d85444p-3"), hf!("0x1.8e67be3dbaf3fp-44")],
    [hf!("0x1.7d6903caf6p-3"), hf!("-0x1.4c06b17c301d7p-45")],
    [hf!("0x1.7fd22ff59ap-3"), hf!("-0x1.58bebf457b7d2p-46")],
    [hf!("0x1.823c16551ap-3"), hf!("0x1.e0ddb9a631e83p-46")],
    [hf!("0x1.871213750ep-3"), hf!("0x1.328eb42f9af75p-44")],
    [hf!("0x1.897e2b17b2p-3"), hf!("-0x1.96b37380cbe9ep-45")],
    [hf!("0x1.8beafeb39p-3"), hf!("-0x1.73d54aae92cd1p-47")],
    [hf!("0x1.90c6db9fccp-3"), hf!("-0x1.935f57718d7cap-46")],
    [hf!("0x1.9335e5d594p-3"), hf!("0x1.3115c3abd47dap-44")],
    [hf!("0x1.95a5adcf7p-3"), hf!("0x1.7f22858a0ff6fp-47")],
    [hf!("0x1.9a8778debap-3"), hf!("0x1.470fa3efec39p-44")],
    [hf!("0x1.9cf97cdcep-3"), hf!("0x1.d862f10c414e3p-44")],
    [hf!("0x1.9f6c40708ap-3"), hf!("-0x1.337d94bcd3f43p-44")],
    [hf!("0x1.a454082e6ap-3"), hf!("0x1.60a77c81f7171p-44")],
    [hf!("0x1.a6c90d44b8p-3"), hf!("-0x1.f63b7f037b0c6p-44")],
    [hf!("0x1.a93ed3c8aep-3"), hf!("-0x1.8724350562169p-45")],
    [hf!("0x1.ae2ca6f672p-3"), hf!("0x1.7a8d5ae54f55p-44")],
    [hf!("0x1.b0a4b48fc2p-3"), hf!("-0x1.2e72d5c3998edp-45")],
    [hf!("0x1.b31d8575bcp-3"), hf!("0x1.c794e562a63cbp-44")],
    [hf!("0x1.b811730b82p-3"), hf!("0x1.e90683b9cd768p-46")],
    [hf!("0x1.ba8c90ae4ap-3"), hf!("0x1.a32e7f44432dap-44")],
    [hf!("0x1.bd087383bep-3"), hf!("-0x1.d4bc4595412b6p-45")],
    [hf!("0x1.c2028ab18p-3"), hf!("-0x1.92e0ee55c7ac6p-45")],
    [hf!("0x1.c480c0005cp-3"), hf!("0x1.9a294d5e44e76p-44")],
    [hf!("0x1.c6ffbc6fp-3"), hf!("0x1.ee138d3a69d43p-44")],
    [hf!("0x1.c97f8079d4p-3"), hf!("0x1.3b161a8c6e6c5p-45")],
    [hf!("0x1.ce816157f2p-3"), hf!("-0x1.9e0aba2099515p-45")],
    [hf!("0x1.d1037f2656p-3"), hf!("-0x1.84a7e75b6f6e4p-47")],
    [hf!("0x1.d38666872p-3"), hf!("-0x1.73650b38932bcp-44")],
    [hf!("0x1.d88e93fb3p-3"), hf!("-0x1.75f280234bf51p-44")],
    [hf!("0x1.db13db0d48p-3"), hf!("0x1.2806a847527e6p-44")],
    [hf!("0x1.dd99edaf6ep-3"), hf!("-0x1.02ec669c756ebp-44")],
    [hf!("0x1.e020cc6236p-3"), hf!("-0x1.52b00adb91424p-45")],
    [hf!("0x1.e530effe72p-3"), hf!("-0x1.fdbdbb13f7c18p-44")],
    [hf!("0x1.e7ba35eb78p-3"), hf!("-0x1.d5eee23793649p-47")],
    [hf!("0x1.ea4449f04ap-3"), hf!("0x1.5e91663732a36p-44")],
    [hf!("0x1.eccf2c8feap-3"), hf!("-0x1.bec63a3e7564p-44")],
    [hf!("0x1.ef5ade4ddp-3"), hf!("-0x1.a211565bb8e11p-51")],
    [hf!("0x1.f474b134ep-3"), hf!("-0x1.bae49f1df7b5ep-44")],
    [hf!("0x1.f702d36778p-3"), hf!("-0x1.0819516673e23p-46")],
    [hf!("0x1.f991c6cb3cp-3"), hf!("-0x1.90d04cd7cc834p-44")],
    [hf!("0x1.fc218be62p-3"), hf!("0x1.4bba46f1cf6ap-44")],
    [hf!("0x1.00a1c6addap-2"), hf!("0x1.1cd8d688b9e18p-44")],
    [hf!("0x1.01eae5626cp-2"), hf!("0x1.a43dcfade85aep-44")],
    [hf!("0x1.03346e0106p-2"), hf!("0x1.89ff8a966395cp-48")],
    [hf!("0x1.047e60cde8p-2"), hf!("0x1.dbdf10d397f3cp-45")],
    [hf!("0x1.05c8be0d96p-2"), hf!("0x1.ad0f1c77ccb58p-45")],
    [hf!("0x1.085eb8f8aep-2"), hf!("0x1.e5d513f45fe7bp-44")],
    [hf!("0x1.09aa572e6cp-2"), hf!("0x1.b50a1e1734342p-44")],
    [hf!("0x1.0af660eb9ep-2"), hf!("0x1.3c7c3f528d80ap-45")],
    [hf!("0x1.0c42d67616p-2"), hf!("0x1.7188b163ceae9p-45")],
    [hf!("0x1.0d8fb813ebp-2"), hf!("0x1.ee8c88753fa35p-46")],
    [hf!("0x1.102ac0a35dp-2"), hf!("-0x1.f1fbddfdfd686p-45")],
    [hf!("0x1.1178e8227ep-2"), hf!("0x1.1ef78ce2d07f2p-44")],
    [hf!("0x1.12c77cd007p-2"), hf!("0x1.3b2948a11f797p-46")],
    [hf!("0x1.14167ef367p-2"), hf!("0x1.e0c07824daaf5p-44")],
    [hf!("0x1.1565eed456p-2"), hf!("-0x1.e75adfb6aba25p-49")],
    [hf!("0x1.16b5ccbadp-2"), hf!("-0x1.23299042d74bfp-44")],
    [hf!("0x1.1956d3b9bcp-2"), hf!("0x1.7d2f73ad1aa14p-45")],
    [hf!("0x1.1aa7fd638dp-2"), hf!("0x1.9f60a9616f7ap-45")],
    [hf!("0x1.1bf99635a7p-2"), hf!("-0x1.1ac89575c2125p-44")],
    [hf!("0x1.1d4b9e796cp-2"), hf!("0x1.22a667c42e56dp-45")],
    [hf!("0x1.1e9e16788ap-2"), hf!("-0x1.82eaed3c8b65ep-44")],
    [hf!("0x1.1ff0fe7cf4p-2"), hf!("0x1.e9d5b513ff0c1p-44")],
    [hf!("0x1.214456d0ecp-2"), hf!("-0x1.caf0428b728a3p-44")],
    [hf!("0x1.23ec5991ecp-2"), hf!("-0x1.6dbe448a2e522p-44")],
    [hf!("0x1.25410494e5p-2"), hf!("0x1.b1d7ac0ef77f2p-44")],
    [hf!("0x1.269621134ep-2"), hf!("-0x1.1b61f10522625p-44")],
    [hf!("0x1.27ebaf58d9p-2"), hf!("-0x1.b198800b4bda7p-45")],
    [hf!("0x1.2941afb187p-2"), hf!("-0x1.210c2b730e28bp-44")],
    [hf!("0x1.2a982269a4p-2"), hf!("-0x1.2058e557285cfp-45")],
    [hf!("0x1.2bef07cdc9p-2"), hf!("0x1.a9cfa4a5004f4p-45")],
    [hf!("0x1.2d46602addp-2"), hf!("-0x1.88d0ddcd54196p-45")],
    [hf!("0x1.2ff66b04ebp-2"), hf!("-0x1.8aed2541e6e2ep-44")],
    [hf!("0x1.314f1e1d36p-2"), hf!("-0x1.8e27ad3213cb8p-45")],
    [hf!("0x1.32a8456512p-2"), hf!("0x1.4f928139af5d6p-47")],
    [hf!("0x1.3401e12aedp-2"), hf!("-0x1.17c73556e291dp-44")],
    [hf!("0x1.355bf1bd83p-2"), hf!("-0x1.ba99b8964f0e8p-45")],
    [hf!("0x1.36b6776be1p-2"), hf!("0x1.16ecdb0f177c8p-46")],
    [hf!("0x1.3811728565p-2"), hf!("-0x1.a71e493a0702bp-45")],
    [hf!("0x1.396ce359bcp-2"), hf!("-0x1.5839c5663663dp-47")],
    [hf!("0x1.3ac8ca38e6p-2"), hf!("-0x1.d0befbc02be4ap-45")],
    [hf!("0x1.3c25277333p-2"), hf!("0x1.83b54b606bd5cp-46")],
    [hf!("0x1.3d81fb5947p-2"), hf!("-0x1.22c7c2a9d37a4p-45")],
    [hf!("0x1.3edf463c17p-2"), hf!("-0x1.f067c297f2c3fp-44")],
    [hf!("0x1.419b423d5fp-2"), hf!("-0x1.ce379226de3ecp-44")],
    [hf!("0x1.42f9f3ff62p-2"), hf!("0x1.906440f7d3354p-44")],
    [hf!("0x1.44591e053ap-2"), hf!("-0x1.6e95892923d88p-47")],
    [hf!("0x1.45b8c0a17ep-2"), hf!("-0x1.d9120e7d0a853p-47")],
    [hf!("0x1.4718dc271cp-2"), hf!("0x1.06c18fb4c14c5p-44")],
    [hf!("0x1.487970e958p-2"), hf!("0x1.dc1b8465cf25fp-44")],
    [hf!("0x1.49da7f3bccp-2"), hf!("0x1.07b334daf4b9ap-44")],
    [hf!("0x1.4b3c077268p-2"), hf!("-0x1.65b4681052b9fp-46")],
    [hf!("0x1.4c9e09e173p-2"), hf!("-0x1.e20891b0ad8a4p-45")],
    [hf!("0x1.4e0086dd8cp-2"), hf!("-0x1.4d692a1e44788p-44")],
    [hf!("0x1.4f637ebbaap-2"), hf!("-0x1.fc158cb3124b9p-44")],
    [hf!("0x1.50c6f1d11cp-2"), hf!("-0x1.a0e6b7e827c2cp-44")],
    [hf!("0x1.522ae0738ap-2"), hf!("0x1.ebe708164c759p-45")],
    [hf!("0x1.538f4af8f7p-2"), hf!("0x1.7ec02e45547cep-45")],
    [hf!("0x1.54f431b7bep-2"), hf!("0x1.a8954c0910952p-46")],
    [hf!("0x1.5659950695p-2"), hf!("0x1.4c5fd2badc774p-46")],
    [hf!("0x1.57bf753c8dp-2"), hf!("0x1.fadedee5d40efp-46")],
    [hf!("0x1.5925d2b113p-2"), hf!("-0x1.69bf5a7a56f34p-44")],
    [hf!("0x1.5a8cadbbeep-2"), hf!("-0x1.7c79b0af7ecf8p-48")],
    [hf!("0x1.5bf406b544p-2"), hf!("-0x1.27023eb68981cp-45")],
    [hf!("0x1.5d5bddf596p-2"), hf!("-0x1.a0b2a08a465dcp-47")],
    [hf!("0x1.5ec433d5c3p-2"), hf!("0x1.6b71a1229d17fp-44")],
    [hf!("0x1.602d08af09p-2"), hf!("0x1.ebe9176df3f65p-46")],
    [hf!("0x1.61965cdb03p-2"), hf!("-0x1.f08ad603c488ep-45")],
    [hf!("0x1.630030b3abp-2"), hf!("-0x1.db623e731aep-45")],
];

const LOG_INVERSE_2: [Dint; 240] = [
    Dint { hi: 0x8000000000000000, lo: 0x0, ex: 1, sgn: 0x0 },
    Dint { hi: 0xfe03f80fe03f80ff, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xfc0fc0fc0fc0fc10, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xfa232cf252138ac0, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xf83e0f83e0f83e10, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xf6603d980f6603da, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xf4898d5f85bb3951, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xf2b9d6480f2b9d65, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xf0f0f0f0f0f0f0f1, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xef2eb71fc4345239, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xed7303b5cc0ed731, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xebbdb2a5c1619c8c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xea0ea0ea0ea0ea0f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe865ac7b7603a197, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe6c2b4481cd8568a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe525982af70c880f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe38e38e38e38e38f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe1fc780e1fc780e2, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xe070381c0e070382, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xdee95c4ca037ba58, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xdd67c8a60dd67c8b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xdbeb61eed19c5958, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xda740da740da740e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd901b2036406c80e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd79435e50d79435f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd62b80d62b80d62c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd4c77b03531dec0e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd3680d3680d3680e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd20d20d20d20d20e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xd0b69fcbd2580d0c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xcf6474a8819ec8ea, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xce168a7725080ce2, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xcccccccccccccccd, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xcb8727c065c393e1, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xca4587e6b74f032a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc907da4e871146ad, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc7ce0c7ce0c7ce0d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc6980c6980c6980d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc565c87b5f9d4d1c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc4372f855d824ca6, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc30c30c30c30c30d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc1e4bbd595f6e948, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xc0c0c0c0c0c0c0c1, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xbfa02fe80bfa02ff, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xbe82fa0be82fa0bf, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xbd69104707661aa3, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xbc52640bc52640bd, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xbb3ee721a54d880c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xba2e8ba2e8ba2e8c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb92143fa36f5e02f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb81702e05c0b8171, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb70fbb5a19be3659, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb60b60b60b60b60c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb509e68a9b948220, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb40b40b40b40b40c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb30f63528917c80c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb21642c8590b2165, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb11fd3b80b11fd3c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xb02c0b02c0b02c0c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xaf3addc680af3ade, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xae4c415c9882b932, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xad602b580ad602b6, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xac7691840ac76919, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xab8f69e28359cd12, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xaaaaaaaaaaaaaaab, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa9c84a47a07f5638, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa8e83f5717c0a8e9, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa80a80a80a80a80b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa72f05397829cbc2, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa655c4392d7b73a8, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa57eb50295fad40b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa4a9cf1d96833752, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa3d70a3d70a3d70b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa3065e3fae7cd0e1, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa237c32b16cfd773, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa16b312ea8fc377d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xa0a0a0a0a0a0a0a1, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9fd809fd809fd80a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9f1165e7254813e3, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9e4cad23dd5f3a21, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9d89d89d89d89d8a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9cc8e160c3fb19b9, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9c09c09c09c09c0a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9b4c6f9ef03a3caa, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9a90e7d95bc609aa, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x99d722dabde58f07, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x991f1a515885fb38, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9868c809868c8099, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x97b425ed097b425f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x97012e025c04b80a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x964fda6c0964fda7, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x95a02568095a0257, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x94f2094f2094f20a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x9445809445809446, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x939a85c40939a85d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x92f113840497889d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x924924924924924a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x91a2b3c4d5e6f80a, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x90fdbc090fdbc091, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x905a38633e06c43b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8fb823ee08fb823f, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8f1779d9fdc3a219, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8e78356d1408e784, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8dda520237694809, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8d3dcb08d3dcb08e, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8ca29c046514e024, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8c08c08c08c08c09, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8b70344a139bc75b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8ad8f2fba9386823, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8a42f8705669db47, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x89ae4089ae4089af, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x891ac73ae9819b51, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8888888888888889, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x87f78087f78087f8, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8767ab5f34e47ef2, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x86d905447a34acc7, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x864b8a7de6d1d609, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x85bf37612cee3c9b, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8534085340853409, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x84a9f9c8084a9f9d, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8421084210842109, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x839930523fbe3368, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x83126e978d4fdf3c, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x828cbfbeb9a020a4, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8208208208208209, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x81848da8faf0d278, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8102040810204082, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    Dint { hi: 0xff00ff00ff00ff02, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xfe03f80fe03f80ff, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xfd08e5500fd08e56, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xfc0fc0fc0fc0fc11, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xfb18856506ddaba7, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xfa232cf252138ac1, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf92fb2211855a866, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf83e0f83e0f83e11, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf74e3fc22c700f76, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf6603d980f6603db, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf57403d5d00f5741, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf4898d5f85bb3951, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf3a0d52cba872337, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf2b9d6480f2b9d66, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf1d48bcee0d399fb, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf0f0f0f0f0f0f0f2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xf00f00f00f00f010, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xef2eb71fc4345239, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xee500ee500ee5010, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xed7303b5cc0ed731, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xec979118f3fc4da3, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xebbdb2a5c1619c8d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xeae56403ab959010, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xea0ea0ea0ea0ea10, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe939651fe2d8d35d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe865ac7b7603a198, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe79372e225fe30da, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe6c2b4481cd8568a, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe5f36cb00e5f36cc, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe525982af70c880f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe45932d7dc52100f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe38e38e38e38e38f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe2c4a6886a4c2e11, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe1fc780e1fc780e3, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe135a9c97500e137, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xe070381c0e070383, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdfac1f74346c5760, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdee95c4ca037ba58, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xde27eb2c41f3d9d2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdd67c8a60dd67c8b, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdca8f158c7f91ab9, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdbeb61eed19c5959, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xdb2f171df770291a, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xda740da740da740f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd9ba4256c0366e92, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd901b2036406c80f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd84a598ec9151f44, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd79435e50d79435f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd6df43fca482f00e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd62b80d62b80d62d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd578e97c3f5fe552, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd4c77b03531dec0e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd4173289870ac52f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd3680d3680d3680e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd2ba083b445250ac, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd20d20d20d20d20e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd161543e28e50275, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd0b69fcbd2580d0c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xd00d00d00d00d00e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcf6474a8819ec8ea, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcebcf8bb5b4169cc, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xce168a7725080ce2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcd712752a886d243, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xccccccccccccccce, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcc29786c7607f9a0, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcb8727c065c393e1, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xcae5d85f1bbd6c96, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xca4587e6b74f032a, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc9a633fcd967300e, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc907da4e871146ae, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc86a78900c86a78a, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc7ce0c7ce0c7ce0d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc73293d789b9f839, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc6980c6980c6980d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc5fe740317f9d00d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc565c87b5f9d4d1d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc4ce07b00c4ce07c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc4372f855d824ca7, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc3a13de60495c774, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc30c30c30c30c30d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc2780613c0309e03, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc1e4bbd595f6e948, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc152500c152500c2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc0c0c0c0c0c0c0c2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xc0300c0300c0300d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbfa02fe80bfa0300, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbf112a8ad278e8de, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbe82fa0be82fa0c0, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbdf59c91700bdf5b, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbd69104707661aa4, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbcdd535db1cc5b7c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbc52640bc52640bd, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbbc8408cd63069a2, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbb3ee721a54d880d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xbab656100bab6562, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xba2e8ba2e8ba2e8d, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb9a7862a0ff46589, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb92143fa36f5e02f, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb89bc36ce3e0453b, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb81702e05c0b8171, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb79300b79300b794, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb70fbb5a19be365a, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb68d31340e4307d9, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb60b60b60b60b60c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb58a485518d1e7e5, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb509e68a9b948220, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb48a39d44685fe98, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb40b40b40b40b40c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb38cf9b00b38cf9c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb30f63528917c80c, lo: 0x0, ex: -1, sgn: 0x0 },
    Dint { hi: 0xb2927c29da5519d0, lo: 0x0, ex: -1, sgn: 0x0 },
];

const LOG_LOG_INV_2: [Dint; 240] = [
    Dint { hi: 0xb17217f7d1cf79ab, lo: 0xc9e3b39803f2f6af, ex: -1, sgn: 0x1 },
    Dint { hi: 0xaf74155120c9011d, lo: 0x46d235ee63073dc, ex: -1, sgn: 0x1 },
    Dint { hi: 0xad7a02e1b24efd32, lo: 0x160864fd949b4bd3, ex: -1, sgn: 0x1 },
    Dint { hi: 0xab83d135dc633301, lo: 0xffe6607ba902ef3b, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa991713433c2b999, lo: 0xba4aea614d05700, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa7a2d41ad270c9d7, lo: 0xcd362382a7688479, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa5b7eb7cb860fb89, lo: 0x7b6a62a0dec6e072, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa3d0a93f45169a4b, lo: 0x9594fab088c0d64, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa1ecff97c91e267b, lo: 0x1b7efae08e597e16, ex: -1, sgn: 0x1 },
    Dint { hi: 0xa00ce1092e5498c4, lo: 0x69879c5a30cd1241, ex: -1, sgn: 0x1 },
    Dint { hi: 0x9e304061b5fda91a, lo: 0x4603d87b6df81ac, ex: -1, sgn: 0x1 },
    Dint { hi: 0x9c5710b8cbb73a42, lo: 0xaa554b2dd4619e63, ex: -1, sgn: 0x1 },
    Dint { hi: 0x9a81456cec642e10, lo: 0x4d49f9aaea3cb5e0, ex: -1, sgn: 0x1 },
    Dint { hi: 0x98aed221a03458b6, lo: 0x732f89321647b358, ex: -1, sgn: 0x1 },
    Dint { hi: 0x96dfaabd86fa1647, lo: 0xd61188fbc94e2f14, ex: -1, sgn: 0x1 },
    Dint { hi: 0x9513c36876083696, lo: 0xb5cbc416a2418011, ex: -1, sgn: 0x1 },
    Dint { hi: 0x934b1089a6dc93c2, lo: 0xbf5bb3b60554e151, ex: -1, sgn: 0x1 },
    Dint { hi: 0x918586c5f5e4bf01, lo: 0x9f92199ed1a4bab0, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8fc31afe30b2c6de, lo: 0xe300bf167e95da66, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8e03c24d7300395a, lo: 0xcddae1ccce247837, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8c47720791e53314, lo: 0x762ad19415fe25a5, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8a8e1fb794b09134, lo: 0x9eb628dba173c82d, ex: -1, sgn: 0x1 },
    Dint { hi: 0x88d7c11e3ad53cdc, lo: 0x8a3111a707b6de2c, ex: -1, sgn: 0x1 },
    Dint { hi: 0x87244c308e670a66, lo: 0x85e005d06dbfa8f7, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8573b71682a7d21b, lo: 0xb21f9f89c1ab80b2, ex: -1, sgn: 0x1 },
    Dint { hi: 0x83c5f8299e2b4091, lo: 0xb8f6fafe8fbb68b8, ex: -1, sgn: 0x1 },
    Dint { hi: 0x821b05f3b01d6774, lo: 0xdb0d58c3f7e2ea1e, ex: -1, sgn: 0x1 },
    Dint { hi: 0x8072d72d903d588c, lo: 0x7dd1b09c70c40109, ex: -1, sgn: 0x1 },
    Dint { hi: 0xfd9ac57bd2442180, lo: 0xaf05924d258c14c4, ex: -2, sgn: 0x1 },
    Dint { hi: 0xfa553f7018c966f4, lo: 0x2780a545a1b54dce, ex: -2, sgn: 0x1 },
    Dint { hi: 0xf7150ab5a09f27f6, lo: 0xa470250d40ebe8e, ex: -2, sgn: 0x1 },
    Dint { hi: 0xf3da161eed6b9ab1, lo: 0x248d42f78d3e65d2, ex: -2, sgn: 0x1 },
    Dint { hi: 0xf0a450d139366ca7, lo: 0x7c66eb6408ff6432, ex: -2, sgn: 0x1 },
    Dint { hi: 0xed73aa4264b0adeb, lo: 0x5391cf4b33e42996, ex: -2, sgn: 0x1 },
    Dint { hi: 0xea481236f7d35bb2, lo: 0x39a767a80d6d97e6, ex: -2, sgn: 0x1 },
    Dint { hi: 0xe72178c0323a1a0f, lo: 0xcc4e1653e71d9973, ex: -2, sgn: 0x1 },
    Dint { hi: 0xe3ffce3a2aa64923, lo: 0x8eadb651b49ac539, ex: -2, sgn: 0x1 },
    Dint { hi: 0xe0e30349fd1cec82, lo: 0x3e8e1802aba24d5, ex: -2, sgn: 0x1 },
    Dint { hi: 0xddcb08dc0717d85c, lo: 0x940a666c87842842, ex: -2, sgn: 0x1 },
    Dint { hi: 0xdab7d02231484a93, lo: 0xbec20cca6efe2ac4, ex: -2, sgn: 0x1 },
    Dint { hi: 0xd7a94a92466e833c, lo: 0xcd88bba7d0cee8df, ex: -2, sgn: 0x1 },
    Dint { hi: 0xd49f69e456cf1b7b, lo: 0x7f53bd2e406e66e6, ex: -2, sgn: 0x1 },
    Dint { hi: 0xd19a201127d3c646, lo: 0x279d79f51dcc7301, ex: -2, sgn: 0x1 },
    Dint { hi: 0xce995f50af69d863, lo: 0x432f3f4f861ad6a8, ex: -2, sgn: 0x1 },
    Dint { hi: 0xcb9d1a189ab56e77, lo: 0x7d7e9307c70c0667, ex: -2, sgn: 0x1 },
    Dint { hi: 0xc8a5431adfb44ca6, lo: 0x48ce7c1a75e341a, ex: -2, sgn: 0x1 },
    Dint { hi: 0xc5b1cd44596fa51f, lo: 0xf218fb8f9f9ef27f, ex: -2, sgn: 0x1 },
    Dint { hi: 0xc2c2abbb6e5fd570, lo: 0x3337789d592e296, ex: -2, sgn: 0x1 },
    Dint { hi: 0xbfd7d1dec0a8df70, lo: 0x37eda996244bccaf, ex: -2, sgn: 0x1 },
    Dint { hi: 0xbcf13343e7d9ec7f, lo: 0x2afd17781bb3afea, ex: -2, sgn: 0x1 },
    Dint { hi: 0xba0ec3b633dd8b0b, lo: 0x91dc60b2b059a609, ex: -2, sgn: 0x1 },
    Dint { hi: 0xb730773578cb90b3, lo: 0xaa1116c3466beb6c, ex: -2, sgn: 0x1 },
    Dint { hi: 0xb45641f4e350a0d4, lo: 0xe756eba00bc33976, ex: -2, sgn: 0x1 },
    Dint { hi: 0xb1801859d56249de, lo: 0x98ce51fff99479cb, ex: -2, sgn: 0x1 },
    Dint { hi: 0xaeadeefacaf97d37, lo: 0x9dd6e688ebb13b01, ex: -2, sgn: 0x1 },
    Dint { hi: 0xabdfba9e468fd6f9, lo: 0x472ea07749ce6bd1, ex: -2, sgn: 0x1 },
    Dint { hi: 0xa9157039c51ebe72, lo: 0xe164c759686a2207, ex: -2, sgn: 0x1 },
    Dint { hi: 0xa64f04f0b961df78, lo: 0x54f5275c2d15c21e, ex: -2, sgn: 0x1 },
    Dint { hi: 0xa38c6e138e20d834, lo: 0xd698298adddd7f30, ex: -2, sgn: 0x1 },
    Dint { hi: 0xa0cda11eaf46390e, lo: 0x632438273918db7d, ex: -2, sgn: 0x1 },
    Dint { hi: 0x9e1293b9998c1dad, lo: 0x3b035eae273a855c, ex: -2, sgn: 0x1 },
    Dint { hi: 0x9b5b3bb5f088b768, lo: 0x5078bbe3d392be24, ex: -2, sgn: 0x1 },
    Dint { hi: 0x98a78f0e9ae71d87, lo: 0x64dec34784707838, ex: -2, sgn: 0x1 },
    Dint { hi: 0x95f783e6e49a9cfc, lo: 0x25004f3ef063312, ex: -2, sgn: 0x1 },
    Dint { hi: 0x934b1089a6dc93c2, lo: 0xdf5bb3b60554e151, ex: -2, sgn: 0x1 },
    Dint { hi: 0x90a22b6875c6a1f8, lo: 0x8e91aeba609c8876, ex: -2, sgn: 0x1 },
    Dint { hi: 0x8dfccb1ad35ca6ef, lo: 0x9947bdb6ddcaf59a, ex: -2, sgn: 0x1 },
    Dint { hi: 0x8b5ae65d67db9acf, lo: 0x7ba5168126a58b99, ex: -2, sgn: 0x1 },
    Dint { hi: 0x88bc74113f23def3, lo: 0xbc5a0fe396f40f1c, ex: -2, sgn: 0x1 },
    Dint { hi: 0x86216b3b0b17188c, lo: 0x363ceae88f720f1d, ex: -2, sgn: 0x1 },
    Dint { hi: 0x8389c3026ac3139d, lo: 0x6adda9d2270fa1f3, ex: -2, sgn: 0x1 },
    Dint { hi: 0x80f572b1363487bc, lo: 0xedbd0b5b3479d5f2, ex: -2, sgn: 0x1 },
    Dint { hi: 0xfcc8e3659d9bcbf1, lo: 0x8a0cdf301431b60b, ex: -3, sgn: 0x1 },
    Dint { hi: 0xf7ad6f26e7ff2efc, lo: 0x9cd2238f75f969ad, ex: -3, sgn: 0x1 },
    Dint { hi: 0xf29877ff38809097, lo: 0x2b020fa1820c948d, ex: -3, sgn: 0x1 },
    Dint { hi: 0xed89ed86a44a01ab, lo: 0x9d49f96cb88317a, ex: -3, sgn: 0x1 },
    Dint { hi: 0xe881bf932af3dac3, lo: 0x2524848e3443e03f, ex: -3, sgn: 0x1 },
    Dint { hi: 0xe37fde37807b84e3, lo: 0x5e9a750b6b68781c, ex: -3, sgn: 0x1 },
    Dint { hi: 0xde8439c1dec5687c, lo: 0x9d57da945b5d0aa6, ex: -3, sgn: 0x1 },
    Dint { hi: 0xd98ec2bade71e53e, lo: 0xd0a98f2ad65bee96, ex: -3, sgn: 0x1 },
    Dint { hi: 0xd49f69e456cf1b7a, lo: 0x5f53bd2e406e66e7, ex: -3, sgn: 0x1 },
    Dint { hi: 0xcfb6203844b3209b, lo: 0x18cb02f33f79c16b, ex: -3, sgn: 0x1 },
    Dint { hi: 0xcad2d6e7b80bf915, lo: 0xcc507fb7a3d0bf69, ex: -3, sgn: 0x1 },
    Dint { hi: 0xc5f57f59c7f46156, lo: 0x9a8b6997a402bf30, ex: -3, sgn: 0x1 },
    Dint { hi: 0xc11e0b2a8d1e0de1, lo: 0xda631e830fd308fe, ex: -3, sgn: 0x1 },
    Dint { hi: 0xbc4c6c2a226399f6, lo: 0x276ebcfb2016a433, ex: -3, sgn: 0x1 },
    Dint { hi: 0xb780945bab55dcea, lo: 0xb4c7bc3d32750fd9, ex: -3, sgn: 0x1 },
    Dint { hi: 0xb2ba75f46099cf8f, lo: 0x243c2e77904afa76, ex: -3, sgn: 0x1 },
    Dint { hi: 0xadfa035aa1ed8fdd, lo: 0x549767e410316d2b, ex: -3, sgn: 0x1 },
    Dint { hi: 0xa93f2f250dac67d5, lo: 0x9ad2fb8d48054add, ex: -3, sgn: 0x1 },
    Dint { hi: 0xa489ec199dab06f4, lo: 0x59fb6cf0ecb411b7, ex: -3, sgn: 0x1 },
    Dint { hi: 0x9fda2d2cc9465c52, lo: 0x6b2b9565f5355180, ex: -3, sgn: 0x1 },
    Dint { hi: 0x9b2fe580ac80b182, lo: 0x11a5b944aca8705, ex: -3, sgn: 0x1 },
    Dint { hi: 0x968b08643409ceb9, lo: 0xd5c0da506a088482, ex: -3, sgn: 0x1 },
    Dint { hi: 0x91eb89524e100d28, lo: 0xbfd3df5c52d67e77, ex: -3, sgn: 0x1 },
    Dint { hi: 0x8d515bf11fb94f22, lo: 0xa0713268840cbcbb, ex: -3, sgn: 0x1 },
    Dint { hi: 0x88bc74113f23def7, lo: 0x9c5a0fe396f40f19, ex: -3, sgn: 0x1 },
    Dint { hi: 0x842cc5acf1d0344b, lo: 0x6fecdfa819b96092, ex: -3, sgn: 0x1 },
    Dint { hi: 0xff4489cedeab2ca6, lo: 0xe17bd40d8d9291ec, ex: -4, sgn: 0x1 },
    Dint { hi: 0xf639cc185088fe62, lo: 0x5066e87f2c0f733d, ex: -4, sgn: 0x1 },
    Dint { hi: 0xed393b1c22351281, lo: 0xff4e2e660317d55f, ex: -4, sgn: 0x1 },
    Dint { hi: 0xe442c00de2591b4c, lo: 0xe96ab34ce0bccd10, ex: -4, sgn: 0x1 },
    Dint { hi: 0xdb56446d6ad8df09, lo: 0x28112e35a60e636f, ex: -4, sgn: 0x1 },
    Dint { hi: 0xd273b2058de1bd4b, lo: 0x36bbf837b4d320c6, ex: -4, sgn: 0x1 },
    Dint { hi: 0xc99af2eaca4c457b, lo: 0xeaf51f66692844b2, ex: -4, sgn: 0x1 },
    Dint { hi: 0xc0cbf17a071f80e9, lo: 0x396ffdf76a147cc2, ex: -4, sgn: 0x1 },
    Dint { hi: 0xb8069857560707a7, lo: 0xa677b4c8bec22e0, ex: -4, sgn: 0x1 },
    Dint { hi: 0xaf4ad26cbc8e5bef, lo: 0x9e8b8b88a14ff0c9, ex: -4, sgn: 0x1 },
    Dint { hi: 0xa6988ae903f562f1, lo: 0x7e858f08597b3a68, ex: -4, sgn: 0x1 },
    Dint { hi: 0x9defad3e8f732186, lo: 0x476d3b5b45f6ca02, ex: -4, sgn: 0x1 },
    Dint { hi: 0x9550252238bd2468, lo: 0x658e5a0b811c596d, ex: -4, sgn: 0x1 },
    Dint { hi: 0x8cb9de8a32ab3694, lo: 0x97c9859530a4514c, ex: -4, sgn: 0x1 },
    Dint { hi: 0x842cc5acf1d0344c, lo: 0x1fecdfa819b96094, ex: -4, sgn: 0x1 },
    Dint { hi: 0xf7518e0035c3dd92, lo: 0x606d89093278a931, ex: -5, sgn: 0x1 },
    Dint { hi: 0xe65b9e6eed965c4f, lo: 0x609f5fe2058d5ff2, ex: -5, sgn: 0x1 },
    Dint { hi: 0xd5779687d887e0ee, lo: 0x49dda17056e45ebb, ex: -5, sgn: 0x1 },
    Dint { hi: 0xc4a550a4fd9a19bb, lo: 0x3e97660a23cc5402, ex: -5, sgn: 0x1 },
    Dint { hi: 0xb3e4a796a5dac213, lo: 0x7cca0bcc06c2f8e, ex: -5, sgn: 0x1 },
    Dint { hi: 0xa33576a16f1f4c79, lo: 0x121016bd904dc95a, ex: -5, sgn: 0x1 },
    Dint { hi: 0x9297997c68c1f4e6, lo: 0x610db3d4dd423bc9, ex: -5, sgn: 0x1 },
    Dint { hi: 0x820aec4f3a222397, lo: 0xb9e3aea6c444eef6, ex: -5, sgn: 0x1 },
    Dint { hi: 0xe31e9760a5578c6d, lo: 0xf9eb2f284f31c35a, ex: -6, sgn: 0x1 },
    Dint { hi: 0xc24929464655f482, lo: 0xda5f3cc0b3251da6, ex: -6, sgn: 0x1 },
    Dint { hi: 0xa195492cc0660519, lo: 0x4a18dff7cdb4ae33, ex: -6, sgn: 0x1 },
    Dint { hi: 0x8102b2c49ac23a86, lo: 0x91d082dce3ddcd08, ex: -6, sgn: 0x1 },
    Dint { hi: 0xc122451c45155150, lo: 0xb16137f09a002b0e, ex: -7, sgn: 0x1 },
    Dint { hi: 0x8080abac46f389c4, lo: 0x662d417ced0079c9, ex: -7, sgn: 0x1 },
    Dint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x0 },
    Dint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x0 },
    Dint { hi: 0xff805515885e014e, lo: 0x435ab4da6a5bb50f, ex: -9, sgn: 0x0 },
    Dint { hi: 0xff015358833c4762, lo: 0xbb481c8ee1416999, ex: -8, sgn: 0x0 },
    Dint { hi: 0xbee23afc0853b6a8, lo: 0xa89782c20df350c2, ex: -7, sgn: 0x0 },
    Dint { hi: 0xfe054587e01f1e2b, lo: 0xf6d3a69bd5eab72f, ex: -7, sgn: 0x0 },
    Dint { hi: 0x9e75221a352ba751, lo: 0x452b7ea62f2198ea, ex: -6, sgn: 0x0 },
    Dint { hi: 0xbdc8d83ead88d518, lo: 0x7faa638b5e00ee90, ex: -6, sgn: 0x0 },
    Dint { hi: 0xdcfe013d7c8cbfc5, lo: 0x632dbac46f30d009, ex: -6, sgn: 0x0 },
    Dint { hi: 0xfc14d873c1980236, lo: 0xc7e09e3de453f5fc, ex: -6, sgn: 0x0 },
    Dint { hi: 0x8d86cc491ecbfe03, lo: 0xf1776453b7e82558, ex: -5, sgn: 0x0 },
    Dint { hi: 0x9cf43dcff5eafd2f, lo: 0x2ad90155c8a7236a, ex: -5, sgn: 0x0 },
    Dint { hi: 0xac52dd7e4726a456, lo: 0xa47a963a91bb3018, ex: -5, sgn: 0x0 },
    Dint { hi: 0xbba2c7b196e7e224, lo: 0xe7950f7252c163cf, ex: -5, sgn: 0x0 },
    Dint { hi: 0xcae41876471f5bde, lo: 0x91d00a417e330f8e, ex: -5, sgn: 0x0 },
    Dint { hi: 0xda16eb88cb8df5fb, lo: 0x28a63ecfb66e94c0, ex: -5, sgn: 0x0 },
    Dint { hi: 0xe93b5c56d85a9083, lo: 0xce2992bfea38e76b, ex: -5, sgn: 0x0 },
    Dint { hi: 0xf85186008b1532f9, lo: 0xe64b8b7759978998, ex: -5, sgn: 0x0 },
    Dint { hi: 0x83acc1acc7238978, lo: 0x5a5333c45b7f442e, ex: -4, sgn: 0x0 },
    Dint { hi: 0x8b29b7751bd7073b, lo: 0x2e0b9ee992f2372, ex: -4, sgn: 0x0 },
    Dint { hi: 0x929fb17850a0b7be, lo: 0x5b4d3807660516a4, ex: -4, sgn: 0x0 },
    Dint { hi: 0x9a0ebcb0de8e848e, lo: 0x2c1bb082689ba814, ex: -4, sgn: 0x0 },
    Dint { hi: 0xa176e5f5323781d2, lo: 0xdcf935996c92e8d4, ex: -4, sgn: 0x0 },
    Dint { hi: 0xa8d839f830c1fb40, lo: 0x4c7343517c8ac264, ex: -4, sgn: 0x0 },
    Dint { hi: 0xb032c549ba861d83, lo: 0x774e27bc92ce3373, ex: -4, sgn: 0x0 },
    Dint { hi: 0xb78694572b5a5cd3, lo: 0x24cdcf68cdb2067c, ex: -4, sgn: 0x0 },
    Dint { hi: 0xbed3b36bd8966419, lo: 0x7c0644d7d9ed08b4, ex: -4, sgn: 0x0 },
    Dint { hi: 0xc61a2eb18cd907a1, lo: 0xe5a1532f6d5a1ac1, ex: -4, sgn: 0x0 },
    Dint { hi: 0xcd5a1231019d66d7, lo: 0x761e3e7b171e44b2, ex: -4, sgn: 0x0 },
    Dint { hi: 0xd49369d256ab1b1f, lo: 0x9e9154e1d5263cda, ex: -4, sgn: 0x0 },
    Dint { hi: 0xdbc6415d876d0839, lo: 0x3e33c0c9f8824f54, ex: -4, sgn: 0x0 },
    Dint { hi: 0xe2f2a47ade3a18a8, lo: 0xa0bf7c0b0d8bb4ef, ex: -4, sgn: 0x0 },
    Dint { hi: 0xea189eb3659aeaeb, lo: 0x93b2a3b21f448259, ex: -4, sgn: 0x0 },
    Dint { hi: 0xf1383b7157972f48, lo: 0x543fff0ff4f0aaf1, ex: -4, sgn: 0x0 },
    Dint { hi: 0xf85186008b153302, lo: 0x5e4b8b7759978993, ex: -4, sgn: 0x0 },
    Dint { hi: 0xff64898edf55d548, lo: 0x428ccfc99271dffa, ex: -4, sgn: 0x0 },
    Dint { hi: 0x8338a89652cb714a, lo: 0xb247eb86498c2ce7, ex: -3, sgn: 0x0 },
    Dint { hi: 0x86bbf3e68472cb2f, lo: 0xb8bd20615747126, ex: -3, sgn: 0x0 },
    Dint { hi: 0x8a3c2c233a156341, lo: 0x9027c74fe0e6f64f, ex: -3, sgn: 0x0 },
    Dint { hi: 0x8db956a97b3d0143, lo: 0xf023472cd739f9e1, ex: -3, sgn: 0x0 },
    Dint { hi: 0x913378c852d65be6, lo: 0x977e3013d10f7525, ex: -3, sgn: 0x0 },
    Dint { hi: 0x94aa97c0ffa91a5d, lo: 0x4ee3880fb7d34429, ex: -3, sgn: 0x0 },
    Dint { hi: 0x981eb8c723fe97f2, lo: 0x1f1c134fb702d433, ex: -3, sgn: 0x0 },
    Dint { hi: 0x9b8fe100f47ba1d8, lo: 0x4b62af189fcba0d, ex: -3, sgn: 0x0 },
    Dint { hi: 0x9efe158766314e4f, lo: 0x4d71827efe892fc8, ex: -3, sgn: 0x0 },
    Dint { hi: 0xa2695b665be8f338, lo: 0x4eca87c3f0f06211, ex: -3, sgn: 0x0 },
    Dint { hi: 0xa5d1b79cd2af2aca, lo: 0x8837986ceabfbed6, ex: -3, sgn: 0x0 },
    Dint { hi: 0xa9372f1d0da1bd10, lo: 0x580eb71e58cd36e5, ex: -3, sgn: 0x0 },
    Dint { hi: 0xac99c6ccc1042e94, lo: 0x3dd557528315838d, ex: -3, sgn: 0x0 },
    Dint { hi: 0xaff983853c9e9e40, lo: 0x5f105039091dd7f5, ex: -3, sgn: 0x0 },
    Dint { hi: 0xb3566a13956a86f4, lo: 0x471b1e1574d9fd55, ex: -3, sgn: 0x0 },
    Dint { hi: 0xb6b07f38ce90e463, lo: 0x7bb2e265d0de37e1, ex: -3, sgn: 0x0 },
    Dint { hi: 0xba07c7aa01bd2648, lo: 0x43f9d57b324bd05f, ex: -3, sgn: 0x0 },
    Dint { hi: 0xbd5c481086c848db, lo: 0xbb596b5030403242, ex: -3, sgn: 0x0 },
    Dint { hi: 0xc0ae050a1abf56ad, lo: 0x2f7f8c5fa9c50d76, ex: -3, sgn: 0x0 },
    Dint { hi: 0xc3fd03290648847d, lo: 0x30480bee4cbbd698, ex: -3, sgn: 0x0 },
    Dint { hi: 0xc74946f4436a054e, lo: 0xf4f5cb531201c0d3, ex: -3, sgn: 0x0 },
    Dint { hi: 0xca92d4e7a2b5a3ad, lo: 0xc983a9c5c4b3b135, ex: -3, sgn: 0x0 },
    Dint { hi: 0xcdd9b173efdc1aaa, lo: 0x8863e007c184a1e7, ex: -3, sgn: 0x0 },
    Dint { hi: 0xd11de0ff15ab18c6, lo: 0xd88d83d4cc613f21, ex: -3, sgn: 0x0 },
    Dint { hi: 0xd45f67e44178c612, lo: 0x5486e73c615158b4, ex: -3, sgn: 0x0 },
    Dint { hi: 0xd79e4a7405ff96c3, lo: 0x1300c9be67ae5da0, ex: -3, sgn: 0x0 },
    Dint { hi: 0xdada8cf47dad236d, lo: 0xdffb833c3409ee7e, ex: -3, sgn: 0x0 },
    Dint { hi: 0xde1433a16c66b14c, lo: 0xde744870f54f0f18, ex: -3, sgn: 0x0 },
    Dint { hi: 0xe14b42ac60c60512, lo: 0x4e38eb8092a01f06, ex: -3, sgn: 0x0 },
    Dint { hi: 0xe47fbe3cd4d10d5b, lo: 0x2ec0f797fdcd125c, ex: -3, sgn: 0x0 },
    Dint { hi: 0xe7b1aa704e2ee240, lo: 0xb40faab6d2ad0841, ex: -3, sgn: 0x0 },
    Dint { hi: 0xeae10b5a7ddc8ad8, lo: 0x806b2fc9a8038790, ex: -3, sgn: 0x0 },
    Dint { hi: 0xee0de5055f63eb01, lo: 0x90a33316df83ba5a, ex: -3, sgn: 0x0 },
    Dint { hi: 0xf1383b7157972f4a, lo: 0xb43fff0ff4f0aaf1, ex: -3, sgn: 0x0 },
    Dint { hi: 0xf460129552d2ff41, lo: 0xe62e3201bb2bbdce, ex: -3, sgn: 0x0 },
    Dint { hi: 0xf7856e5ee2c9b28a, lo: 0x76f2a1b84190a7dc, ex: -3, sgn: 0x0 },
    Dint { hi: 0xfaa852b25bd9b833, lo: 0xa6dbfa03186e0666, ex: -3, sgn: 0x0 },
    Dint { hi: 0xfdc8c36af1f15468, lo: 0xa3361bca696504a, ex: -3, sgn: 0x0 },
    Dint { hi: 0x8073622d6a80e631, lo: 0xe897009015316073, ex: -2, sgn: 0x0 },
    Dint { hi: 0x82012ca5a68206d5, lo: 0x8fde85afdd2bc88a, ex: -2, sgn: 0x0 },
    Dint { hi: 0x838dc2fe6ac868e7, lo: 0x1a3fcbdef40100cb, ex: -2, sgn: 0x0 },
    Dint { hi: 0x851927139c871af8, lo: 0x67bd00c38061c51f, ex: -2, sgn: 0x0 },
    Dint { hi: 0x86a35abcd5ba5901, lo: 0x5481c3cbd925ccd2, ex: -2, sgn: 0x0 },
    Dint { hi: 0x882c5fcd7256a8c1, lo: 0x39055a6598e7c29e, ex: -2, sgn: 0x0 },
    Dint { hi: 0x89b438149d4582f5, lo: 0x34531dba493eb5a6, ex: -2, sgn: 0x0 },
    Dint { hi: 0x8b3ae55d5d30701a, lo: 0xc63eab8837170480, ex: -2, sgn: 0x0 },
    Dint { hi: 0x8cc0696ea11b7b36, lo: 0x94361c9a28d38a6a, ex: -2, sgn: 0x0 },
    Dint { hi: 0x8e44c60b4ccfd7dc, lo: 0x1473aa01c7778679, ex: -2, sgn: 0x0 },
    Dint { hi: 0x8fc7fcf24517946a, lo: 0x380cbe769f2c6793, ex: -2, sgn: 0x0 },
    Dint { hi: 0x914a0fde7bcb2d0e, lo: 0xc429ed3aea197a60, ex: -2, sgn: 0x0 },
    Dint { hi: 0x92cb0086fbb1cf75, lo: 0xa29d47c50b1182d0, ex: -2, sgn: 0x0 },
    Dint { hi: 0x944ad09ef4351af1, lo: 0xa49827e081cb16ba, ex: -2, sgn: 0x0 },
    Dint { hi: 0x95c981d5c4e924ea, lo: 0x45404f5aa577d6b4, ex: -2, sgn: 0x0 },
    Dint { hi: 0x974715d708e984dd, lo: 0x6648d42840d9e6fb, ex: -2, sgn: 0x0 },
    Dint { hi: 0x98c38e4aa20c27d2, lo: 0x846767ec990d7333, ex: -2, sgn: 0x0 },
    Dint { hi: 0x9a3eecd4c3eaa6ae, lo: 0xdb3a7f6e6087b947, ex: -2, sgn: 0x0 },
    Dint { hi: 0x9bb93315fec2d790, lo: 0x7f589fba0865790f, ex: -2, sgn: 0x0 },
    Dint { hi: 0x9d3262ab4a2f4e37, lo: 0xa1ae6ba06846fae0, ex: -2, sgn: 0x0 },
    Dint { hi: 0x9eaa7d2e0fb87c35, lo: 0xff472bc6ce648a7d, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa0218434353f1de4, lo: 0xd493efa632530acc, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa197795027409daa, lo: 0x1dd1d4a6df960357, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa30c5e10e2f613e4, lo: 0x9bd9bd99e39a20b3, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa4803402004e865c, lo: 0x31cbe0e8824116cd, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa5f2fcabbbc506d8, lo: 0x68ca4fb7ec323d74, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa764b99300134d79, lo: 0xd04d10474301862, ex: -2, sgn: 0x0 },
    Dint { hi: 0xa8d56c396fc1684c, lo: 0x1eb067d578c4756, ex: -2, sgn: 0x0 },
    Dint { hi: 0xaa45161d6e93167b, lo: 0x9b081cf72249f5b2, ex: -2, sgn: 0x0 },
    Dint { hi: 0xabb3b8ba2ad362a1, lo: 0x1db6506cc17a01f5, ex: -2, sgn: 0x0 },
    Dint { hi: 0xad215587a67f0cdf, lo: 0xe890422cb86b7cb1, ex: -2, sgn: 0x0 },
    Dint { hi: 0xae8dedfac04e5282, lo: 0xac707b8ffc22b3e8, ex: -2, sgn: 0x0 },
    Dint { hi: 0xaff983853c9e9e3f, lo: 0xc5105039091dd7f8, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb1641795ce3ca978, lo: 0xfaf915300e517393, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb2cdab981f0f940b, lo: 0xc857c77dc1df600f, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb43640f4d8a5761f, lo: 0xf5f080a71c34b25d, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb59dd911aca1ec48, lo: 0x1d2664cf09a0c1bf, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb70475515d0f1c5e, lo: 0x4c98c6b8be17818d, ex: -2, sgn: 0x0 },
    Dint { hi: 0xb86a1713c491aeaa, lo: 0xd37ee2872a6f1cd6, ex: -2, sgn: 0x0 },
];

const LOG_P_2: [Dint; 13] = [
    Dint { hi: 0x99df88a0430813ca, lo: 0xa1cffb6e966a70f6, ex: -4, sgn: 0x0 },
    Dint { hi: 0xaaa02d43f696c3e4, lo: 0x4dbe754667b6bc48, ex: -4, sgn: 0x1 },
    Dint { hi: 0xba2e7a1eaf856174, lo: 0x70e5c5a5ebbe0226, ex: -4, sgn: 0x0 },
    Dint { hi: 0xccccccb9ec017492, lo: 0xf934e28d924e76d4, ex: -4, sgn: 0x1 },
    Dint { hi: 0xe38e38e3807cfa4b, lo: 0xc976e6cbd22e203f, ex: -4, sgn: 0x0 },
    Dint { hi: 0xfffffffffff924cc, lo: 0x5b308e39fa7dfb5, ex: -4, sgn: 0x1 },
    Dint { hi: 0x924924924924911d, lo: 0x862bc3d33abb3649, ex: -3, sgn: 0x0 },
    Dint { hi: 0xaaaaaaaaaaaaaaaa, lo: 0x6637fd4b19743eec, ex: -3, sgn: 0x1 },
    Dint { hi: 0xcccccccccccccccc, lo: 0xccc2ca18b08fe343, ex: -3, sgn: 0x0 },
    Dint { hi: 0xffffffffffffffff, lo: 0xffffff2245823ae0, ex: -3, sgn: 0x1 },
    Dint { hi: 0xaaaaaaaaaaaaaaaa, lo: 0xaaaaaaaaa5c48b54, ex: -2, sgn: 0x0 },
    Dint { hi: 0xffffffffffffffff, lo: 0xffffffffffffebd8, ex: -2, sgn: 0x1 },
    Dint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
];

// ---------------------------------------------------------------------------
// log2
//
// From src/binary64/log2/log2.c:
//   Correctly rounded base-2 logarithm of binary64 values.
//   Copyright (c) 2023-2026 Alexei Sibidanov <sibid@uvic.ca>.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

#[inline(always)]
fn log2_adddd(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let s = xh + ch;
    let d = s - xh;
    (s, ((ch - d) + (xh + (d - s))) + (xl + cl))
}

#[inline(always)]
fn log2_muldd_acc(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let ahlh = ch * xl;
    let alhh = cl * xh;
    let ahhh = ch * xh;
    let mut ahhl = fma(ch, xh, -ahhh);
    ahhl += alhh + ahlh;
    fasttwosum(ahhh, ahhl)
}

fn log2_polydd(xh: f64, xl: f64, c: &[[f64; 2]], l: f64) -> (f64, f64) {
    let mut i = c.len() - 1;
    let mut ch = c[i][0] + l;
    let mut cl = ((c[i][0] - ch) + l) + c[i][1];
    while i > 0 {
        i -= 1;
        let (h, lo) = log2_muldd_acc(xh, xl, ch, cl);
        ch = h;
        cl = lo;
        let th = ch + c[i][0];
        let tl = (c[i][0] - th) + ch;
        ch = th;
        cl += tl + c[i][1];
    }
    (ch, cl)
}

/// Base-2 logarithm, correctly rounded.
pub fn cr_log2(x: f64) -> f64 {
    let mut t = x.to_bits();
    let ex = (t >> 52) as i32;
    let mut e = ex - 0x3ff;
    if ex == 0 {
        // 0 or subnormal
        if t == 0 {
            return f64::NEG_INFINITY;
        }
        let k = t.leading_zeros() as i32;
        e -= k - 12;
        t <<= k - 11;
    }
    if ex >= 0x7ff {
        if t << 1 == 0 {
            return f64::NEG_INFINITY; // -0
        }
        if (t << 1) > (0x7ffu64 << 53) {
            return x + x; // nan
        }
        if t >> 63 != 0 {
            return f64::NAN; // x < 0
        }
        return x; // inf
    }
    t &= !0u64 >> 12;
    if t == 0 {
        return e as f64; // an exact power of two
    }
    let ed = e as f64;
    let i = (t >> (52 - 5)) as usize;
    let d = (t & (!0u64 >> 17)) as i64;
    let j = t
        .wrapping_add((LOG2_B[i].0 as u64) << 33)
        .wrapping_add(((LOG2_B[i].1 as i64) * (d >> 16)) as u64)
        >> (52 - 10);
    t |= 0x3ffu64 << 52;
    let tf = f64::from_bits(t);
    let i1 = (j >> 5) as usize;
    let i2 = (j & 0x1f) as usize;
    const L2H: f64 = hf!("0x1.71548p+0");
    const L2L: f64 = hf!("-0x1.ad47a2f472159p-22");
    let r = LOG2_R1[i1] * LOG2_R2[i2];
    let o = r * tf;
    let dxl = fma(r, tf, -o);
    let dxh = o - L2H;
    let dx = dxh + dxl;
    let dx2 = dx * dx;
    let c = &LOG2_C;
    let f = dx2 * ((c[0] + dx * c[1]) + dx2 * (c[2] + dx * c[3]));
    let lt = (LOG2_L1[i1][1] + LOG2_L2[i2][1]) + ed;
    let lh = lt + dxh;
    let mut ll = (lt - lh) + dxh;
    ll += ((LOG2_L1[i1][0] + LOG2_L2[i2][0]) + dxl) + dxh * L2L;
    ll += f;
    const EPS: f64 = 2.64e-22;
    let lb = lh + (ll - EPS);
    let ub = lh + (ll + EPS);
    if lb == ub {
        return lb;
    }
    log2_refine(x, ub)
}

#[cold]
fn log2_refine(x: f64, a: f64) -> f64 {
    let mut t = x.to_bits();
    let ex = (t >> 52) as i32;
    let mut e = ex - 0x3ff;
    if ex == 0 {
        let k = t.leading_zeros() as i32;
        e -= k - 12;
        t <<= k - 11;
    }
    t &= !0u64 >> 12;
    t |= 0x3ffu64 << 52;
    let tf = f64::from_bits(t);
    let ed = e as f64;
    let v = (a - ed + hf!("0x1.00008p+0")).to_bits();
    let i = (v.wrapping_sub(0x3ffu64 << 52)) >> (52 - 16);
    let i1 = (i >> 12) as usize;
    let i2 = ((i >> 8) & 0xf) as usize;
    let i3 = ((i >> 4) & 0xf) as usize;
    let i4 = (i & 0xf) as usize;
    let ll = &LOG2_LL;
    let l0 = ll[0][i1][0] + ll[1][i2][0] + (ll[2][i3][0] + ll[3][i4][0]) + ed;
    let l1 = ll[0][i1][1] + ll[1][i2][1] + (ll[2][i3][1] + ll[3][i4][1]);
    let l2 = ll[0][i1][2] + ll[1][i2][2] + (ll[2][i3][2] + ll[3][i4][2]);
    let t12 = LOG2_T1[i1] * LOG2_T2[i2];
    let t34 = LOG2_T3[i3] * LOG2_T4[i4];
    let th = t12 * t34;
    let tl = fma(t12, t34, -th);
    let dh = th * tf;
    let dl = fma(th, tf, -dh);
    let sh = tl * tf;
    let sl = fma(tl, tf, -sh);
    let (xh, xl) = fasttwosum(dh - 1.0, dl);
    let (xh, xl) = log2_adddd(xh, xl, sh, sl);
    let cl = &LOG2_CL;
    let sl = xh * (cl[0] + xh * (cl[1] + xh * cl[2]));
    let (sh, sl) = log2_polydd(xh, xl, &LOG2_CY, sl);
    let (sh, sl) = log2_muldd_acc(xh, xl, sh, sl);
    let (sh, sl) = log2_adddd(sh, sl, l1, l2);
    let (v0, v2) = fasttwosum(l0, sh);
    let (mut v1, v2) = fasttwosum(v2, sl);
    let mut tu = v1.to_bits();
    if tu & (!0u64 >> 12) == 0 {
        let w = v2.to_bits();
        // d = 1 if v1 and v2 have the same sign, -1 otherwise
        let d = 2 * (((tu ^ w) as i64) >> 63) + 1;
        tu = tu.wrapping_add(d as u64);
        v1 = f64::from_bits(tu);
    }
    v1 + v0
}

// log2's tables (local to cr_log2 and as_log2_refine in the C).
/// (c0, c1) pairs of log2's B table.
const LOG2_B: [(u16, i16); 32] = [
    (301, 27565),
    (7189, 24786),
    (13383, 22167),
    (18923, 19696),
    (23845, 17361),
    (28184, 15150),
    (31969, 13054),
    (35231, 11064),
    (37996, 9173),
    (40288, 7372),
    (42129, 5657),
    (43542, 4020),
    (44546, 2457),
    (45160, 962),
    (45399, -468),
    (45281, -1838),
    (44821, -3151),
    (44032, -4412),
    (42929, -5622),
    (41522, -6786),
    (39825, -7905),
    (37848, -8982),
    (35602, -10020),
    (33097, -11020),
    (30341, -11985),
    (27345, -12916),
    (24115, -13816),
    (20661, -14685),
    (16989, -15526),
    (13107, -16339),
    (9022, -17126),
    (4740, -17889),
];
const LOG2_LL: [[[f64; 3]; 17]; 4] = [
    [
        [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x0p+0")],
        [hf!("0x1.000001fdap-4"), hf!("0x1.5ed58a7ff2c4p-42"), hf!("0x1.512acbb219717p-96")],
        [hf!("0x1.fffffda07p-4"), hf!("-0x1.b38ae1c2d54p-47"), hf!("-0x1.10f11908c5c8dp-93")],
        [hf!("0x1.7ffffefb5p-3"), hf!("0x1.785d91bb0832p-43"), hf!("0x1.f5ded30ca48cp-93")],
        [hf!("0x1.0000004a6p-2"), hf!("0x1.380abf8fe7ebp-42"), hf!("-0x1.ebd3f567df886p-93")],
        [hf!("0x1.400000976p-2"), hf!("0x1.d321385bf0a1p-43"), hf!("-0x1.c95a3d59b6c33p-94")],
        [hf!("0x1.80000081b4p-2"), hf!("0x1.b6e8f25ff261p-42"), hf!("-0x1.4072d39d4427p-93")],
        [hf!("0x1.c00000f4f4p-2"), hf!("0x1.a5fed334580ap-43"), hf!("-0x1.6f8fdabadd77ap-96")],
        [hf!("0x1.ffffff9dep-2"), hf!("-0x1.f85a54fb4a6p-43"), hf!("-0x1.50083897ee638p-96")],
        [hf!("0x1.1fffffa35cp-1"), hf!("0x1.795db9d18514p-42"), hf!("-0x1.594f07d4d693fp-94")],
        [hf!("0x1.3fffff9cbcp-1"), hf!("0x1.2fb09a99477ap-44"), hf!("0x1.b2c6248382152p-94")],
        [hf!("0x1.5fffff6df2p-1"), hf!("-0x1.3ecf24077c3ap-42"), hf!("-0x1.382c6b4e2daa6p-93")],
        [hf!("0x1.800000552ep-1"), hf!("0x1.7044806f7238p-43"), hf!("-0x1.6da3eb126c999p-93")],
        [hf!("0x1.9fffffc182p-1"), hf!("0x1.5cf031d5d4cfp-43"), hf!("0x1.302c44da79f4bp-93")],
        [hf!("0x1.bfffff6b62p-1"), hf!("0x1.48d11d13372a8p-42"), hf!("0x1.f045032543c0dp-93")],
        [hf!("0x1.dfffff7a42p-1"), hf!("-0x1.0cbf3e62fa86p-43"), hf!("0x1.1cfaf84227211p-93")],
        [1.0, 0.0, 0.0],
    ],
    [
        [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x0p+0")],
        [hf!("0x1.000024ap-8"), hf!("-0x1.799935d03065p-42"), hf!("-0x1.cacad0b61c964p-95")],
        [hf!("0x1.000014a88p-7"), hf!("-0x1.86dd926d35ee8p-42"), hf!("-0x1.277ab54c00e64p-93")],
        [hf!("0x1.7ffff7b38p-7"), hf!("0x1.5ffc7ff00e6p-46"), hf!("0x1.5870383c1225dp-93")],
        [hf!("0x1.000004b94p-6"), hf!("-0x1.4aa9da7ea012p-43"), hf!("-0x1.47decfe981022p-93")],
        [hf!("0x1.400006438p-6"), hf!("-0x1.015d79fd24c7p-42"), hf!("0x1.ec26c231ddb4cp-93")],
        [hf!("0x1.7ffff8ff8p-6"), hf!("-0x1.a62a2b755f048p-42"), hf!("-0x1.eebe936e9a3f9p-93")],
        [hf!("0x1.c00004818p-6"), hf!("0x1.d1a1bbce5f58p-46"), hf!("-0x1.4dd25e141ad16p-93")],
        [hf!("0x1.0000050eep-5"), hf!("-0x1.b32450688d5ep-42"), hf!("0x1.577a1c80a65bp-93")],
        [hf!("0x1.200001476p-5"), hf!("-0x1.bac8f6c103d4p-44"), hf!("-0x1.157a2472c9532p-94")],
        [hf!("0x1.3fffff244p-5"), hf!("-0x1.fbab0c9d05aap-43"), hf!("-0x1.3680ffabf1a5bp-94")],
        [hf!("0x1.5ffffb1cep-5"), hf!("0x1.ef9ec2ba4914p-43"), hf!("-0x1.24850720b73abp-93")],
        [hf!("0x1.7ffffd96p-5"), hf!("0x1.14e3a91abeffp-42"), hf!("-0x1.40e3565c114ddp-94")],
        [hf!("0x1.a0000321cp-5"), hf!("0x1.e33c6a073234p-44"), hf!("-0x1.7e8c937a981d8p-93")],
        [hf!("0x1.bffffc56ap-5"), hf!("-0x1.2076781ff046p-42"), hf!("-0x1.96e054ec8f31ep-93")],
        [hf!("0x1.dffffdba4p-5"), hf!("-0x1.ea8b4476eddep-43"), hf!("-0x1.07bfb9fde770fp-97")],
        [hf!("0x1.000001fdap-4"), hf!("0x1.5ed58a7ff2c4p-42"), hf!("0x1.512acbb219717p-96")],
    ],
    [
        [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x0p+0")],
        [hf!("0x1.0002866p-12"), hf!("-0x1.329e31412b688p-42"), hf!("0x1.279ddc3585863p-93")],
        [hf!("0x1.fffed31p-12"), hf!("0x1.546dcb40b0518p-42"), hf!("-0x1.6d048f41debecp-93")],
        [hf!("0x1.8000388p-11"), hf!("0x1.fce6789678c88p-42"), hf!("0x1.4959dc2fea03p-93")],
        [hf!("0x1.00006684p-10"), hf!("0x1.c5caec0aa662p-42"), hf!("-0x1.89d58a2e0d287p-93")],
        [hf!("0x1.4000937p-10"), hf!("-0x1.df91bf5db20f8p-42"), hf!("0x1.d4fc35005498ap-93")],
        [hf!("0x1.8000a2d8p-10"), hf!("0x1.e7464f400a7p-44"), hf!("-0x1.6365a147ce4a8p-93")],
        [hf!("0x1.c00094a4p-10"), hf!("-0x1.c55c526e65a68p-42"), hf!("-0x1.a7ea2cf16d2cep-93")],
        [hf!("0x1.00003454p-9"), hf!("0x1.8e815121136dp-43"), hf!("-0x1.68f8f7a924fd6p-94")],
        [hf!("0x1.20000f64p-9"), hf!("0x1.7fb19a44da298p-42"), hf!("-0x1.a05fc6ed4124dp-93")],
        [hf!("0x1.3fffdb7p-9"), hf!("0x1.bfac3b1abe2e8p-42"), hf!("-0x1.9ab1f45a1efb1p-95")],
        [hf!("0x1.6000516ap-9"), hf!("-0x1.02544d9faf83p-43"), hf!("0x1.286c39adffa8cp-93")],
        [hf!("0x1.7fffff42p-9"), hf!("-0x1.2878b893da79p-42"), hf!("0x1.b55c5e09022b1p-93")],
        [hf!("0x1.a00056f4p-9"), hf!("-0x1.9d7ccf4019608p-42"), hf!("0x1.f4b05553fe34p-93")],
        [hf!("0x1.bfffe652p-9"), hf!("-0x1.ee85f47c2b5ap-42"), hf!("0x1.53fa913d4e9a6p-93")],
        [hf!("0x1.e0001f76p-9"), hf!("0x1.2e594fb2af5ep-43"), hf!("-0x1.afaec77ca8d86p-99")],
        [hf!("0x1.000024ap-8"), hf!("-0x1.799935d03065p-42"), hf!("-0x1.cacad0b61c964p-95")],
    ],
    [
        [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x0p+0")],
        [hf!("0x1.001469p-16"), hf!("-0x1.743d8ea40a4dp-43"), hf!("-0x1.75086a21c12abp-97")],
        [hf!("0x1.0014c18p-15"), hf!("0x1.8e7fa3cf5908p-43"), hf!("0x1.a11bdcdb1ace3p-93")],
        [hf!("0x1.7ff17c8p-15"), hf!("0x1.118dbbcce847p-42"), hf!("0x1.09806ecd1976p-95")],
        [hf!("0x1.fffcbb8p-15"), hf!("-0x1.eaa70b2051e38p-42"), hf!("0x1.0d287c5aa12b4p-97")],
        [hf!("0x1.4004294p-14"), hf!("0x1.602b04d79b0c8p-42"), hf!("0x1.8d2c8ddf31648p-96")],
        [hf!("0x1.800a218p-14"), hf!("-0x1.0a2311217863p-42"), hf!("-0x1.c4652435118f1p-93")],
        [hf!("0x1.bff9304p-14"), hf!("-0x1.385dc475c16bp-43"), hf!("-0x1.e7288f74bbbdap-96")],
        [hf!("0x1.ffff81p-14"), hf!("0x1.355edcff4e19p-43"), hf!("0x1.f8daae6c1db11p-95")],
        [hf!("0x1.2002ff2p-13"), hf!("0x1.3fbb7cd36614p-45"), hf!("0x1.93c0e5b4dca92p-93")],
        [hf!("0x1.3ffac9p-13"), hf!("-0x1.9bde416de25cp-44"), hf!("-0x1.f4df1d74776b3p-93")],
        [hf!("0x1.5ffe34p-13"), hf!("-0x1.21735d0955dcp-42"), hf!("-0x1.1b0e10765842fp-93")],
        [hf!("0x1.8001b52p-13"), hf!("0x1.0c0949e96881p-43"), hf!("-0x1.d3771c0b220f3p-94")],
        [hf!("0x1.a0054c8p-13"), hf!("0x1.26936197b105p-43"), hf!("0x1.e59caa334554ap-93")],
        [hf!("0x1.bffd6fp-13"), hf!("0x1.27097b0b27d4p-43"), hf!("0x1.78a37896a0d1fp-93")],
        [hf!("0x1.e00132cp-13"), hf!("0x1.df1e08412028p-44"), hf!("0x1.c61f449a4b5d5p-94")],
        [hf!("0x1.0002866p-12"), hf!("-0x1.329e31412b688p-42"), hf!("0x1.279ddc3585863p-93")],
    ],
];
const LOG2_R1: [f64; 33] = [
    hf!("0x1.71548p+0"),
    hf!("0x1.696af492p+0"),
    hf!("0x1.61ab3fb68p+0"),
    hf!("0x1.5a1844168p+0"),
    hf!("0x1.52adadb48p+0"),
    hf!("0x1.4b6b7c908p+0"),
    hf!("0x1.4451b0aa8p+0"),
    hf!("0x1.3d5ed8aep+0"),
    hf!("0x1.369183468p+0"),
    hf!("0x1.2fe9b074p+0"),
    hf!("0x1.296760368p+0"),
    hf!("0x1.2307afe5p+0"),
    hf!("0x1.1cca9f7f8p+0"),
    hf!("0x1.16b02f06p+0"),
    hf!("0x1.10b85e788p+0"),
    hf!("0x1.0ae04b2ep+0"),
    hf!("0x1.0527f5268p+0"),
    hf!("0x1.ff1eb8c4p-1"),
    hf!("0x1.f42a1f18p-1"),
    hf!("0x1.e9721d49p-1"),
    hf!("0x1.def6b357p-1"),
    hf!("0x1.d4b21bfp-1"),
    hf!("0x1.caa739bdp-1"),
    hf!("0x1.c0d32a15p-1"),
    hf!("0x1.b735ecf8p-1"),
    hf!("0x1.adcc9fbdp-1"),
    hf!("0x1.a4974264p-1"),
    hf!("0x1.9b92f244p-1"),
    hf!("0x1.92c29206p-1"),
    hf!("0x1.8a205c58p-1"),
    hf!("0x1.81af33e3p-1"),
    hf!("0x1.796c35fep-1"),
    hf!("0x1.71548p-1"),
];
const LOG2_R2: [f64; 33] = [
    hf!("0x1p+0"),
    hf!("0x1.ffa7p-1"),
    hf!("0x1.ff4fp-1"),
    hf!("0x1.fef6p-1"),
    hf!("0x1.fe9ep-1"),
    hf!("0x1.fe45p-1"),
    hf!("0x1.fdedp-1"),
    hf!("0x1.fd94p-1"),
    hf!("0x1.fd3cp-1"),
    hf!("0x1.fce4p-1"),
    hf!("0x1.fc8cp-1"),
    hf!("0x1.fc34p-1"),
    hf!("0x1.fbdcp-1"),
    hf!("0x1.fb84p-1"),
    hf!("0x1.fb2cp-1"),
    hf!("0x1.fad4p-1"),
    hf!("0x1.fa7cp-1"),
    hf!("0x1.fa24p-1"),
    hf!("0x1.f9cdp-1"),
    hf!("0x1.f975p-1"),
    hf!("0x1.f91ep-1"),
    hf!("0x1.f8c6p-1"),
    hf!("0x1.f86fp-1"),
    hf!("0x1.f817p-1"),
    hf!("0x1.f7cp-1"),
    hf!("0x1.f769p-1"),
    hf!("0x1.f711p-1"),
    hf!("0x1.f6bap-1"),
    hf!("0x1.f663p-1"),
    hf!("0x1.f60cp-1"),
    hf!("0x1.f5b5p-1"),
    hf!("0x1.f55ep-1"),
    hf!("0x1.f507p-1"),
];
const LOG2_L1: [[f64; 2]; 33] = [
    [hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("0x1.1435edc775b51p-26"), hf!("0x1.ffe38p-6")],
    [hf!("0x1.c8f1cbf9e4073p-26"), hf!("0x1.000bcp-4")],
    [hf!("-0x1.7bf30fa53957bp-26"), hf!("0x1.7ff94p-4")],
    [hf!("0x1.674d30b6276edp-27"), hf!("0x1.fffa6p-4")],
    [hf!("0x1.99fcf0d796acep-28"), hf!("0x1.400058p-3")],
    [hf!("-0x1.5ffd8b92706d2p-26"), hf!("0x1.7ffe5p-3")],
    [hf!("0x1.bef90bc5a116dp-26"), hf!("0x1.bffc3p-3")],
    [hf!("0x1.fca73b3d53f0dp-26"), hf!("0x1.ffffdp-3")],
    [hf!("-0x1.41024e560e04ep-27"), hf!("0x1.2000dp-2")],
    [hf!("0x1.484024fad8461p-26"), hf!("0x1.3ffccp-2")],
    [hf!("0x1.2d9ab90ba7694p-26"), hf!("0x1.5ffe18p-2")],
    [hf!("-0x1.2c998ea30ba7bp-26"), hf!("0x1.80013cp-2")],
    [hf!("-0x1.75fc8682f918ep-27"), hf!("0x1.a0024cp-2")],
    [hf!("-0x1.f02f268a85fb8p-26"), hf!("0x1.bffd3p-2")],
    [hf!("-0x1.50030ea7fae4bp-27"), hf!("0x1.dffd7cp-2")],
    [hf!("-0x1.bffb8da5b849dp-28"), hf!("0x1.ffff98p-2")],
    [hf!("0x1.f71993ff95475p-28"), hf!("0x1.0fffd4p-1")],
    [hf!("0x1.88028e67f78fap-29"), hf!("0x1.20010cp-1")],
    [hf!("0x1.f915f5a0b4e89p-26"), hf!("0x1.30018ap-1")],
    [hf!("0x1.c2fe288f968f8p-30"), hf!("0x1.3fff48p-1")],
    [hf!("0x1.7375a75ae0837p-26"), hf!("0x1.50013p-1")],
    [hf!("0x1.91e48be920323p-29"), hf!("0x1.6000eap-1")],
    [hf!("0x1.ee7bc0d39a3dbp-29"), hf!("0x1.700112p-1")],
    [hf!("-0x1.899e2ac5f778cp-29"), hf!("0x1.7fffb4p-1")],
    [hf!("0x1.f1f20176130a7p-26"), hf!("0x1.8fffaep-1")],
    [hf!("0x1.03fc59d34a4f3p-27"), hf!("0x1.9fff1ep-1")],
    [hf!("-0x1.68722010e4653p-32"), hf!("0x1.b0012ap-1")],
    [hf!("-0x1.58783d505a6ecp-26"), hf!("0x1.bffeb8p-1")],
    [hf!("0x1.b212ab9f8d51dp-27"), hf!("0x1.d0004ep-1")],
    [hf!("-0x1.b3ecd767be776p-26"), hf!("0x1.dffeb2p-1")],
    [hf!("0x1.b1ad41f07fc1p-27"), hf!("0x1.effd52p-1")],
    [hf!("0x0p+0"), hf!("0x1p+0")],
];
const LOG2_L2: [[f64; 2]; 33] = [
    [hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("-0x1.e2b19f9c7b84p-27"), hf!("0x1.00e4p-10")],
    [hf!("-0x1.b1d68137631fep-27"), hf!("0x1.ff1p-10")],
    [hf!("-0x1.aa92227513fc3p-27"), hf!("0x1.8026p-9")],
    [hf!("-0x1.52918e3ab6f5ep-27"), hf!("0x1.ff68p-9")],
    [hf!("0x1.1a0b9b9010a9cp-27"), hf!("0x1.4019p-8")],
    [hf!("0x1.09b87f57867ecp-26"), hf!("0x1.7fdp-8")],
    [hf!("-0x1.3d6b70c673be6p-28"), hf!("0x1.c04cp-8")],
    [hf!("0x1.76d340a6780abp-27"), hf!("0x1.000c8p-7")],
    [hf!("0x1.e4181e37d9e05p-26"), hf!("0x1.1ff88p-7")],
    [hf!("-0x1.8c181f042b901p-27"), hf!("0x1.3fea8p-7")],
    [hf!("0x1.9890ae7761d66p-27"), hf!("0x1.5fe18p-7")],
    [hf!("-0x1.55977ae613d5fp-26"), hf!("0x1.7fde8p-7")],
    [hf!("0x1.c75f49acf5e56p-27"), hf!("0x1.9fe08p-7")],
    [hf!("-0x1.e1fc84d0d42bcp-28"), hf!("0x1.bfe88p-7")],
    [hf!("-0x1.5ab8a182ed279p-26"), hf!("0x1.dff6p-7")],
    [hf!("-0x1.b389a7d8a21d9p-26"), hf!("0x1.00048p-6")],
    [hf!("-0x1.7376f1a891fa5p-26"), hf!("0x1.1010cp-6")],
    [hf!("-0x1.0915581b87a8ap-28"), hf!("0x1.1ff1p-6")],
    [hf!("0x1.b7f2eaa894fcap-27"), hf!("0x1.3002cp-6")],
    [hf!("-0x1.f8c41bdd38c23p-26"), hf!("0x1.3fe8cp-6")],
    [hf!("0x1.04ffb1f3c8215p-28"), hf!("0x1.5p-6")],
    [hf!("0x1.a398ccf2b137dp-26"), hf!("0x1.5feb4p-6")],
    [hf!("0x1.373b5bce07f39p-26"), hf!("0x1.70084p-6")],
    [hf!("-0x1.e42040fd9d454p-27"), hf!("0x1.7ff94p-6")],
    [hf!("0x1.ea00eb5770526p-27"), hf!("0x1.8feccp-6")],
    [hf!("-0x1.3e2002bb54bb8p-26"), hf!("0x1.a0124p-6")],
    [hf!("0x1.797ec835db8d3p-26"), hf!("0x1.b00b4p-6")],
    [hf!("0x1.bdcd45fedd285p-28"), hf!("0x1.c0074p-6")],
    [hf!("-0x1.33b8f09d1a21p-28"), hf!("0x1.d006p-6")],
    [hf!("-0x1.58937a8eea36fp-27"), hf!("0x1.e0078p-6")],
    [hf!("-0x1.3e76203ff54cdp-27"), hf!("0x1.f00bcp-6")],
    [hf!("-0x1.6560f19fc3f41p-30"), hf!("0x1.00096p-5")],
];
const LOG2_C: [f64; 4] = [
    hf!("-0x1.62e41d56c64p-2"),
    hf!("0x1.47fd2632d2d32p-3"),
    hf!("-0x1.5504497831ba7p-4"),
    hf!("0x1.7a3314c5bef3cp-5"),
];
const LOG2_T1: [f64; 17] = [
    hf!("0x1p+0"),
    hf!("0x1.ea4afap-1"),
    hf!("0x1.d5818ep-1"),
    hf!("0x1.c199bep-1"),
    hf!("0x1.ae89f98p-1"),
    hf!("0x1.9c4918p-1"),
    hf!("0x1.8ace54p-1"),
    hf!("0x1.7a1147p-1"),
    hf!("0x1.6a09e68p-1"),
    hf!("0x1.5ab07ep-1"),
    hf!("0x1.4bfdad8p-1"),
    hf!("0x1.3dea65p-1"),
    hf!("0x1.306fe08p-1"),
    hf!("0x1.2387a7p-1"),
    hf!("0x1.172b84p-1"),
    hf!("0x1.0b5587p-1"),
    hf!("0x1p-1"),
];
const LOG2_T2: [f64; 16] = [
    hf!("0x1p+0"),
    hf!("0x1.fe9d968p-1"),
    hf!("0x1.fd3c228p-1"),
    hf!("0x1.fbdba38p-1"),
    hf!("0x1.fa7c18p-1"),
    hf!("0x1.f91d8p-1"),
    hf!("0x1.f7bfdbp-1"),
    hf!("0x1.f663278p-1"),
    hf!("0x1.f507658p-1"),
    hf!("0x1.f3ac948p-1"),
    hf!("0x1.f252b38p-1"),
    hf!("0x1.f0f9c2p-1"),
    hf!("0x1.efa1bfp-1"),
    hf!("0x1.ee4aaap-1"),
    hf!("0x1.ecf483p-1"),
    hf!("0x1.eb9f488p-1"),
];
const LOG2_T3: [f64; 16] = [
    hf!("0x1p+0"),
    hf!("0x1.ffe9d2p-1"),
    hf!("0x1.ffd3a58p-1"),
    hf!("0x1.ffbd798p-1"),
    hf!("0x1.ffa74e8p-1"),
    hf!("0x1.ff91248p-1"),
    hf!("0x1.ff7afb8p-1"),
    hf!("0x1.ff64d38p-1"),
    hf!("0x1.ff4eac8p-1"),
    hf!("0x1.ff38868p-1"),
    hf!("0x1.ff22618p-1"),
    hf!("0x1.ff0c3dp-1"),
    hf!("0x1.fef61ap-1"),
    hf!("0x1.fedff78p-1"),
    hf!("0x1.fec9d68p-1"),
    hf!("0x1.feb3b6p-1"),
];
const LOG2_T4: [f64; 16] = [
    hf!("0x1p+0"),
    hf!("0x1.fffe9dp-1"),
    hf!("0x1.fffd3ap-1"),
    hf!("0x1.fffbd78p-1"),
    hf!("0x1.fffa748p-1"),
    hf!("0x1.fff9118p-1"),
    hf!("0x1.fff7ae8p-1"),
    hf!("0x1.fff64cp-1"),
    hf!("0x1.fff4e9p-1"),
    hf!("0x1.fff386p-1"),
    hf!("0x1.fff2238p-1"),
    hf!("0x1.fff0c08p-1"),
    hf!("0x1.ffef5d8p-1"),
    hf!("0x1.ffedfa8p-1"),
    hf!("0x1.ffec98p-1"),
    hf!("0x1.ffeb35p-1"),
];
const LOG2_CY: [[f64; 2]; 3] = [
    [hf!("0x1.71547652b82fep+0"), hf!("0x1.777d0ffda0d24p-56")],
    [hf!("-0x1.71547652b82fep-1"), hf!("-0x1.777d0ffda0d24p-57")],
    [hf!("0x1.ec709dc3a03fdp-2"), hf!("0x1.d27e96be541e5p-56")],
];
const LOG2_CL: [f64; 3] = [
    hf!("-0x1.71547652b82fep-2"),
    hf!("0x1.2776c50f1ff14p-2"),
    hf!("-0x1.ec709dc3eca5dp-3"),
];

// ---------------------------------------------------------------------------
// hypot
//
// From src/binary64/hypot/hypot.c:
//   Correctly-rounded Euclidean distance function (hypot) for binary64
//   values.
//   Copyright (c) 2022-2026 Alexei Sibidanov <sibid@uvic.ca>.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

/// Both x and y subnormal: a and b are their encodings, 2^52 > a >= b > 0.
/// An integer square root of a^2 + b^2, rounded to nearest. (A midpoint
/// cannot occur here: a^2 + b^2 would have to be 1/4 mod 1.)
#[cold]
fn hypot_denorm(mut a: u64, mut b: u64) -> f64 {
    let af = a as i64 as f64;
    let bf = b as i64 as f64;
    a <<= 1;
    b <<= 1;
    let rm0 = sqrt(af * af + bf * bf) as u64;
    let mut tm = (rm0 << 1) as i64;
    let mut d = a
        .wrapping_mul(a)
        .wrapping_add(b.wrapping_mul(b))
        .wrapping_sub((tm as u64).wrapping_mul(tm as u64)) as i64;
    while d > 2 * tm {
        d -= 2 * tm + 1;
        tm += 1;
    }
    while d < 0 {
        d += 2 * tm - 1;
        tm -= 1;
    }
    let rb = (tm & 1) as u64; // round bit
    let sb = d != 0; // sticky bit
    let mut rm = (tm >> 1) as u64;
    if sb {
        rm += rb;
    }
    f64::from_bits(rm)
}

/// Exact fallback: the square root refined against x^2 + y^2 held exactly
/// in integers.
#[cold]
fn hypot_hard(x: f64, y: f64) -> f64 {
    let xu = x.to_bits();
    let yu = y.to_bits();
    let mut bm = (xu & (!0u64 >> 12)) | (1u64 << 52);
    let mut lm = (yu & (!0u64 >> 12)) | (1u64 << 52);
    let be = (xu >> 52) as i32;
    let le = (yu >> 52) as i32;
    let ri = sqrt(x * x + y * y).to_bits();
    const BS: i32 = 2;
    let mut rm = ri & (!0u64 >> 12);
    let mut re = (ri >> 52) as i32 - 0x3ff;
    rm |= 1u64 << 52;
    for _ in 0..3 {
        if rm == 1u64 << 52 {
            rm = !0u64 >> 11;
            re -= 1;
        } else {
            rm -= 1;
        }
    }
    bm <<= BS;
    let mut m2 = bm.wrapping_mul(bm);
    let de = be - le;
    let mut ls = BS - de;
    if ls >= 0 {
        lm <<= ls;
        m2 = m2.wrapping_add(lm.wrapping_mul(lm));
    } else {
        let lm2 = lm as u128 * lm as u128;
        ls *= 2;
        m2 = m2.wrapping_add((lm2 >> -ls) as u64);
        m2 |= ((lm2 << (128 + ls)) != 0) as u64;
    }
    let k = BS + re;
    let mut d: i64;
    loop {
        rm += 1 + (rm >= (1u64 << 53)) as u64;
        let tm = rm << k;
        let rm2 = tm.wrapping_mul(tm);
        d = m2.wrapping_sub(rm2) as i64;
        if d <= 0 {
            break;
        }
    }
    if d != 0 {
        let tm = (rm << k) - (1u64 << (k - (rm <= (1u64 << 53)) as i32));
        d = m2.wrapping_sub(tm.wrapping_mul(tm)) as i64;
        if d != 0 {
            rm = rm.wrapping_add((d >> 63) as u64);
        } else {
            rm -= rm & (1u64 << (1 - (rm <= (1u64 << 53)) as i32));
        }
    }
    if rm >= (1u64 << 53) {
        rm >>= 1;
        re += 1;
    }
    let e = (be - 1 + re) as i64;
    f64::from_bits(((e << 52) as u64).wrapping_add(rm))
}

/// sqrt(x^2 + y^2), correctly rounded, without intermediate overflow.
pub fn cr_hypot(x: f64, y: f64) -> f64 {
    let xu = x.to_bits();
    let yu = y.to_bits();
    const EMSK: u64 = 0x7ff << 52;
    let ex = xu & EMSK;
    let ey = yu & EMSK;
    let x = f64::from_bits(xu & !(1u64 << 63));
    let y = f64::from_bits(yu & !(1u64 << 63));
    if ex == EMSK || ey == EMSK {
        // x or y is NaN or infinite
        let wx = xu << 1;
        let wy = yu << 1;
        let wm = EMSK << 1;
        let ninf = (wx == wm) ^ (wy == wm);
        let nqnn = ((wx >> 52) == 0xfff) ^ ((wy >> 52) == 0xfff);
        // IEEE 754: hypot(+/-Inf, qNaN) = hypot(qNaN, +/-Inf) = +Inf
        if ninf && nqnn {
            return if wx == wm { x * x } else { y * y };
        }
        return x + y;
    }
    let u = if x > y { x } else { y };
    let v = if x > y { y } else { x };
    let mut xdu = u.to_bits();
    let mut ydu = v.to_bits();
    let mut ey = ydu;
    if ey >> 52 == 0 {
        // y subnormal
        if ey == 0 {
            return u;
        }
        let exu = xdu;
        if exu >> 52 == 0 {
            // both subnormal (x = 0 is impossible here: 0 <= y <= x, y != 0)
            return hypot_denorm(exu, ey);
        }
        let nz = ey.leading_zeros() as i64;
        ey <<= nz - 11;
        ey &= !0u64 >> 12;
        ey = ey.wrapping_sub(((nz - 12) as u64) << 52);
        ydu = ey;
    }
    let de = xdu.wrapping_sub(ydu);
    if de > (27u64 << 52) {
        return fma(hf!("0x1p-27"), v, u);
    }
    let off = ((0x3ffu64 << 52) as i64).wrapping_sub((xdu & EMSK) as i64);
    xdu = xdu.wrapping_add(off as u64);
    ydu = ydu.wrapping_add(off as u64);
    let x = f64::from_bits(xdu);
    let y = f64::from_bits(ydu);
    let x2 = x * x;
    let dx2 = fma(x, x, -x2);
    let y2 = y * y;
    let dy2 = fma(y, y, -y2);
    let r2 = x2 + y2;
    let ir2 = 0.5 / r2;
    let dr2 = ((x2 - r2) + y2) + (dx2 + dy2);
    let th = sqrt(r2);
    let rsqrt = th * ir2;
    let dz = dr2 - fma(th, th, -r2);
    let tl = rsqrt * dz;
    let (th, tl) = fasttwosum(th, tl);
    let mut thu = th.to_bits();
    let exm = thu & (0x7ffu64 << 52);
    let eyl = tl.to_bits() & !(1u64 << 63);
    let aidr = eyl.wrapping_add(0x3feu64 << 52).wrapping_sub(exm);
    let mid = aidr.wrapping_sub(0x3c90000000000000).wrapping_add(16) >> 5;
    let midm = aidr.wrapping_sub(0x3c80000000000000).wrapping_add(16) >> 5;
    if mid == 0 || midm == 0 || !(0x39b0000000000000..=0x3c9fffffffffff80).contains(&aidr) {
        thu = hypot_hard(x, y).to_bits();
    }
    thu = thu.wrapping_sub(off as u64);
    if thu >= (0x7ffu64 << 52) {
        return f64::INFINITY; // hypot(x, y) >= 2^1024
    }
    f64::from_bits(thu)
}

// ---------------------------------------------------------------------------
// atan
//
// From src/binary64/atan/atan.c:
//   Correctly-rounded arctangent of binary64 value.
//   Copyright (c) 2023-2026 Alexei Sibidanov <sibid@uvic.ca>.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// adddd, muldd_acc and polydd are the same as log2's (log2_adddd, ...).
// ---------------------------------------------------------------------------

/// The accurate path, for 0x1p-27 <= |x|; `a` is the fast path's
/// approximation of atan(x), so 0x1p-27 <= |a| <= pi/2.
#[cold]
fn atan_refine2(x: f64, a: f64) -> f64 {
    let phi = (a.abs() * hf!("0x1.45f306dc9c883p6") + 256.5).to_bits();
    // 256.5 < phi < 384.5
    let i = ((phi >> (52 - 8)) & 0xff) as i64; // 0 <= i <= 128
    let (h, hl);
    if i == 128 {
        h = -1.0 / x;
        hl = fma(h, x, 1.0) * h;
    } else {
        let ta = ATAN_A[i as usize][0].copysign(x);
        let zta = x * ta;
        let ztal = fma(x, ta, -zta);
        let zmta = x - ta;
        let v = 1.0 + zta;
        let d = 1.0 - v;
        let ev = (d + zta) - ((d + v) - 1.0) + ztal;
        let r = 1.0 / v;
        let rl = (fma(r, -v, 1.0) - ev * r) * r;
        h = r * zmta;
        hl = fma(r, zmta, -h) + rl * zmta;
    }
    let (h2, h2l) = log2_muldd_acc(h, hl, h, hl);
    let h4 = h2 * h2;
    let (h3, h3l) = log2_muldd_acc(h, hl, h2, h2l);
    let cl = &ATAN_REFINE_CL;
    let fl = h2 * ((cl[0] + h2 * cl[1]) + h4 * (cl[2] + h2 * cl[3]));
    let (f, fl) = atan_polydd(h2, h2l, &ATAN_REFINE_CH, fl);
    let (f, fl) = log2_muldd_acc(h3, h3l, f, fl);
    let (ah, al, at);
    if i == 0 {
        ah = h;
        al = f;
        at = fl;
    } else {
        let mut df = 0.0;
        if i < 128 {
            df = 1.0f64.copysign(x) * ATAN_A[i as usize][1];
        }
        let id = (i as f64).copysign(x);
        ah = hf!("0x1.921fb54442dp-7") * id;
        let al0 = hf!("0x1.8469898cc518p-55") * id;
        let at0 = hf!("-0x1.fc8f8cbb5bf8p-104") * id;
        let (al1, at1) = log2_adddd(al0, at0, df, 0.0);
        let (al2, at2) = log2_adddd(al1, at1, h, hl);
        let (al3, at3) = log2_adddd(al2, at2, f, fl);
        al = al3;
        at = at3;
    }
    let (v0, v2) = fasttwosum(ah, al);
    let (mut v1, v2) = fasttwosum(v2, at);
    let ax = x.abs();
    let t0 = v0.to_bits();
    let mut t1 = v1.to_bits();
    if (t1.wrapping_add(1) & (!0u64 >> 12)) <= 2
        || ((t0 >> 52) & 0x7ff).wrapping_sub((t1 >> 52) & 0x7ff) > 103
    {
        for row in &ATAN_DB {
            if ax == row[0] {
                return row[1].copysign(x) + 1.0f64.copysign(x) * row[2];
            }
        }
        if t1 & (!0u64 >> 12) == 0 {
            let w = v2.to_bits();
            if (w ^ t1) >> 63 != 0 {
                t1 = t1.wrapping_sub(1);
            } else {
                t1 = t1.wrapping_add(1);
            }
            v1 = f64::from_bits(t1);
        }
    }
    v1 + v0
}

/// atan's polydd: as log2's, but cl's first sum has no inner parentheses
/// ((c - ch) + l + c1 rather than ((c - ch) + l) + c1, the same order).
fn atan_polydd(xh: f64, xl: f64, c: &[[f64; 2]], l: f64) -> (f64, f64) {
    log2_polydd(xh, xl, c, l)
}

/// Arctangent, correctly rounded.
pub fn cr_atan(x: f64) -> f64 {
    const CH: [f64; 4] = [
        hf!("0x1p+0"),
        hf!("-0x1.555555555552bp-2"),
        hf!("0x1.9999999069c2p-3"),
        hf!("-0x1.248d2c8444ac6p-3"),
    ];
    let tu = x.to_bits();
    let at = tu & (!0u64 >> 1); // |x|
    let mut i = (at >> 51) as i64 - 2030; // -2030 <= i <= 2065
    if at < 0x3f7b21c475e6362a {
        // |x| < 0x1.b21c475e6362ap-8
        if at == 0 {
            return x; // atan(+/-0) = +/-0
        }
        const CH2: [f64; 4] = [
            hf!("-0x1.5555555555555p-2"),
            hf!("0x1.99999999998c1p-3"),
            hf!("-0x1.249249176aecp-3"),
            hf!("0x1.c711fd121ae8p-4"),
        ];
        if at < 0x3e40000000000000 {
            // |x| < 0x1p-27
            return fma(hf!("-0x1p-54"), x, x);
        }
        let x2 = x * x;
        let x3 = x * x2;
        let x4 = x2 * x2;
        let f = x3 * ((CH2[0] + x2 * CH2[1]) + x4 * (CH2[2] + x2 * CH2[3]));
        let epsp = f * hf!("0x1.6p-50");
        let epsm = f * hf!("0x1.6p-51");
        let ub = (f + epsp) + x;
        let lb = (f - epsm) + x;
        if ub == lb {
            return ub;
        }
        return atan_refine2(x, ub);
    }
    let (h, ah, mut al);
    if at > 0x4062ded8e34a9035 {
        // |x| > 0x1.2ded8e34a9035p+7
        ah = hf!("0x1.921fb54442d18p+0").copysign(x);
        al = hf!("0x1.1a62633145c07p-54").copysign(x);
        if at >= 0x434d02967c31cdb5 {
            // |x| >= 0x1.d02967c31cdb5p+53
            if at > (0x7ffu64 << 52) {
                return x + x; // NaN
            }
            return ah + al;
        }
        h = -1.0 / x;
    } else {
        // 0x1.b21c475e6362ap-8 <= |x| <= 0x1.2ded8e34a9035p+7, so 1 <= i <= 30
        let u = tu & (!0u64 >> 13);
        let ut = u >> (51 - 16);
        let ut2 = ut.wrapping_mul(ut) >> 16;
        let c = &ATAN_C[i as usize];
        i = (((c[0] as u64) << 16)
            .wrapping_add(ut.wrapping_mul(c[1] as u64))
            .wrapping_sub(ut2.wrapping_mul(c[2] as u64))
            >> (16 + 9)) as i64;
        let ta = 1.0f64.copysign(x) * ATAN_A[i as usize][0];
        let id = 1.0f64.copysign(x) * i as f64;
        al = 1.0f64.copysign(x) * ATAN_A[i as usize][1] + hf!("0x1.8469898cc517p-55") * id;
        h = (x - ta) / (1.0 + x * ta);
        ah = hf!("0x1.921fb54442dp-7") * id;
    }
    let h2 = h * h;
    let h4 = h2 * h2;
    let f = (CH[0] + h2 * CH[1]) + h4 * (CH[2] + h2 * CH[3]);
    al = fma(h, f, al);
    let e = h * hf!("0x3.fp-52");
    let ub = (al + e) + ah;
    let lb = (al - e) + ah;
    if ub == lb {
        return ub;
    }
    atan_refine2(x, ub)
}

// atan's tables. ATAN_A[j] = {tan(pi/256*j), atan(that) - pi/256*j};
// ATAN_C holds a crude piecewise quadratic of atan, for finding j.
const ATAN_A: [[f64; 2]; 129] = [
    [hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("0x1.9224e047e368ep-7"), hf!("0x1.a3ca6c727c59dp-62")],
    [hf!("0x1.92346247a91fp-6"), hf!("0x1.138b0ef96a186p-64")],
    [hf!("0x1.2dbaae9a05dbp-5"), hf!("0x1.36e7f8a3f5e42p-59")],
    [hf!("0x1.927278a3b1162p-5"), hf!("-0x1.ac986efb92662p-64")],
    [hf!("0x1.f7495ea3f3783p-5"), hf!("0x1.06ec8011ee816p-59")],
    [hf!("0x1.2e239ccff3831p-4"), hf!("-0x1.858437d431332p-58")],
    [hf!("0x1.60b9f7597fdecp-4"), hf!("-0x1.cebd13eb7c513p-60")],
    [hf!("0x1.936bb8c5b2da2p-4"), hf!("-0x1.840cac0d81db5p-58")],
    [hf!("0x1.c63ce377fc802p-4"), hf!("0x1.400b0fdaa109ep-58")],
    [hf!("0x1.f93183a8db9e9p-4"), hf!("0x1.0e04e06c86e72p-59")],
    [hf!("0x1.1626d85a91e7p-3"), hf!("0x1.f7ad829163ca7p-59")],
    [hf!("0x1.2fcac73a6064p-3"), hf!("-0x1.2680735ce2cd8p-58")],
    [hf!("0x1.4986a74cf4e57p-3"), hf!("-0x1.90559690b42e4p-57")],
    [hf!("0x1.635c990ce0d36p-3"), hf!("0x1.91d29110b41aap-58")],
    [hf!("0x1.7d4ec54fb5968p-3"), hf!("-0x1.ea90e2718278p-59")],
    [hf!("0x1.975f5e0553158p-3"), hf!("-0x1.dc82ac14e3e1cp-61")],
    [hf!("0x1.b1909efd8b762p-3"), hf!("-0x1.73a10fd13daafp-58")],
    [hf!("0x1.cbe4ceb4b4cf2p-3"), hf!("-0x1.3a7ffbeabda0bp-57")],
    [hf!("0x1.e65e3f27c9f2ap-3"), hf!("-0x1.db6627a24d523p-57")],
    [hf!("0x1.007fa758626aep-2"), hf!("-0x1.45f97dd3099f6p-57")],
    [hf!("0x1.0de53475f3b3cp-2"), hf!("-0x1.6293f68741816p-57")],
    [hf!("0x1.1b6103d3597e9p-2"), hf!("-0x1.ab240d40633e9p-57")],
    [hf!("0x1.28f459ecad74dp-2"), hf!("-0x1.de34d14e832ep-61")],
    [hf!("0x1.36a08355c63dcp-2"), hf!("0x1.af540d9fb4926p-57")],
    [hf!("0x1.4466d542bac92p-2"), hf!("0x1.da60fdbc82ac4p-57")],
    [hf!("0x1.5248ae1701b17p-2"), hf!("-0x1.92a601170138ap-56")],
    [hf!("0x1.604775fbb27dfp-2"), hf!("-0x1.7f1fca1d5d15bp-57")],
    [hf!("0x1.6e649f7d78649p-2"), hf!("-0x1.4e223ea716c7bp-57")],
    [hf!("0x1.7ca1a832d0f84p-2"), hf!("0x1.b24c824ac51fcp-56")],
    [hf!("0x1.8b00196b3d022p-2"), hf!("0x1.4314cd132ba43p-57")],
    [hf!("0x1.998188e816bfp-2"), hf!("-0x1.11f1e0817879ap-56")],
    [hf!("0x1.a827999fcef32p-2"), hf!("-0x1.c3dea4dbad538p-57")],
    [hf!("0x1.b6f3fc8c61e5bp-2"), hf!("0x1.60d1b780ee3ebp-57")],
    [hf!("0x1.c5e87185e67b6p-2"), hf!("-0x1.ab5edb7dfa545p-59")],
    [hf!("0x1.d506c82a2c8p-2"), hf!("-0x1.8e1437048b5bdp-57")],
    [hf!("0x1.e450e0d273e7ap-2"), hf!("-0x1.06951c97b050fp-56")],
    [hf!("0x1.f3c8ad985d9eep-2"), hf!("-0x1.14af9522ab518p-59")],
    [hf!("0x1.01b819b5a7cf7p-1"), hf!("-0x1.aba0d7d97d1f2p-56")],
    [hf!("0x1.09a4c59bd0d4dp-1"), hf!("0x1.095bc4ebc2c42p-59")],
    [hf!("0x1.11ab7190834ecp-1"), hf!("0x1.798826fa27774p-55")],
    [hf!("0x1.19cd3fe8e405dp-1"), hf!("0x1.008f6258fc98fp-55")],
    [hf!("0x1.220b5ef047825p-1"), hf!("-0x1.462af7ceb7de6p-58")],
    [hf!("0x1.2a6709a74f289p-1"), hf!("-0x1.1184dfd78b472p-56")],
    [hf!("0x1.32e1889047ffdp-1"), hf!("0x1.9141876dc40c5p-56")],
    [hf!("0x1.3b7c3289ed6f3p-1"), hf!("0x1.481c20189726cp-55")],
    [hf!("0x1.44386db9ce5dbp-1"), hf!("0x1.2e851bd025441p-55")],
    [hf!("0x1.4d17b087b265dp-1"), hf!("0x1.13ada9b8bc419p-56")],
    [hf!("0x1.561b82ab7f99p-1"), hf!("-0x1.05b4c3c4cbee8p-55")],
    [hf!("0x1.5f457e4f4812ep-1"), hf!("-0x1.5619249bd96f1p-55")],
    [hf!("0x1.6897514751db6p-1"), hf!("-0x1.b0a0fbcafc671p-57")],
    [hf!("0x1.7212be621be6dp-1"), hf!("-0x1.19ff2dc66da45p-55")],
    [hf!("0x1.7bb99ed2990cfp-1"), hf!("0x1.1320449592d92p-55")],
    [hf!("0x1.858de3b716571p-1"), hf!("-0x1.1fddcd2f3da8ep-55")],
    [hf!("0x1.8f9197bf85eebp-1"), hf!("0x1.d44a42e35cc97p-57")],
    [hf!("0x1.99c6e0f634394p-1"), hf!("-0x1.585a178b4a18dp-56")],
    [hf!("0x1.a43002ae4285p-1"), hf!("0x1.f95a531b3a97p-57")],
    [hf!("0x1.aecf5f9ba35a6p-1"), hf!("-0x1.96c2d43ca3392p-60")],
    [hf!("0x1.b9a77c18c1af2p-1"), hf!("-0x1.a5bed94b05defp-57")],
    [hf!("0x1.c4bb009e77983p-1"), hf!("0x1.54509d2bff511p-59")],
    [hf!("0x1.d00cbc7384d2ep-1"), hf!("-0x1.b4c867cef300cp-57")],
    [hf!("0x1.db9fa89953fcfp-1"), hf!("-0x1.ddfac663d6bc6p-62")],
    [hf!("0x1.e776eafc91706p-1"), hf!("-0x1.a510683ff7cb6p-56")],
    [hf!("0x1.f395d9f0e3c92p-1"), hf!("0x1.4fdcd8e4e871p-59")],
    [hf!("0x1p+0"), hf!("0x0p+0")],
    [hf!("0x1.065c900aaf2d8p+0"), hf!("-0x1.deec7fc9042adp-55")],
    [hf!("0x1.0ce29d0883c99p+0"), hf!("-0x1.395ae45e0657dp-55")],
    [hf!("0x1.139447e6a86eep+0"), hf!("0x1.332cf301a97f3p-55")],
    [hf!("0x1.1a73d55278c4bp+0"), hf!("-0x1.6cc8c4b78213bp-55")],
    [hf!("0x1.2183b0c4573ffp+0"), hf!("0x1.70a90841da57ap-55")],
    [hf!("0x1.28c66fdaf8f09p+0"), hf!("-0x1.ba39bad450eep-57")],
    [hf!("0x1.303ed61109e2p+0"), hf!("-0x1.8692946d9f93cp-55")],
    [hf!("0x1.37efd8d87607ep+0"), hf!("0x1.3b711bf765b58p-57")],
    [hf!("0x1.3fdca42847507p+0"), hf!("0x1.c21387985b081p-56")],
    [hf!("0x1.48089f8bf42ccp+0"), hf!("-0x1.7ddb19d3d0efcp-55")],
    [hf!("0x1.507773c537eadp+0"), hf!("-0x1.f5e354cf971f3p-56")],
    [hf!("0x1.592d11142fa55p+0"), hf!("-0x1.00f0ad675330dp-56")],
    [hf!("0x1.622db63c8ecc2p+0"), hf!("-0x1.2c93f50ab2c0ep-55")],
    [hf!("0x1.6b7df862652p+0"), hf!("0x1.bec391adc37d5p-56")],
    [hf!("0x1.7522cbdd428a8p+0"), hf!("-0x1.9686ddc9ffcf5p-57")],
    [hf!("0x1.7f218e25a7461p+0"), hf!("-0x1.8d16529514246p-56")],
    [hf!("0x1.89801106cc709p+0"), hf!("-0x1.092f51e9c2803p-55")],
    [hf!("0x1.9444a7462122ap+0"), hf!("-0x1.07c06755404c4p-55")],
    [hf!("0x1.9f7632fa9e871p+0"), hf!("0x1.02e0d43abc92bp-55")],
    [hf!("0x1.ab1c35d8a74eap+0"), hf!("0x1.d0184e48af6f7p-58")],
    [hf!("0x1.b73ee3c3ef16ap+0"), hf!("0x1.73be957380bc2p-56")],
    [hf!("0x1.c3e738086bc0fp+0"), hf!("-0x1.02b6e26c84462p-56")],
    [hf!("0x1.d11f0dae40609p+0"), hf!("0x1.25c4f3ffa6e1fp-58")],
    [hf!("0x1.def13b73c1406p+0"), hf!("-0x1.e302db3c6823fp-58")],
    [hf!("0x1.ed69b4153a45dp+0"), hf!("0x1.3207830326c0ep-56")],
    [hf!("0x1.fc95abad6cf4ap+0"), hf!("-0x1.6308cee7927bfp-57")],
    [hf!("0x1.0641e192ceab3p+1"), hf!("-0x1.0147ebf0df4c5p-56")],
    [hf!("0x1.0ea21d716fbf7p+1"), hf!("-0x1.168533cc41d8bp-56")],
    [hf!("0x1.17749711a6679p+1"), hf!("-0x1.52a0b0333e9c5p-57")],
    [hf!("0x1.20c36c6a7f38ep+1"), hf!("0x1.8659eece35395p-57")],
    [hf!("0x1.2a99f50fd4f4fp+1"), hf!("0x1.20fcad18cb36fp-55")],
    [hf!("0x1.3504f333f9de6p+1"), hf!("-0x1.52afdbd5a8c74p-56")],
    [hf!("0x1.4012ce2586a17p+1"), hf!("-0x1.9747a792907d7p-56")],
    [hf!("0x1.4bd3d87fe065p+1"), hf!("0x1.90c59393b52c8p-56")],
    [hf!("0x1.585aa4e1530fap+1"), hf!("0x1.af6934f13a3a8p-56")],
    [hf!("0x1.65bc6cc825147p+1"), hf!("-0x1.8534dcab5ad3ep-59")],
    [hf!("0x1.74118e4b6a7c8p+1"), hf!("-0x1.555aa8bfca9a1p-56")],
    [hf!("0x1.837626d70fdb8p+1"), hf!("-0x1.56b3fee9ca72bp-58")],
    [hf!("0x1.940ad30abc792p+1"), hf!("0x1.4b3fdd4fdc06cp-58")],
    [hf!("0x1.a5f59e90600ddp+1"), hf!("0x1.285d367c55ddcp-57")],
    [hf!("0x1.b9633283b6d14p+1"), hf!("-0x1.8712976f17a16p-59")],
    [hf!("0x1.ce885653127e7p+1"), hf!("-0x1.abe8ab65d49fcp-60")],
    [hf!("0x1.e5a3de972a377p+1"), hf!("0x1.cd9be81ad764bp-58")],
    [hf!("0x1.ff01305ecd8dcp+1"), hf!("0x1.742c2922656fap-59")],
    [hf!("0x1.0d7dc7cff4c9ep+2"), hf!("-0x1.7c842978bee09p-56")],
    [hf!("0x1.1d0143e71565fp+2"), hf!("0x1.7bc7dea7c3c03p-57")],
    [hf!("0x1.2e4ff1626b949p+2"), hf!("0x1.aefbe25b404e9p-59")],
    [hf!("0x1.41bfee2424771p+2"), hf!("-0x1.4bcfaaa95cb2cp-60")],
    [hf!("0x1.57be4eaa5e11bp+2"), hf!("0x1.0fe741e4ec679p-58")],
    [hf!("0x1.70d751908c1b1p+2"), hf!("0x1.fe74a5b0ec709p-58")],
    [hf!("0x1.8dc25c117782bp+2"), hf!("0x1.0ca1c19f710efp-58")],
    [hf!("0x1.af73f4ca3310fp+2"), hf!("0x1.2867b40ba77d6p-58")],
    [hf!("0x1.d7398d15e70dbp+2"), hf!("0x1.0fd4e0d4b1547p-57")],
    [hf!("0x1.0372fb36b87e2p+3"), hf!("0x1.c16c9ecc1621dp-58")],
    [hf!("0x1.208dbdae055efp+3"), hf!("0x1.6b81a36e75e8cp-58")],
    [hf!("0x1.44e6c595afdccp+3"), hf!("-0x1.7c22045771848p-58")],
    [hf!("0x1.7398c57f3f1adp+3"), hf!("0x1.970503be105cp-58")],
    [hf!("0x1.b1d03c03d2f7fp+3"), hf!("-0x1.f299d010aead2p-60")],
    [hf!("0x1.046e9fe60a77ep+4"), hf!("0x1.d2b61deff33ecp-58")],
    [hf!("0x1.45affed201b55p+4"), hf!("0x1.0e84d9567203ap-64")],
    [hf!("0x1.b267195b1ffaep+4"), hf!("-0x1.ad44b44b92653p-64")],
    [hf!("0x1.45e2455e4aaa7p+5"), hf!("-0x1.296d577b5e21dp-60")],
    [hf!("0x1.45eed6854ce99p+6"), hf!("0x1.2db53886013cap-63")],
    [0.0, 0.0],
];
const ATAN_C: [[u16; 3]; 31] = [
    [419, 81, 0],
    [500, 81, 0],
    [582, 163, 0],
    [745, 163, 0],
    [908, 326, 0],
    [1234, 326, 0],
    [1559, 651, 0],
    [2210, 650, 1],
    [2860, 1299, 3],
    [4156, 1293, 4],
    [5444, 2569, 24],
    [7989, 2520, 32],
    [10476, 4917, 168],
    [15224, 4576, 200],
    [19601, 8341, 838],
    [27105, 6648, 731],
    [33036, 10210, 1998],
    [41266, 6292, 1117],
    [46469, 7926, 2048],
    [52375, 4038, 849],
    [55587, 4591, 1291],
    [58906, 2172, 479],
    [60612, 2390, 688],
    [62325, 1107, 247],
    [63192, 1207, 349],
    [64056, 556, 124],
    [64491, 605, 175],
    [64923, 278, 62],
    [65141, 303, 88],
    [65358, 139, 31],
    [65467, 151, 44],
];
const ATAN_REFINE_CH: [[f64; 2]; 3] = [
    [hf!("-0x1.5555555555555p-2"), hf!("-0x1.5555555555555p-56")],
    [hf!("0x1.999999999999ap-3"), hf!("-0x1.999999999bcb8p-57")],
    [hf!("-0x1.2492492492492p-3"), hf!("-0x1.249242093c016p-57")],
];
const ATAN_REFINE_CL: [f64; 4] = [
    hf!("0x1.c71c71c71c71cp-4"),
    hf!("-0x1.745d1745d1265p-4"),
    hf!("0x1.3b13b115bcbc4p-4"),
    hf!("-0x1.1107c41ad3253p-4"),
];
const ATAN_DB: [[f64; 3]; 12] = [
    [hf!("0x1.0dc89a3b5501p-7"), hf!("0x1.0dc70ac228717p-7"), hf!("0x1p-61")],
    [hf!("0x1.e3fb41d2d226p-8"), hf!("0x1.e3f9013a852f8p-8"), hf!("0x1p-62")],
    [hf!("0x1.7ba49f739829fp-1"), hf!("0x1.46ac372243536p-1"), hf!("0x1p-109")],
    [hf!("0x1.a933fe176b375p-3"), hf!("0x1.a33f32ac5ceb5p-3"), hf!("-0x1p-112")],
    [hf!("0x1.bb04a79820063p-8"), hf!("0x1.bb02ed5c5e956p-8"), hf!("-0x1p-115")],
    [hf!("0x1.cd30a9499618bp-8"), hf!("0x1.cd2eb65f92a46p-8"), hf!("-0x1p-112")],
    [hf!("0x1.f44aa37b8e66bp-7"), hf!("0x1.f440b04187c87p-7"), hf!("-0x1p-112")],
    [hf!("0x1.fd2ac95e57ef9p-8"), hf!("0x1.fd2829febc03ap-8"), hf!("-0x1p-112")],
    [hf!("0x1.6419079bbf601p-6"), hf!("0x1.640aade8f5427p-6"), hf!("0x1p-114")],
    [hf!("0x1.7ba49f739829fp-1"), hf!("0x1.46ac372243536p-1"), hf!("0x1p-110")],
    [hf!("0x1.d768804487b07p-3"), hf!("0x1.cf5676f373ec1p-3"), hf!("-0x1p-110")],
    [hf!("0x1.bb04a79820063p-8"), hf!("0x1.bb02ed5c5e956p-8"), hf!("-0x1p-115")],
];

// ---------------------------------------------------------------------------
// Tint: CORE-MATH's 192-bit floating point, for atan2's accurate path
//
// From src/binary64/atan2/tint.h:
//   Fast 192-bit arithmetic routines.
//   Copyright (c) 2023-2024 Paul Zimmermann and Alexei Sibidanov
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

/// (-1)^sgn * (h/2^64 + m/2^128 + l/2^192) * 2^ex, with h's top bit set
/// (or h = m = l = 0 for zero). `hm` holds h and m as one 128-bit integer,
/// as the C union's `_h` does.
#[derive(Clone, Copy)]
struct Tint {
    hm: u128,
    l: u64,
    ex: i64,
    sgn: u64,
}

impl Tint {
    const fn new(h: u64, m: u64, l: u64, ex: i64, sgn: u64) -> Tint {
        Tint { hm: ((h as u128) << 64) | m as u128, l, ex, sgn }
    }
    #[inline(always)]
    fn h(&self) -> u64 {
        (self.hm >> 64) as u64
    }
    #[inline(always)]
    fn m(&self) -> u64 {
        self.hm as u64
    }
    #[inline(always)]
    fn set(&mut self, h: u64, m: u64, l: u64) {
        self.hm = ((h as u128) << 64) | m as u128;
        self.l = l;
    }
}

const TINT_ZERO: Tint = Tint::new(0, 0, 0, -1076, 0);
const TINT_ONE: Tint = Tint::new(0x8000000000000000, 0, 0, 1, 0);
/// pi, error < 2^-196.96
const TINT_PI: Tint = Tint::new(0xc90fdaa22168c234, 0xc4c6628b80dc1cd1, 0x29024e088a67cc74, 2, 0);
/// pi/2, error < 2^-197.96
const TINT_PI2: Tint = Tint::new(0xc90fdaa22168c234, 0xc4c6628b80dc1cd1, 0x29024e088a67cc74, 1, 0);

/// Product, error < 10 ulps (2^-187.67 relative).
fn mul_tint(a: &Tint, b: &Tint) -> Tint {
    let mut ex = a.ex + b.ex;
    let sgn = a.sgn ^ b.sgn;
    let (ah, am, al) = (a.h() as u128, a.m() as u128, a.l as u128);
    let (bh, bm, bl) = (b.h() as u128, b.m() as u128, b.l as u128);
    let rh = ah * bh;
    let rm1 = ah * bm;
    let rm2 = am * bh;
    let mut rl1 = ah * bl;
    let rl2 = am * bm;
    let rl3 = al * bh;
    let mut r_h = (rh >> 64) as u64;
    let mut r_m = rh as u64;
    // accumulate rm1
    let mut r_l = rm1 as u64;
    let mut h = (rm1 >> 64) as u64;
    r_m = r_m.wrapping_add(h);
    r_h = r_h.wrapping_add((r_m < h) as u64);
    // accumulate rm2
    let mut l = rm2 as u64;
    h = (rm2 >> 64) as u64;
    r_l = r_l.wrapping_add(l);
    let mut cm = (r_l < l) as u64;
    r_m = r_m.wrapping_add(h);
    r_h = r_h.wrapping_add((r_m < h) as u64);
    // accumulate rl1 + rl2 + rl3
    rl1 = (rl1 >> 64) + (rl2 >> 64) + (rl3 >> 64);
    l = rl1 as u64;
    cm += (rl1 >> 64) as u64;
    r_l = r_l.wrapping_add(l);
    cm += (r_l < l) as u64;
    // accumulate cm
    r_m = r_m.wrapping_add(cm);
    r_h = r_h.wrapping_add((r_m < cm) as u64);
    if r_h >> 63 == 0 {
        // normalise
        r_h = (r_h << 1) | (r_m >> 63);
        r_m = (r_m << 1) | (r_l >> 63);
        r_l <<= 1;
        ex -= 1;
    }
    let mut r = Tint { hm: 0, l: 0, ex, sgn };
    r.set(r_h, r_m, r_l);
    r
}

fn cmp_tint_abs(a: &Tint, b: &Tint) -> i32 {
    let za = a.h() == 0;
    let zb = b.h() == 0;
    if za {
        return if zb { 0 } else { -1 };
    }
    if zb {
        return 1;
    }
    if a.ex != b.ex {
        return if a.ex > b.ex { 1 } else { -1 };
    }
    if a.hm != b.hm {
        return if a.hm > b.hm { 1 } else { -1 };
    }
    if a.l != b.l {
        return if a.l > b.l { 1 } else { -1 };
    }
    0
}

/// The significand shifted right by k bits.
fn tint_rshift(b: &Tint, k: i32) -> (u128, u64) {
    if k == 0 {
        (b.hm, b.l)
    } else if k < 64 {
        (b.hm >> k, ((b.hm << (64 - k)) as u64) | (b.l >> k))
    } else if k == 64 {
        (b.hm >> k, b.hm as u64)
    } else if k < 128 {
        (b.hm >> k, (b.hm >> (k - 64)) as u64)
    } else if k < 192 {
        (0, (b.hm >> (k - 64)) as u64)
    } else {
        (0, 0)
    }
}

/// The significand shifted left by k bits.
fn tint_lshift(hm: u128, l: u64, k: i32) -> (u128, u64) {
    if k == 0 {
        (hm, l)
    } else if k < 64 {
        ((hm << k) | (l >> (64 - k)) as u128, l << k)
    } else if k == 64 {
        ((hm << k) | l as u128, 0)
    } else if k < 128 {
        ((hm << k) | ((l as u128) << (k - 64)), 0)
    } else if k < 192 {
        ((l as u128) << (k - 64), 0)
    } else {
        (0, 0)
    }
}

#[inline(always)]
fn tint_clz(hm: u128, l: u64) -> u64 {
    let th = (hm >> 64) as u64;
    if th != 0 {
        th.leading_zeros() as u64
    } else if hm != 0 {
        64 + (hm as u64).leading_zeros() as u64
    } else {
        128 + l.leading_zeros() as u64
    }
}

/// Sum, error at most 2 ulps.
fn add_tint(a: &Tint, b: &Tint) -> Tint {
    let (a, b) = match cmp_tint_abs(a, b) {
        0 => {
            if a.sgn ^ b.sgn != 0 {
                return TINT_ZERO;
            }
            let mut r = *a;
            r.ex += 1;
            return r;
        }
        -1 => (b, a),
        _ => (a, b),
    };
    // |a| > |b|, so a.ex >= b.ex
    let sh = (a.ex - b.ex) as u64;
    let (mut th_, mut tl) = tint_rshift(b, sh as i32);
    let mut r = Tint { hm: 0, l: 0, ex: 0, sgn: a.sgn };
    if a.sgn ^ b.sgn != 0 {
        // a subtraction
        tl = a.l.wrapping_sub(tl);
        th_ = a.hm.wrapping_sub(th_).wrapping_sub((tl > a.l) as u128);
        let ex = tint_clz(th_, tl);
        if ex <= 1 || sh == 0 {
            let (h, l) = tint_lshift(th_, tl, ex as i32);
            r.hm = h;
            r.l = l;
            r.ex = a.ex - ex as i64;
        } else {
            // ex >= 2 and sh >= 1 (only for sh = 1): redo it without
            // neglecting b's low part
            let (bh, bl) = tint_lshift(b.hm, b.l, (ex - sh) as i32);
            let (ah, al) = tint_lshift(a.hm, a.l, ex as i32);
            let tl2 = al.wrapping_sub(bl);
            let th2 = ah.wrapping_sub(bh).wrapping_sub((tl2 > al) as u128);
            let ex1 = tint_clz(th2, tl2);
            let (h, l) = tint_lshift(th2, tl2, ex1 as i32);
            r.hm = h;
            r.l = l;
            r.ex = a.ex - (ex + ex1) as i64;
        }
    } else {
        // an addition
        let ah = a.hm;
        let al = a.l;
        r.l = al.wrapping_add(tl);
        let cl = (r.l < al) as u64;
        r.hm = ah.wrapping_add(th_);
        let mut ch = (r.hm < ah) as u64;
        r.hm = r.hm.wrapping_add(cl as u128);
        ch += (r.hm < cl as u128) as u64;
        if ch != 0 {
            r.ex = a.ex + 1;
            r.l = ((r.hm << 63) as u64) | (r.l >> 1);
            r.hm = ((ch as u128) << 127) | (r.hm >> 1);
        } else {
            r.ex = a.ex;
        }
    }
    r.sgn = a.sgn;
    r
}

/// x as a Tint, exactly (x finite and non-zero).
fn tint_fromd(x: f64) -> Tint {
    let u = x.to_bits();
    let ax = u & 0x7fffffffffffffff;
    let e = (ax >> 52) as i64;
    let (ex, h) = if e != 0 {
        (e - 0x3fe, (1u64 << 63) | (ax << 11))
    } else {
        let z = ax.leading_zeros() as i64;
        (-0x3f2 - z, ax << z)
    };
    Tint::new(h, 0, 0, ex, u >> 63)
}

/// Whether rounding a (in the normal range) cannot be decided given `err`
/// ulps of error on a.l: a lies that close to a rounding boundary. The C
/// (tint_tod) prints a report and exits here; see atan2_accurate.
fn tint_ambiguous(a: &Tint, err: u64) -> bool {
    if a.ex >= 1025 || a.ex <= -1074 {
        return false;
    }
    let mm = a.m();
    let ll = a.l;
    let low = a.h() & 0x7ff;
    (mm == 0 && (low == 0 || low == 0x400) && ll < err)
        || (!mm == 0 && (low == 0x3ff || low == 0x7ff) && !ll < err)
}

/// a as the nearest double. `err` bounds the error on a.l in ulps (0 when
/// a holds a double exactly). Callers check `tint_ambiguous` first where
/// the C would stop.
fn tint_tod(a: &Tint, err: u64) -> f64 {
    if a.ex >= 1025 {
        return if a.sgn != 0 { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let tiny = hf!("0x1p-1074");
    if a.ex <= -1074 {
        if a.ex < -1074 {
            return (if a.sgn != 0 { -tiny } else { tiny }) * 0.5;
        }
        let mid = a.h() == 1u64 << 63 && a.m() == 0 && a.l == 0;
        return (if a.sgn != 0 { -tiny } else { tiny }) * if mid { 0.5 } else { 0.75 };
    }
    let mut hh = a.h();
    let mut mm = a.m();
    let mut ll = a.l;
    let mut ex = a.ex as i32;
    let mut low = hh & 0x7ff;
    if ex <= -1022 {
        // subnormal
        let sh = -1021 - ex; // 1 <= sh <= 52
        ll = (mm << (64 - sh)) | (ll >> sh) | (ll > 0) as u64;
        mm = (hh << (64 - sh)) | (mm >> sh);
        hh >>= sh;
        low = hh & 0x7ff;
        ex += sh;
    }
    let mut h = (hh >> 11) as f64;
    let l = if err == 0 {
        0.0
    } else if low < 0x400 {
        0.25 // round toward zero
    } else if low > 0x400 {
        0.75 // round away
    } else if mm == 0 && ll == 0 {
        0.5 // the midpoint
    } else {
        0.75
    };
    let s = if a.sgn != 0 { -1.0 } else { 1.0 };
    h = fma(l, s, s * h);
    h *= hf!("0x1p-52");
    // -1021 <= ex <= 1024, so 2^(ex-1) neither underflows nor overflows
    h * exp_as_ldexp(1.0, (ex - 1) as i64)
}

/// 1/A (A non-zero), absolute error < 2^-103.9 for 1 <= r <= 2.
fn inv_tint(a_t: &Tint) -> Tint {
    let mut a = tint_tod(a_t, 0); // exact
    let subnormal = a.abs() < hf!("0x1p-1022");
    if subnormal {
        a *= hf!("0x1p53");
    }
    let mut r = tint_fromd(1.0 / a);
    if subnormal {
        r.ex += 53;
    }
    // Newton: r1 = r0 + r0*(1 - a*r0)
    let mut q = mul_tint(a_t, &r);
    q.sgn = 1 - q.sgn;
    q = add_tint(&TINT_ONE, &q);
    q = mul_tint(&r, &q);
    add_tint(&r, &q)
}

/// b/a (a non-zero), relative error < 2^-185.53.
fn div_tint(b: &Tint, a: &Tint) -> Tint {
    let y = inv_tint(a);
    let r = mul_tint(&y, b);
    // Karp-Markstein: r1 = r0 + y*(b - a*r0)
    let mut z = mul_tint(a, &r);
    z.sgn = 1 - z.sgn;
    z = add_tint(b, &z);
    z = mul_tint(&y, &z);
    add_tint(&r, &z)
}

// ---------------------------------------------------------------------------
// atan2
//
// From src/binary64/atan2/atan2.c:
//   Correctly-rounded atan2 function for two binary64 values.
//   Copyright (c) 2024-2025 Paul Zimmermann and Alexei Sibidanov
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

/// pi = PI_H + PI_L, error < 2^-108.041; pi/2 and pi/4 likewise.
const ATAN2_PI_H: f64 = hf!("0x1.921fb54442d18p+1");
const ATAN2_PI_L: f64 = hf!("0x1.1a62633145c07p-53");
const ATAN2_PI_OVER2_H: f64 = hf!("0x1.921fb54442d18p+0");
const ATAN2_PI_OVER2_L: f64 = hf!("0x1.1a62633145c07p-54");

/// The accurate path: a [29,29] rational approximation of atan on [0, 1]
/// in 192-bit arithmetic.
#[cold]
fn atan2_accurate(y: f64, x: f64) -> f64 {
    // when t = y/x is small and exact and x > 0, atan(t) rounds to t
    let t = y / x;
    if t == 0.0 {
        if x > 0.0 {
            return t;
        }
        return if y > 0.0 { ATAN2_PI_H + ATAN2_PI_L } else { -ATAN2_PI_H - ATAN2_PI_L };
    }
    let mut corr = fma(t, x, -y);
    if corr == 0.0 && x > 0.0 && t.abs() <= hf!("0x1.d12ed0af1a27fp-27") {
        // t is exact
        if y.abs() >= hf!("0x1p-915") {
            return fma(t, hf!("-0x1p-54"), t);
        }
        // scale so that t*x - y cannot underflow
        corr = fma(t * hf!("0x1p105"), x, -y * hf!("0x1p105"));
        if corr == 0.0 {
            return fma(t, hf!("-0x1p-54"), t);
        }
    }
    let inv = y.abs() > x.abs();
    let mut z = if inv {
        div_tint(&tint_fromd(x), &tint_fromd(y))
    } else {
        div_tint(&tint_fromd(y), &tint_fromd(x))
    };
    // |y/x| < 2^-96 with x > 0: atan(y/x) rounds as y/x nudged toward zero
    if !inv && x > 0.0 && z.ex <= -96 {
        let l = z.l.wrapping_sub(2);
        let m = z.m().wrapping_sub((l < 2) as u64);
        let h = z.h().wrapping_sub((m < 1) as u64);
        z.set(h, m, l);
        return tint_tod(&z, 1);
    }
    // the approximation is for z > 0
    let sz = z.sgn;
    z.sgn = 0;
    let mut p = ATAN2_P[29];
    let mut q = ATAN2_Q[29];
    for i in (0..29).rev() {
        p = mul_tint(&p, &z);
        q = mul_tint(&q, &z);
        p = add_tint(&p, &ATAN2_P[i]);
        q = add_tint(&q, &ATAN2_Q[i]);
    }
    p = mul_tint(&p, &z);
    z = div_tint(&p, &q);
    let mut err = 662; // error bound in ulps for inv = 0 and x > 0
    z.sgn = sz;
    // z approximates atan(y/x), or atan(x/y) if inv, in (-pi/4, pi/4)
    if inv {
        if z.sgn == 0 {
            z.sgn = 1;
            z = add_tint(&TINT_PI2, &z); // pi/2 - atan(x/y)
        } else {
            z = add_tint(&TINT_PI2, &z);
            z.sgn = 1; // -pi/2 - atan(x/y)
        }
        err = 524;
    }
    // x < 0: the opposite quadrant
    if x < 0.0 {
        if z.sgn == 0 {
            z.sgn = 1;
            z = add_tint(&TINT_PI, &z);
            z.sgn = 1;
        } else {
            z = add_tint(&TINT_PI, &z);
        }
        err = 266;
    }
    // DEVIATION FROM THE C (commit e2e6db2d). Where the rounding cannot be
    // decided, the C prints "Unexpected worst-case found" and exits. 25
    // inputs in CORE-MATH's own atan2.wc reach that point, all with x > 0
    // and a tiny y/x (around 2^-47 to 2^-52), where atan(y/x) - y/x is
    // about -(y/x)^3/3, under 2^-43 ulp. For each of them the correctly
    // rounded atan2 is the rounded quotient t (checked with MPFR, with
    // mpmath at 600 bits, and with the exact bracket from the alternating
    // series), while rounding z anyway gives the wrong last bit for 2 of
    // them. So here, and only here, the answer is t. This is checked on
    // every input known to reach this point, not proved for all of them.
    // (The C's own shortcut for tiny |t|, kept under `#if 0`, is not used:
    // switched on, it is wrong for 34 of the 229,270 inputs it was tested
    // on, all with subnormal results.)
    if tint_ambiguous(&z, err) && !inv && x > 0.0 {
        return t;
    }
    tint_tod(&z, err)
}

/// Zeros, infinities and NaNs.
#[cold]
fn atan2_special(y0: f64, x0: f64) -> f64 {
    let iy = y0.to_bits();
    let ix = x0.to_bits();
    let aiy = iy << 1;
    let aix = ix << 1;
    const INF2: u64 = 0x7ff << 53;
    if aiy >= INF2 || aix >= INF2 {
        if aiy > INF2 || aix > INF2 {
            return y0 + x0; // NaN
        }
        if aiy == INF2 && aix == INF2 {
            // atan2(+/-Inf, -Inf) = +/-3pi/4, atan2(+/-Inf, +Inf) = +/-pi/4
            const FINF: [[f64; 2]; 2] = [
                [hf!("0x1p-55"), hf!("0x1.921fb54442d18p-1")],
                [hf!("0x1p-54"), hf!("0x1.2d97c7f3321d2p+1")],
            ];
            let k = (ix >> 63) as usize;
            return FINF[k][1].copysign(y0) + FINF[k][0].copysign(y0);
        }
        if aix == INF2 {
            if x0 < 0.0 {
                return ATAN2_PI_H.copysign(y0) + ATAN2_PI_L.copysign(y0);
            }
            return 0.0f64.copysign(y0);
        }
        // y = +/-Inf, x finite
        return ATAN2_PI_OVER2_H.copysign(y0) + ATAN2_PI_OVER2_L.copysign(y0);
    }
    if aiy == 0 || aix == 0 {
        if aiy == 0 && aix == 0 {
            if ix == 0 {
                return y0; // atan2(+/-0, +0) = +/-0
            }
            // atan2(+/-0, -0) = +/-pi
            return if iy == 0 { ATAN2_PI_H + ATAN2_PI_L } else { -ATAN2_PI_H - ATAN2_PI_L };
        }
        if aiy == 0 {
            if x0 > 0.0 {
                return y0 / x0; // +/-0
            }
            return if iy >> 63 == 0 { ATAN2_PI_H + ATAN2_PI_L } else { -ATAN2_PI_H - ATAN2_PI_L };
        }
        // x = +/-0
        return if y0 > 0.0 {
            ATAN2_PI_OVER2_H + ATAN2_PI_OVER2_L
        } else {
            -ATAN2_PI_OVER2_H - ATAN2_PI_OVER2_L
        };
    }
    0.0
}

/// atan(y/x) in the right quadrant, correctly rounded.
pub fn cr_atan2(y0: f64, x0: f64) -> f64 {
    const MASK: u64 = 0x7fffffffffffffff;
    let iy = y0.to_bits();
    let ix = x0.to_bits();
    let aiy = iy & MASK;
    if aiy == 0 || aiy >= 0x7ff << 52 {
        return atan2_special(y0, x0);
    }
    let aix = ix & MASK;
    if aix == 0 || aix >= 0x7ff << 52 {
        return atan2_special(y0, x0);
    }
    let ax = x0.abs();
    let ay = y0.abs();
    let mut x = ax.max(ay);
    let mut y = ax.min(ay);
    let sy = iy >> 63;
    let sx = ix >> 63;
    let gt = (aix < aiy) as u64;
    let dxy = aix.wrapping_sub(aiy) ^ gt.wrapping_neg();
    if dxy >= 53u64 << 52 {
        return atan2_accurate(y0, x0);
    }
    let sgn = if (gt ^ sx ^ sy) != 0 { -1.0 } else { 1.0 }; // the sign of asgn[...]
    let kw = (sx << 2 | sy << 1 | gt) as usize;
    let jj = (y / x + (2.0 + 1.0 / 128.0)).to_bits();
    let jt = ((jj >> (52 - 7)) & 127) as usize;
    let mut fh = ATAN2_F2[jt][1] * sgn;
    let mut fl = ATAN2_F2[jt][0] * sgn;
    fh += ATAN2_O[kw][0];
    fl += ATAN2_O[kw][1];
    if x < hf!("0x1p-920") {
        x *= hf!("0x1p920");
        y *= hf!("0x1p920");
    }
    if x > hf!("0x1p1022") && jt != 0 {
        x *= hf!("0x1p-1");
        y *= hf!("0x1p-1");
    }
    let t0 = ATAN2_T2[jt];
    let zn = fma(-t0, x, y);
    let zd = fma(t0, y, x);
    let mut z = zn / zd;
    const B: [f64; 3] = [
        hf!("-0x1.55555555554d2p-2"),
        hf!("0x1.999999860e1cap-3"),
        hf!("-0x1.248ad469844a1p-3"),
    ];
    let mut z2 = z * z;
    z *= sgn;
    let dz = (z * z2) * (B[0] + z2 * (B[1] + z2 * B[2]));
    // bound from 1.1e10 random argument pairs rounding up, plus 2.5%
    let mut eps = z.abs() * hf!("0x1.051p-51") + hf!("0x1p-90");
    let (rh, zr) = fasttwosum(fh, z);
    let rl = (fl + dz) + zr;
    let mut lb = rh + (rl - eps);
    let mut ub = rh + (rl + eps);
    if lb != ub {
        let mut dh = y * t0;
        let mut dl = fma(y, t0, -dh);
        let (dh2, e) = fasttwosum(x, dh);
        dh = dh2;
        let rdh = 1.0 / dh;
        dl += e;
        let mut nh = x * t0;
        let mut nl = fma(x, t0, -nh);
        let dt = y - nh;
        let y1 = dt + nh;
        if y1 == y {
            let (a, b) = fasttwosum(dt, -nl);
            nh = a;
            nl = b;
        } else {
            let (a, b) = fasttwosum(dt, (y - y1) - nl);
            nh = a;
            nl = b;
        }
        let mut zh = nh * rdh;
        z2 = zh * zh;
        let mut zl = rdh * (fma(dh, -zh, nh) + (nl - (nh * rdh) * dl));
        const B2: [f64; 4] = [
            hf!("-0x1.5555555555555p-2"),
            hf!("0x1.999999999755ep-3"),
            hf!("-0x1.24924883596f8p-3"),
            hf!("0x1.c6f7d73531bc2p-4"),
        ];
        zl += zh * z2 * ((B2[0] + z2 * B2[1]) + (z2 * z2) * (B2[2] + z2 * B2[3]));
        zh *= sgn;
        zl *= sgn;
        eps = hf!("0x1.4p-50") * (zh.abs() * z2 + hf!("0x1p-51"));
        let (fh2, fl2) = exp_fastsum(fh, fl, zh, zl);
        fh = fh2;
        fl = fl2;
        lb = fh + (fl - eps);
        ub = fh + (fl + eps);
        if lb != ub {
            return atan2_accurate(y0, x0);
        }
    }
    ub
}

// atan2's tables.
// The [29,29] rational approximation z*P(z)/Q(z) of atan(z) on [0, 1]
// (rminimax), as 192-bit numbers.
const ATAN2_P: [Tint; 30] = [
    Tint::new(0x82703f8b53112eca, 0x71ce6279d467aa45, 0x19c9b28466b6fc0, -10, 0),
    Tint::new(0xb3cf74b427d53e03, 0xee590b839e751890, 0xf2570b12bcb2381a, -8, 0),
    Tint::new(0xb08498b17b88c39a, 0x11e37821d784d8fa, 0x2795b14b84b9d78c, -6, 0),
    Tint::new(0xfd4baa7bb52b0d83, 0xb25425beb0a04dc3, 0x92008d9fb34b68ff, -5, 0),
    Tint::new(0x96541948b85fb386, 0xe0b815ace425a859, 0xbeca17c69bb4f7a0, -3, 0),
    Tint::new(0x96aaa5d4baffc590, 0xf23db783b6e4ce55, 0x2c54e054d3b69f7e, -2, 0),
    Tint::new(0x83cd41b5fa862b11, 0xad8f9d6e3eb9d833, 0x4ef470d801fa03ca, -1, 0),
    Tint::new(0xcbbc7752197cc106, 0xbc66cfb3edefa6e3, 0x568b2f9e4feb8910, -1, 0),
    Tint::new(0x8cf8f7c585767042, 0xcd92a5b9ac13d8c8, 0x43bd4a023dbe04d, 0, 0),
    Tint::new(0xafdc36d6b36139bf, 0x11df63474e3859d4, 0x42b30b2c089a2b6c, 0, 0),
    Tint::new(0xc6f8fb1463822519, 0x2f9f04cf55c10377, 0x1c44675c6d483606, 0, 0),
    Tint::new(0xcce79f10f754e315, 0x91ce47edcbc8a4ee, 0xb2a6f721ac656b42, 0, 0),
    Tint::new(0xc090384dbd77132e, 0x1dfb4d9a1d595de7, 0xe506ca899a394f70, 0, 0),
    Tint::new(0xa556ac9eee25e867, 0xd84dafa25141d203, 0xf1c7c2a5156b3ec3, 0, 0),
    Tint::new(0x81bd2677ddfcbc38, 0x1df33f27dbb60939, 0xcb4c2c73286a6c29, 0, 0),
    Tint::new(0xb9ed12169d72e8d9, 0xc81d95dcef13c227, 0x974b95796b93c332, -1, 0),
    Tint::new(0xf2df6da875b666fa, 0xc29dd3a69c274c65, 0x83b9260976c8f0c5, -2, 0),
    Tint::new(0x902d34d4db910ed8, 0x6f3ecddfd6af0a9f, 0x8e950d7e70a8e9b2, -2, 0),
    Tint::new(0x9aefa41961ce1207, 0xacd0317666753751, 0x3eaf42a53fcc6534, -3, 0),
    Tint::new(0x95db9977c5e6e263, 0x85367a63fab8a720, 0xfc2b63bd115998d8, -4, 0),
    Tint::new(0x817cb6d8236d5f4d, 0x70c7815f28909d9b, 0xc54e97155d12158, -5, 0),
    Tint::new(0xc5eec4228c352098, 0x789e56be1dee9b67, 0xba25bda81292ccc1, -7, 0),
    Tint::new(0x840c38ccfcb5dc64, 0xb55a44095bf7f312, 0x6668b8792d4ecd08, -8, 0),
    Tint::new(0x97074af7b286b19e, 0xc20aac21f3130f1d, 0x369e9fdbdd48528a, -10, 0),
    Tint::new(0x9054011c32d4b7a5, 0xc68d3c5d525f4af4, 0xeeb3c98615dee188, -12, 0),
    Tint::new(0xdddb4a2eaab2bb15, 0x753761a8f0e9aa8d, 0x3f20620cd3e075bb, -15, 0),
    Tint::new(0x80ef9a1b3e59abe5, 0x18e6afe0651fdf49, 0xd1c0329e6a702d9d, -17, 0),
    Tint::new(0xca16dd49cd30854c, 0xbad8ca379401027c, 0x1fc7f47985486f16, -21, 0),
    Tint::new(0xa0ba01b8742ba801, 0xe6dc14a9516d7f04, 0x1f5303d878905d2f, -25, 0),
    Tint::new(0x9c0440896ce6515c, 0xcf3470fa7f10ac3, 0xa9dc80682c111a9d, -59, 1),
];
const ATAN2_Q: [Tint; 30] = [
    Tint::new(0x82703f8b53112eca, 0x71ce6279d467aa45, 0x19c9b28466b6fc0, -10, 0),
    Tint::new(0xb3cf74b427d53e03, 0xee590b839e751890, 0xf2570b12bcb238cf, -8, 0),
    Tint::new(0xb33c44af0d43c9e8, 0xf4426f84614701db, 0x979e49dc5b858442, -6, 0),
    Tint::new(0x8264d256f0bf4d61, 0xee21431cc0f29764, 0xce0cc1b593ac9952, -4, 0),
    Tint::new(0x9d97c4947687b2ee, 0xef4087c49dde5229, 0x742bc6e02bfb6df8, -3, 0),
    Tint::new(0xa0f888dc7aab949e, 0xf623f19ac413db23, 0x854744a164f70ecd, -2, 0),
    Tint::new(0x8fd9c7172ab0828e, 0x1a9f72fadafc3dfb, 0xaf96a180ea297178, -1, 0),
    Tint::new(0xe38168b78a51ee15, 0x604a47815c8091eb, 0x9faaa42312e8eb30, -1, 0),
    Tint::new(0xa164ccdbb65ee133, 0xe623433c5e086402, 0xcb228afd335a245f, 0, 0),
    Tint::new(0xced0c0cbe44fac2f, 0xd7c2adfc7c5dda9e, 0xa22b4a311cf5a5b1, 0, 0),
    Tint::new(0xf0e6660438c90371, 0x3dca1a0f58f0d943, 0x8a92b9de68c4488c, 0, 0),
    Tint::new(0x8000000000000000, 0x0, 0x0, 1, 0),
    Tint::new(0xf8ea68f9ad849103, 0xb257e4bfc606967f, 0x818fa2816928c4aa, 0, 0),
    Tint::new(0xddc64eeee3506234, 0x47a33ea40a2b22e4, 0xa6a2c129ace2470a, 0, 0),
    Tint::new(0xb52ddfba2d37c8e2, 0x24551a9b19fa064a, 0x3d78c68b54bc3850, 0, 0),
    Tint::new(0x87ac113d26b683a1, 0x4e97756c38785b0b, 0xf75f0a4506931ba8, 0, 0),
    Tint::new(0xba065070b900f3d5, 0xe49d8f9f238f1eeb, 0x6805d48d67f1dcd9, -1, 0),
    Tint::new(0xe902d2a4bfc22441, 0x945cfe6c83a5b828, 0x519ebb457f8ccca0, -2, 0),
    Tint::new(0x84e405c915f7769b, 0xfaaf34c3c51dd39, 0xa97fa0ae99382c93, -2, 0),
    Tint::new(0x896da46c7e6cebb3, 0xe0afc0b6db3dbbf5, 0x61ccff6e78efff4, -3, 0),
    Tint::new(0x801a0c1a0dfefc92, 0xf8e0a97902e08d47, 0x81898e0b7d8ef0bc, -4, 0),
    Tint::new(0xd59d088930df07db, 0xa8cb00021849fbaf, 0xf80cc91aa0bddf89, -6, 0),
    Tint::new(0x9db56a6984b77231, 0xcf7c2074e0480959, 0x3316ecaa6aa4604e, -7, 0),
    Tint::new(0xcb7450d9d62d2e68, 0x9787b4265977d004, 0xba615cee00a841d7, -9, 0),
    Tint::new(0xe12a52e02b64b23e, 0x97c9139a8ced716c, 0x70a176ad2b5f16d2, -11, 0),
    Tint::new(0xd057b6d0900ed30d, 0x5e04bb17eb879a5e, 0x23ed135b60bea070, -13, 0),
    Tint::new(0x9b1f1ca22fef7ae5, 0x19a687f0a4073eee, 0x5a9ccbc8c14578b, -15, 0),
    Tint::new(0xaeba710f053aac3b, 0x30ea5d6fb116f775, 0x8a9bcfef5698f8f1, -18, 0),
    Tint::new(0x84b9ada076cd007d, 0x13e55006073f76b1, 0x4cf4259968228f3e, -21, 0),
    Tint::new(0xcca4b9046786937d, 0x233c1e691c127c1f, 0xf493e0b7a3de459a, -26, 0),
];
const ATAN2_T2: [f64; 65] = [
    hf!("0x0p+0"),
    hf!("0x1p-6"),
    hf!("0x1p-5"),
    hf!("0x1.8p-5"),
    hf!("0x1p-4"),
    hf!("0x1.4p-4"),
    hf!("0x1.8p-4"),
    hf!("0x1.cp-4"),
    hf!("0x1p-3"),
    hf!("0x1.2p-3"),
    hf!("0x1.4p-3"),
    hf!("0x1.6p-3"),
    hf!("0x1.8p-3"),
    hf!("0x1.ap-3"),
    hf!("0x1.cp-3"),
    hf!("0x1.ep-3"),
    hf!("0x1p-2"),
    hf!("0x1.1p-2"),
    hf!("0x1.2p-2"),
    hf!("0x1.3p-2"),
    hf!("0x1.4p-2"),
    hf!("0x1.5p-2"),
    hf!("0x1.6p-2"),
    hf!("0x1.7p-2"),
    hf!("0x1.8p-2"),
    hf!("0x1.9p-2"),
    hf!("0x1.ap-2"),
    hf!("0x1.bp-2"),
    hf!("0x1.cp-2"),
    hf!("0x1.dp-2"),
    hf!("0x1.ep-2"),
    hf!("0x1.fp-2"),
    hf!("0x1p-1"),
    hf!("0x1.08p-1"),
    hf!("0x1.1p-1"),
    hf!("0x1.18p-1"),
    hf!("0x1.2p-1"),
    hf!("0x1.28p-1"),
    hf!("0x1.3p-1"),
    hf!("0x1.38p-1"),
    hf!("0x1.4p-1"),
    hf!("0x1.48p-1"),
    hf!("0x1.5p-1"),
    hf!("0x1.58p-1"),
    hf!("0x1.6p-1"),
    hf!("0x1.68p-1"),
    hf!("0x1.7p-1"),
    hf!("0x1.78p-1"),
    hf!("0x1.8p-1"),
    hf!("0x1.88p-1"),
    hf!("0x1.9p-1"),
    hf!("0x1.98p-1"),
    hf!("0x1.ap-1"),
    hf!("0x1.a8p-1"),
    hf!("0x1.bp-1"),
    hf!("0x1.b8p-1"),
    hf!("0x1.cp-1"),
    hf!("0x1.c8p-1"),
    hf!("0x1.dp-1"),
    hf!("0x1.d8p-1"),
    hf!("0x1.ep-1"),
    hf!("0x1.e8p-1"),
    hf!("0x1.fp-1"),
    hf!("0x1.f8p-1"),
    hf!("0x1p+0"),
];
const ATAN2_F2: [[f64; 2]; 65] = [
    [hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("-0x1.95220c39d4dffp-53"), hf!("0x1.fff555bbb73p-7")],
    [hf!("0x1.2542779d776dep-53"), hf!("0x1.ffd55bba976p-6")],
    [hf!("-0x1.6061bbe3de53cp-53"), hf!("0x1.7fb818430da4p-5")],
    [hf!("-0x1.639269b0da47ep-53"), hf!("0x1.ff55bb72cfep-5")],
    [hf!("-0x1.4a7663af440f7p-55"), hf!("0x1.3f59f0e7c55ap-4")],
    [hf!("0x1.d1824d59f9e13p-53"), hf!("0x1.7ee182602f1p-4")],
    [hf!("0x1.bef71e5340b31p-55"), hf!("0x1.be39ebe6f07cp-4")],
    [hf!("0x1.b8cb225e627dp-53"), hf!("0x1.fd5ba9aac2f6p-4")],
    [hf!("0x1.b92de9bac94c2p-53"), hf!("0x1.1e1fafb04372p-3")],
    [hf!("-0x1.d3cb89e62dafdp-54"), hf!("0x1.3d6eee8c6627p-3")],
    [hf!("-0x1.882a55960087ap-53"), hf!("0x1.5c9811e3ec27p-3")],
    [hf!("0x1.1347b0b4f881dp-54"), hf!("0x1.7b97b4bce5bp-3")],
    [hf!("0x1.873d8079ed0d2p-53"), hf!("0x1.9a6a8e96c862p-3")],
    [hf!("0x1.022f621a5c1cbp-54"), hf!("0x1.b90d7529260ap-3")],
    [hf!("0x1.9c648d1534598p-53"), hf!("0x1.d77d5df20573p-3")],
    [hf!("-0x1.4ea9238610a08p-54"), hf!("0x1.f5b75f92c80ep-3")],
    [hf!("0x1.2c5c8e721970dp-53"), hf!("0x1.09dc597d8636p-2")],
    [hf!("0x1.30ca4748b1bf9p-57"), hf!("0x1.18bf5a30bf178p-2")],
    [hf!("-0x1.20ef9ba6dbf9p-53"), hf!("0x1.278372057ef48p-2")],
    [hf!("0x1.e69c5abb498d2p-53"), hf!("0x1.362773707ebc8p-2")],
    [hf!("0x1.a8a86f0ea9311p-54"), hf!("0x1.44aa436c2af08p-2")],
    [hf!("0x1.db5336feef7fp-54"), hf!("0x1.530ad9951cd48p-2")],
    [hf!("0x1.9636a3aa3b84p-54"), hf!("0x1.614840309cfep-2")],
    [hf!("0x1.1ce2a8c848b74p-55"), hf!("0x1.6f61941e4defp-2")],
    [hf!("-0x1.4b1bbd1ea6db3p-55"), hf!("0x1.7d5604b63b3f8p-2")],
    [hf!("-0x1.4925e8b916e0bp-53"), hf!("0x1.8b24d394a1b28p-2")],
    [hf!("0x1.9e6c988fd0a77p-56"), hf!("0x1.98cd5454d6b18p-2")],
    [hf!("-0x1.a49bd836a17p-53"), hf!("0x1.a64eec3cc24p-2")],
    [hf!("-0x1.ca3cf09c6b5f8p-53"), hf!("0x1.b3a911da65c7p-2")],
    [hf!("-0x1.cc1ce70934c34p-56"), hf!("0x1.c0db4c94ec9fp-2")],
    [hf!("0x1.2e982ddf3872ap-55"), hf!("0x1.cde53432c135p-2")],
    [hf!("-0x1.2ea406ee84d0fp-55"), hf!("0x1.dac670561bb5p-2")],
    [hf!("-0x1.de35847c81979p-53"), hf!("0x1.e77eb7f175a38p-2")],
    [hf!("-0x1.a3992dc382a23p-57"), hf!("0x1.f40dd0b541418p-2")],
    [hf!("-0x1.b32c949c9d593p-55"), hf!("0x1.0039c73c1a40cp-1")],
    [hf!("-0x1.d5b495f6349e6p-56"), hf!("0x1.0657e94db30dp-1")],
    [hf!("-0x1.f34582f6255fep-53"), hf!("0x1.0c6145b5b43dcp-1")],
    [hf!("0x1.ed42511e3f11dp-54"), hf!("0x1.1255d9bfbd2a8p-1")],
    [hf!("-0x1.1cef189ff9e7fp-54"), hf!("0x1.1835a88be7c14p-1")],
    [hf!("-0x1.928df287a668fp-58"), hf!("0x1.1e00babdefeb4p-1")],
    [hf!("-0x1.e3bde360c7ddbp-53"), hf!("0x1.23b71e2cc9e6cp-1")],
    [hf!("0x1.bd86313ce4fdep-54"), hf!("0x1.2958e59308e3p-1")],
    [hf!("-0x1.8e8a85803cc1dp-53"), hf!("0x1.2ee628406cbccp-1")],
    [hf!("-0x1.77ef7641c777fp-54"), hf!("0x1.345f01cce37bcp-1")],
    [hf!("0x1.b73ef3389d02fp-53"), hf!("0x1.39c391cd41718p-1")],
    [hf!("0x1.ecf8b492644fp-56"), hf!("0x1.3f13fb89e96f4p-1")],
    [hf!("0x1.c1125fd3810c7p-53"), hf!("0x1.445065b795b54p-1")],
    [hf!("0x1.2483350fe548bp-53"), hf!("0x1.4978fa3269eep-1")],
    [hf!("0x1.4a33dbeb3796cp-55"), hf!("0x1.4e8de5bb6ec04p-1")],
    [hf!("-0x1.46edd2af69483p-53"), hf!("0x1.538f57b89062p-1")],
    [hf!("-0x1.2bcb93b18b52ap-53"), hf!("0x1.587d81f732fbcp-1")],
    [hf!("0x1.0028e4bc5e7cap-57"), hf!("0x1.5d58987169b18p-1")],
    [hf!("0x1.ed487acaf1174p-53"), hf!("0x1.6220d115d7b8cp-1")],
    [hf!("-0x1.2dd4dfd7d1777p-53"), hf!("0x1.66d663923e088p-1")],
    [hf!("0x1.2bfe3cf3b9d79p-54"), hf!("0x1.6b798920b3d98p-1")],
    [hf!("-0x1.8c34d25aadef6p-56"), hf!("0x1.700a7c5784634p-1")],
    [hf!("-0x1.f426acf4d3bdbp-54"), hf!("0x1.748978fba8e1p-1")],
    [hf!("-0x1.afe57dd9ff23p-53"), hf!("0x1.78f6bbd5d316p-1")],
    [hf!("-0x1.54fbef0e862abp-54"), hf!("0x1.7d528289fa094p-1")],
    [hf!("0x1.90227758b11bap-54"), hf!("0x1.819d0b7158a4cp-1")],
    [hf!("0x1.16b66e7fc8b8cp-53"), hf!("0x1.85d69576cc2c4p-1")],
    [hf!("-0x1.55b9a5e177a1bp-55"), hf!("0x1.89ff5ff57f1f8p-1")],
    [hf!("0x1.c27cfaa9f7a14p-53"), hf!("0x1.8e17aa99cc05cp-1")],
    [hf!("0x1.1a62633145c07p-55"), hf!("0x1.921fb54442d18p-1")],
];
const ATAN2_O: [[f64; 2]; 8] = [
    [0.0, 0.0],
    [hf!("0x1.921fb54442d18p+0"), hf!("0x1.1a62633145c07p-54")],
    [0.0, 0.0],
    [hf!("-0x1.921fb54442d18p+0"), hf!("-0x1.1a62633145c07p-54")],
    [hf!("0x1.921fb54442d18p+1"), hf!("0x1.1a62633145c07p-53")],
    [hf!("0x1.921fb54442d18p+0"), hf!("0x1.1a62633145c07p-54")],
    [hf!("-0x1.921fb54442d18p+1"), hf!("-0x1.1a62633145c07p-53")],
    [hf!("-0x1.921fb54442d18p+0"), hf!("-0x1.1a62633145c07p-54")],
];

// ---------------------------------------------------------------------------
// sin and cos
//
// From src/binary64/sin/sin.c:
//   Correctly-rounded sine function for binary64 value.
//   Copyright (c) 2026 Paul Zimmermann and Alexei Sibidanov
// From src/binary64/cos/cos.c:
//   Correctly-rounded cosine function for binary64 value.
//   Copyright (c) 2026 Paul Zimmermann
// Both files are part of the CORE-MATH project
// (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// The two files carry identical tables and helpers (_T, PS, PC, U1, U2,
// S1u, S2u, C2u, mhUU, evalPS, evalPC, reduce_large, u128_tod); they are
// kept once here, under SC_ names.
// ---------------------------------------------------------------------------

/// The C's U128(lo, hi) macro.
const fn u128_of(lo: u64, hi: u64) -> u128 {
    ((hi as u128) << 64) | lo as u128
}

/// Round (-1)^s * r/2^128 to the nearest double (r non-zero, not in the
/// subnormal range). Low[rbit] supplies the round bit and a sticky bit, so
/// the hardware's round-to-nearest does the rounding.
fn sc_u128_tod(r: u128, s: usize) -> f64 {
    let sh = ((r >> 64) as u64).leading_zeros() as u64;
    let h = (r >> (75 - sh)) as u64; // the upper 53 non-zero bits
    let rbit = ((r >> (74 - sh)) & 1) as usize;
    const SGN: [f64; 2] = [hf!("0x1p-53"), hf!("-0x1p-53")];
    let v = f64::from_bits(SGN[s].to_bits().wrapping_sub(sh << 52)); // scale by 2^-sh
    const LOW: [f64; 2] = [hf!("0x1.8p-2"), hf!("0x1.8p-1")];
    let a = h as f64 * v;
    let b = LOW[rbit] * v;
    a + b
}

/// The upper 128 bits of a 256-bit product (dropping the low-low term).
#[inline(always)]
fn sc_mh_uu(a: u128, b: u128) -> u128 {
    let (ah, al) = ((a >> 64) as u64, a as u64);
    let (bh, bl) = ((b >> 64) as u64, b as u64);
    let ahbh = ah as u128 * bh as u128;
    let ahbl = ah as u128 * bl as u128;
    let albh = al as u128 * bh as u128;
    ahbh.wrapping_add((ahbl >> 64) + (albh >> 64))
}

/// Sr/2^128 approximating sin2pi(r) for 0 <= r < 2^-14, in fixed point
/// (u ~ 8r, u2 ~ u^2, u4 ~ u^4, u2h = floor(u2/2^64)).
fn sc_eval_ps(u: u128, u2: u128, u2h: u128, u4: u128) -> u128 {
    let mut sh = SC_PS[2].wrapping_sub(SC_PS[3].wrapping_mul(u2h));
    sh = sc_mh_uu(sh, u4);
    let mut s = sc_mh_uu(SC_PS[1], u2);
    s = SC_PS[0].wrapping_sub(s);
    s = s.wrapping_add(sh);
    sc_mh_uu(s, u)
}

/// Cr/2^128 approximating cos2pi(r), likewise.
fn sc_eval_pc(u2: u128, u2h: u128, u4: u128) -> u128 {
    let mut sh = SC_PC[3].wrapping_sub(u2h.wrapping_mul(SC_PC[4]));
    sh = SC_PC[2].wrapping_sub(sc_mh_uu(sh, u2));
    let mut s = sc_mh_uu(SC_PC[1], u2);
    s = SC_PC[0].wrapping_sub(s);
    s.wrapping_add(sc_mh_uu(sh, u4))
}

/// Reduction for x >= 2^31 (positive): x/(2pi) mod 1 = k/2^15 + r + s with
/// 0 <= r < 2^-15, 0 <= s < 2^-67.988. Returns (k, r).
fn sc_reduce_large(x: f64) -> (u64, f64) {
    let tu = x.to_bits();
    let e = ((tu >> 52) & 0x7ff) as i32; // 1054 <= e <= 2046
    let m = (1u64 << 52) | (tu & 0xfffffffffffff);
    let i = ((e - 1011) / 64) as usize; // 0 <= i <= 16
    let f = ((e - 1011) & 0x3f) as u32;
    let (v0, v1) = if f == 0 {
        (SC_T[i], SC_T[i + 1])
    } else {
        (
            (SC_T[i] << f) | (SC_T[i + 1] >> (64 - f)),
            (SC_T[i + 1] << f) | (SC_T[i + 2] >> (64 - f)),
        )
    };
    let mut u = (v1 as u128) | ((v0 as u128) << 64);
    u = (m as u128).wrapping_mul(u);
    // round r to nearest
    const MAGIC: u128 = (1u128 << 112) + (129u128 << 52);
    u = u.wrapping_add(MAGIC);
    let tf = ((u << 15) >> 75) as u64 as f64; // the next 53 bits after the first 15
    let r = tf * hf!("0x1p-68") - hf!("0x1p-16");
    ((u >> 113) as u64, r)
}

/// Reduction for the accurate paths (x >= 2^-16, positive):
/// x/(2pi) mod 1 = k/2^13 + r/2^128 + eps, |r/2^128| <= 2^-14,
/// 0 <= eps < 2^-127.999. Returns (k, |r|, r < 0).
fn sc_reduce_large_acc(x: f64) -> (u64, u128, bool) {
    let tu = x.to_bits();
    let e = ((tu >> 52) & 0x7ff) as i32;
    let m = (1u64 << 52) | (tu & 0xfffffffffffff);
    let i = -1 + (e - 947) / 64; // -1 <= i <= 16
    let f = ((e - 1011) & 0x3f) as u32;
    let t = |k: i32| SC_T[k as usize];
    let mut v0 = if i >= 0 { t(i) } else { 0 };
    let mut v1 = t(i + 1);
    let mut v2 = t(i + 2);
    if f != 0 {
        v0 = (v0 << f) | (v1 >> (64 - f));
        v1 = (v1 << f) | (v2 >> (64 - f));
        v2 = (v2 << f) | (t(i + 3) >> (64 - f));
    }
    let mut u = (v1 as u128) | ((v0 as u128) << 64);
    u = (m as u128).wrapping_mul(u);
    let v = m as u128 * v2 as u128;
    u = u.wrapping_add(v >> 64);
    let mut k = (u >> (128 - 13)) as u64;
    const MASK: u128 = u128_of(0xffffffffffffffff, 0x7ffffffffffff);
    u &= MASK; // drop the leading 13 bits
    // round k to nearest, so |r/2^128| < 2^-14
    let neg = (u >> 114) != 0;
    if neg {
        k = (k + 1) & ((1u64 << 13) - 1);
        u = (MASK + 1).wrapping_sub(u);
    }
    (k, u, neg)
}

/// sin's and cos's muldd: (xh*cl + xl*ch) + the exact low part of xh*ch.
#[inline(always)]
fn sc_muldd(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let ahhh = xh * ch;
    (ahhh, (xh * cl + xl * ch) + fma(xh, ch, -ahhh))
}

const SC_PIH: f64 = hf!("-0x1.921fb54442d18p-13");
const SC_PIL: f64 = hf!("-0x1.1a62633145c07p-67");
const SC_INVPI: f64 = hf!("0x1.45f306dc9c883p+12");

/// sin(z) and cos(z) for z = pi*k/2^12 (k's low 12 bits), as 128-bit
/// fixed point magnitudes (cos's sign is that of i1 < 32).
fn sc_sin_cos_z(k: u64) -> (u128, u128, usize) {
    let i1 = ((k >> 6) & 0x3f) as usize;
    let i2 = (k & 0x3f) as usize;
    let s1 = if i1 <= 32 { SC_S1U[i1] } else { SC_S1U[64 - i1] }; // sin(pi-x) = sin(x)
    let c1 = if i1 <= 32 { SC_S1U[32 - i1] } else { SC_S1U[i1 - 32] }; // |cos| from sin
    let mut s1u = sc_mh_uu(s1, SC_C2U[i2]);
    let mut t = sc_mh_uu(c1, SC_S2U[i2]);
    s1u = if i1 < 32 { s1u.wrapping_add(t) } else { s1u.wrapping_sub(t) };
    let mut c1u = sc_mh_uu(c1, SC_C2U[i2]);
    t = sc_mh_uu(s1, SC_S2U[i2]);
    c1u = if i1 < 32 { c1u.wrapping_sub(t) } else { c1u.wrapping_add(t) };
    (s1u, c1u, i1)
}

/// sin's accurate path, |x| >= 2^-16.
#[cold]
fn sin_large_accurate(x: f64) -> f64 {
    let (k, mut r, neg) = sc_reduce_large_acc(x.abs());
    r <<= 3; // 8r
    let u2 = sc_mh_uu(r, r);
    let u4 = sc_mh_uu(u2, u2);
    let u2h = u2 >> 64;
    let mut sbit = if x > 0.0 { 0 } else { 1 };
    sbit ^= (k >> 12) as usize;
    let (mut s1u, mut c1u, i1) = sc_sin_cos_z(k);
    let sr = sc_eval_ps(r, u2, u2h, u4); // |sin(2 pi r)|
    let cr = sc_eval_pc(u2, u2h, u4); // cos(2 pi r)
    // sin(x) ~ s1*C + c1*S
    s1u = sc_mh_uu(s1u, cr);
    c1u = sc_mh_uu(c1u, sr);
    if (i1 < 32) ^ neg {
        s1u = s1u.wrapping_add(c1u);
    } else if s1u < c1u {
        s1u = c1u - s1u;
        sbit ^= 1;
    } else {
        s1u -= c1u;
    }
    sc_u128_tod(s1u, sbit)
}

/// sin's accurate path, |x| < 2^-16: x + (c3h+c3l)x^3 + c5 x^5, relative
/// error < 2^-112.743.
fn sin_small_accurate(x: f64) -> f64 {
    const C: [f64; 3] = [
        hf!("-0x1.5555555555555p-3"),
        hf!("-0x1.55554b00de7e8p-57"),
        hf!("0x1.111111110848p-7"),
    ];
    let x2h = x * x;
    let x2l = fma(x, x, -x2h);
    let mut h = C[2] * x2h;
    h += C[1];
    let (h1, l1) = fasttwosum(C[0], h);
    let (h2, l2) = sc_muldd(h1, l1, x2h, x2l);
    let (h3, l3) = sc_muldd(h2, l2, x, 0.0);
    let (h4, t) = fasttwosum(x, h3);
    h4 + (l3 + t)
}

/// The fast path's final step, shared by the moderate and large ranges of
/// sin: (fh, fl) with the sign applied, then a rounding test.
#[inline(always)]
fn sc_finish(fh: f64, fl: f64, sbit: usize, eps: f64) -> Option<f64> {
    let s = if sbit != 0 { -1.0 } else { 1.0 };
    let fh = s * fh;
    let fl = s * fl;
    let lb = fh + (fl - eps);
    let ub = fh + (fl + eps);
    if lb == ub {
        Some(lb)
    } else {
        None
    }
}

/// sin, 2^-26 < |x| < 2^31.
fn sin_moderate(x: f64, mut sbit: usize) -> f64 {
    let ax = x.abs();
    let k = roundeven_finite(SC_INVPI * ax);
    let rh = fma(k, SC_PIH, ax); // exact
    let rl = k * SC_PIL;
    let r = rh + rl; // |r| < 2^-13.339
    let r2 = r * r;
    let j = k as i64;
    sbit ^= ((j >> 14) & 1) as usize; // an odd multiple of pi?
    let i1 = ((j >> 7) & 0x7f) as usize;
    let i2 = (j & 0x7f) as usize;
    let (u1, u2) = (&SC_U1[i1], &SC_U2[i2]);
    let (s1h, s1l) = sc_muldd(u1[0], u1[1], u2[2], u2[3]);
    let (s2h, s2l) = sc_muldd(u2[0], u2[1], u1[2], u1[3]);
    let (sh_, sl_) = exp_fastsum(s1h, s1l, s2h, s2l);
    let ch_ = u1[2] * u2[2] - u1[0] * u2[0];
    // sin(r) ~ r - c r^3 (error < 2^-76.494), cos(r) - 1 ~ -r^2/2 + c r^4
    // (error < 2^-92.723), for |r| <= 2^-13.339
    let sh = r * (1.0 - hf!("0x1.55555553068fp-3") * r2);
    let ch = r2 * (-0.5 + hf!("0x1.55555553bfd3p-5") * r2);
    let fh = sh_;
    let fl = sl_ + sh_ * ch + ch_ * sh;
    if let Some(v) = sc_finish(fh, fl, sbit, hf!("0x1.dep-64")) {
        return v;
    }
    if x.abs() < hf!("0x1p-16") {
        return sin_small_accurate(x);
    }
    sin_large_accurate(x)
}

/// sin, |x| >= 2^31.
#[inline(never)]
fn sin_large(x: f64) -> f64 {
    let (j, r) = sc_reduce_large(x.abs());
    let mut sbit = if x > 0.0 { 0 } else { 1 };
    let r2 = r * r;
    sbit ^= (j >> 14) as usize;
    let i1 = ((j >> 7) & 0x7f) as usize;
    let i2 = (j & 0x7f) as usize;
    let (u1, u2) = (&SC_U1[i1], &SC_U2[i2]);
    let (s1h, s1l) = sc_muldd(u1[0], u1[1], u2[2], u2[3]);
    let (s2h, s2l) = sc_muldd(u2[0], u2[1], u1[2], u1[3]);
    let (sh_, sl_) = exp_fastsum(s1h, s1l, s2h, s2l);
    let ch_ = u1[2] * u2[2] - u1[0] * u2[0];
    let sh = r * (hf!("0x1.921fb54442d18p2") - hf!("0x1.4abbcdb6b26d1p5") * r2);
    let ch = r2 * (hf!("-0x1.3bd3cc9be45dep4") + hf!("0x1.03c1eee483083p6") * r2);
    let fh = sh_;
    let fl = sl_ + sh_ * ch + ch_ * sh;
    if let Some(v) = sc_finish(fh, fl, sbit, hf!("0x1.01p-63")) {
        return v;
    }
    sin_large_accurate(x)
}

/// Sine, correctly rounded.
pub fn cr_sin(x: f64) -> f64 {
    let tu = x.to_bits();
    let e = ((tu >> 52) & 0x7ff) as i32;
    if e < 0x3ff - 26 {
        // |x| < 2^-26: |sin(x) - x| < 1/2 ulp
        if tu << 1 == 0 {
            return x;
        }
        return fma(x, hf!("-0x1p-54"), x);
    }
    if e < 0x3ff + 31 {
        return sin_moderate(x, (tu >> 63) as usize);
    }
    if e == 0x7ff {
        return f64::NAN; // NaN and infinities
    }
    sin_large(x)
}

/// cos's hardest inputs, where the accurate path's last bits are nearly
/// all equal: the correctly rounded value as a double-double.
fn cos_exceptions(x: f64, ret: f64) -> f64 {
    let ax = x.abs();
    if ax == hf!("0x1.8000000000009p-23") {
        return hf!("0x1.fffffffffff7p-1") + hf!("0x1.b56666666666cp-143");
    }
    if ax == hf!("0x1.8000000000024p-22") {
        return hf!("0x1.ffffffffffdcp-1") + hf!("0x1.b56666666667ep-137");
    }
    if ax == hf!("0x1.800000000009p-21") {
        return hf!("0x1.ffffffffff7p-1") + hf!("0x1.b5666666666c4p-131");
    }
    if ax == hf!("0x1.20000000000f3p-20") {
        return hf!("0x1.fffffffffebcp-1") + hf!("0x1.37642666666fdp-127");
    }
    ret
}

/// cos's accurate path, x >= 2^-27 (positive).
#[cold]
fn cos_large_accurate(x: f64) -> f64 {
    let (k, mut r, neg) = sc_reduce_large_acc(x);
    r <<= 3;
    let u2 = sc_mh_uu(r, r);
    let u4 = sc_mh_uu(u2, u2);
    let u2h = u2 >> 64;
    let mut sbit = ((k >> 12) & 1) as usize;
    let (mut s1u, mut c1u, i1) = sc_sin_cos_z(k);
    let sr = sc_eval_ps(r, u2, u2h, u4);
    let cr = sc_eval_pc(u2, u2h, u4);
    // cos(x) ~ c1*C - s1*S
    c1u = sc_mh_uu(c1u, cr);
    s1u = sc_mh_uu(s1u, sr);
    if (i1 >= 32) ^ neg {
        c1u = c1u.wrapping_add(s1u);
    } else if c1u <= s1u {
        c1u = s1u - c1u;
        sbit ^= 1;
    } else {
        c1u -= s1u;
    }
    // for i1 >= 32, cos(z) <= 0: flip the sign
    let ret = sc_u128_tod(c1u, sbit ^ (i1 >= 32) as usize);
    let d = (c1u as u64).wrapping_add(5);
    if d <= 3 {
        return cos_exceptions(x, ret);
    }
    ret
}

/// cos, 2^-27 <= x < 2^31 (positive).
fn cos_moderate(x: f64) -> f64 {
    let k = roundeven_finite(SC_INVPI * x);
    let rh = fma(k, SC_PIH, x); // exact
    let rl = k * SC_PIL;
    let r = rh + rl;
    let r2 = r * r;
    let j = k as i64;
    let sbit = ((j >> 14) & 1) as usize;
    let i1 = ((j >> 7) & 0x7f) as usize;
    let i2 = (j & 0x7f) as usize;
    let (u1, u2) = (&SC_U1[i1], &SC_U2[i2]);
    let (c1h, c1l) = sc_muldd(u1[2], u1[3], u2[2], u2[3]); // cos t1 cos t2
    let (c2h, c2l) = sc_muldd(u2[0], u2[1], u1[0], u1[1]); // sin t1 sin t2
    let (ch_, cl_) = exp_fastsum(c1h, c1l, -c2h, -c2l);
    let sh_ = u1[0] * u2[2] + u1[2] * u2[0];
    let sh = r * (1.0 - hf!("0x1.55555553068fp-3") * r2);
    let ch = r2 * (-0.5 + hf!("0x1.55555553bfd3p-5") * r2);
    let fh = ch_;
    let fl = cl_ + ch_ * ch - sh_ * sh;
    if let Some(v) = sc_finish(fh, fl, sbit, hf!("0x1.dep-64")) {
        return v;
    }
    cos_large_accurate(x)
}

/// cos, x >= 2^31 (positive).
#[inline(never)]
fn cos_large(x: f64) -> f64 {
    let (j, r) = sc_reduce_large(x);
    let r2 = r * r;
    let sbit = (j >> 14) as usize;
    let i1 = ((j >> 7) & 0x7f) as usize;
    let i2 = (j & 0x7f) as usize;
    let (u1, u2) = (&SC_U1[i1], &SC_U2[i2]);
    let (c1h, c1l) = sc_muldd(u1[2], u1[3], u2[2], u2[3]);
    let (c2h, c2l) = sc_muldd(u2[0], u2[1], u1[0], u1[1]);
    let (ch_, cl_) = exp_fastsum(c1h, c1l, -c2h, -c2l);
    let sh_ = u1[0] * u2[2] + u1[2] * u2[0];
    let sh = r * (hf!("0x1.921fb54442d18p2") - hf!("0x1.4abbcdb6b26d1p5") * r2);
    let ch = r2 * (hf!("-0x1.3bd3cc9be45dep4") + hf!("0x1.03c1eee483083p6") * r2);
    let fh = ch_;
    let fl = cl_ + ch_ * ch - sh_ * sh;
    if let Some(v) = sc_finish(fh, fl, sbit, hf!("0x1.01p-63")) {
        return v;
    }
    cos_large_accurate(x)
}

/// Cosine, correctly rounded.
pub fn cr_cos(x: f64) -> f64 {
    let z = x.abs();
    let tu = z.to_bits();
    let e = (tu >> 52) as i32;
    if e < 0x3ff - 27 {
        // |x| < 2^-27: cos(x) rounds to 1
        return fma(x, -x, 1.0);
    }
    if e < 0x3ff + 31 {
        return cos_moderate(z);
    }
    if e == 0x7ff {
        return f64::NAN; // NaN and infinities
    }
    cos_large(z)
}

// sin's and cos's tables. SC_T approximates 1/(2pi) to 1280 bits; SC_PS and
// SC_PC are fixed-point polynomials for sin and cos of 2pi*r; SC_U1[j] and
// SC_U2[j] hold sin and cos of j*pi/2^7 and j*pi/2^14 as double-doubles;
// SC_S1U, SC_S2U and SC_C2U the same in 128-bit fixed point.
const SC_T: [u64; 20] = [
    0,
    0x28be60db9391054a,
    0x7f09d5f47d4d3770,
    0x36d8a5664f10e410,
    0x7f9458eaf7aef158,
    0x6dc91b8e909374b8,
    0x1924bba82746487,
    0x3f877ac72c4a69cf,
    0xba208d7d4baed121,
    0x3a671c09ad17df90,
    0x4e64758e60d4ce7d,
    0x272117e2ef7e4a0e,
    0xc7fe25fff7816603,
    0xfbcbc462d6829b47,
    0xdb4d9fb3c9f2c26d,
    0xd3d18fd9a797fa8b,
    0x5d49eeb1faf97c5e,
    0xcf41ce7de294a4ba,
    0x9afed7ec47e35742,
    0x1580cc11bf1edaea,
];
const SC_PS: [u128; 4] = [
    u128_of(0xc4c6628b80dbed80, 0xc90fdaa22168c234),
    u128_of(0xabb8e5506ca45b03, 0x14abbce625be52be),
    u128_of(0x44c54995bb97635, 0xa335e33bad570e),
    u128_of(0x265a5999d06c4, 0),
];
const SC_PC: [u128; 5] = [
    u128_of(0xffffffffffffffff, 0xffffffffffffffff),
    u128_of(0x2b71366cbcf0b096, 0x4ef4f326f9177969),
    u128_of(0xd4c9076e3db78fed, 0x40f07c206d6b0ec),
    u128_of(0xeec6962368fb7c41, 0x155d3c7e3cbef9),
    u128_of(0x3c3e845b5510, 0),
];
const SC_S1U: [u128; 33] = [
    u128_of(0x0, 0x0),
    u128_of(0x76a17954b2b7c517, 0xc8fb2f886ec09f3),
    u128_of(0xd8e72d912977ee71, 0x1917a6bc29b42be1),
    u128_of(0xc002a2684781f080, 0x259020dd1cc27444),
    u128_of(0x9732300393f33614, 0x31f17078d34c156c),
    u128_of(0x90887712e9dc9663, 0x3e33f2f642be355e),
    u128_of(0xd725d3b9ed35fbaa, 0x4a5018bb567c16a2),
    u128_of(0x408fca9cc277fc1f, 0x563e69d6ac7f73f8),
    u128_of(0x98916152cf7eee1c, 0x61f78a9abaa58b46),
    u128_of(0x9b165cba0c171818, 0x6d744027857300ad),
    u128_of(0x362474f1a105878f, 0x78ad74e01bd8ec78),
    u128_of(0xbfd79717f2880abf, 0x839c3cc917ff6cb4),
    u128_of(0xbba4cfecbff54867, 0x8e39d9cd73464364),
    u128_of(0x19cec845ac87a5c6, 0x987fbfe70b81a708),
    u128_of(0x3b5167ee359a234e, 0xa267992848eeb0c0),
    u128_of(0x1becda8089c1a94c, 0xabeb49a46764fd15),
    u128_of(0x597d89b3754abe9f, 0xb504f333f9de6484),
    u128_of(0xac85320f528d6d5d, 0xbdaef913557d76f0),
    u128_of(0x43da25d99267326b, 0xc5e40358a8ba05a7),
    u128_of(0x23af31db7179a4aa, 0xcd9f023f9c3a059e),
    u128_of(0xf630e8b6dac83e69, 0xd4db3148750d1819),
    u128_of(0x2c19b63253da43fc, 0xdb941a28cb71ec87),
    u128_of(0xf4e8a8372f8c5810, 0xe1c5978c05ed8691),
    u128_of(0x125129529d48a92f, 0xe76bd7a1e63b9786),
    u128_of(0x7e610231ac1d6181, 0xec835e79946a3145),
    u128_of(0x67127db35b287316, 0xf1090827b43725fd),
    u128_of(0x163c5c7f03b718c5, 0xf4fa0ab6316ed2ec),
    u128_of(0xc7adc6b4988891bb, 0xf853f7dc9186b952),
    u128_of(0x2172a361fd2a722f, 0xfb14be7fbae58156),
    u128_of(0xeae6bd951c1dabbe, 0xfd3aabf84528b50b),
    u128_of(0x41390efdc726e9ef, 0xfec46d1e89292cf0),
    u128_of(0x421e8edaaf59453e, 0xffb10f1bcb6bef1d),
    u128_of(0xffffffffffffffff, 0xffffffffffffffff),
];
const SC_S2U: [u128; 64] = [
    u128_of(0x0, 0x0),
    u128_of(0xc3b0abf2b35a62f8, 0x3243f655d966c0),
    u128_of(0x11ad1d7b5620834a, 0x6487eabb991cb6),
    u128_of(0xc4a32c4560d01e70, 0x96cbdb41258434),
    u128_of(0x57480f7956b64707, 0xc90fc5f66525d2),
    u128_of(0x328421cf8014d698, 0xfb53a8eb3ec385),
    u128_of(0xf96857b5aa8f6208, 0x12d97822f996bc4),
    u128_of(0xd230a30592f25049, 0x15fdb4fd35c8caa),
    u128_of(0xab967fe6b7a9b037, 0x1921f0fe6700711),
    u128_of(0x7db6e69ab68f0d10, 0x1c462c078bc41b6),
    u128_of(0x85cede1f0314607b, 0x1f6a65f9a2a3c58),
    u128_of(0x7c11ebc1b33cafb5, 0x228e9eb5aa3a2d9),
    u128_of(0xc2dd9c015a46e767, 0x25b2d61ca12e05d),
    u128_of(0x8e8d6151676ae94d, 0x28d70c0f863326c),
    u128_of(0x53205a54588f0ab, 0x2bfb406f580bc10),
    u128_of(0x556febf4862da970, 0x2f1f731d15898f5),
    u128_of(0xc3c75f41b6ce7aa8, 0x3243a3f9bd8f08c),
    u128_of(0xad8a2d0c1a9e3a8c, 0x3567d2e64f10929),
    u128_of(0x80c1c97a65cf2291, 0x388bffc3c915b22),
    u128_of(0xa8493bf9c07f7765, 0x3bb02a732aba3f0),
    u128_of(0x6b5e1380c7e6bddb, 0x3ed452d5732f950),
    u128_of(0xbfeba221fb9d05be, 0x41f878cba1bdc60),
    u128_of(0xed3c01c030008bb, 0x451c9c36b5c4cc3),
    u128_of(0xe97857207bc589da, 0x4840bcf7aebdbba),
    u128_of(0xafc8f71b8eb233ee, 0x4b64daef8c3bf4d),
    u128_of(0x2617b65f5a2a8f5a, 0x4e88f5ff4dee562),
    u128_of(0xf9f89fb65be2a455, 0x51ad0e07f3a06df),
    u128_of(0x356ef187634a531d, 0x54d122ea7d3bacf),
    u128_of(0x9fab71e43d71e2b7, 0x57f53487eac8977),
    u128_of(0xa9f1c1238fd05d5, 0x5b1942c13c6ff80),
    u128_of(0x8ca56cd8d54b97f0, 0x5e3d4d77727c10d),
    u128_of(0xa58993a76b3f4ffe, 0x6161548b8d59ce2),
    u128_of(0x4e29cf6e5fed0679, 0x648557de8d99f7e),
    u128_of(0xf1fc3edb7a0f1757, 0x67a9575173f263a),
    u128_of(0x51b86c83422cbab4, 0x6acd52c5413f26d),
    u128_of(0x4e68e062eb177e2d, 0x6df14a1af683c83),
    u128_of(0x9c28010f1c93a252, 0x71153d3394ec722),
    u128_of(0x5bcb8fd41cb1096f, 0x74392bf01dcf247),
    u128_of(0x9ac20c033d7f5cc3, 0x775d163192ace62),
    u128_of(0xb8654aa824578975, 0x7a80fbd8f532f78),
    u128_of(0xb00590e675e4e556, 0x7da4dcc7473c03f),
    u128_of(0x46f0804dae5f13ba, 0x80c8b8dd8ad153d),
    u128_of(0x1db725856ff8c284, 0x83ec8ffcc22bfe5),
    u128_of(0xa3f67ad05a5be69e, 0x87106205efb61b6),
    u128_of(0xede5b1068d174bea, 0x8a342eda160bf5a),
    u128_of(0x6aed92d34c17df54, 0x8d57f65a37fd3c2),
    u128_of(0x7c8c5732d89e910b, 0x907bb867588e342),
    u128_of(0xecc93966728e412d, 0x939f74e27af8eb2),
    u128_of(0x437b2dd49d5fca3c, 0x96c32baca2ae68b),
    u128_of(0xf9a60c93317892c4, 0x99e6dca6d357dff),
    u128_of(0x8a318ba775fd7b04, 0x9d0a87b210d7e1f),
    u128_of(0x5f3d645e787b94f2, 0xa02e2caf5f4b8ef),
    u128_of(0x9b56007d16d4ad5a, 0xa351cb7fc30bc88),
    u128_of(0xbdcd0d6bb4b9cd3e, 0xa675640440ae634),
    u128_of(0x217954ed6093c44c, 0xa998f61ddd0758a),
    u128_of(0x55213c653bfb79b7, 0xacbc81ad9d29f88),
    u128_of(0x4cd34d2751c2e1da, 0xafe00694866a1b4),
    u128_of(0x6b7029d39efd7682, 0xb30384b39e5d534),
    u128_of(0x63a95642f565102f, 0xb626fbebeadc1ec),
    u128_of(0xefb8391d83d6da18, 0xb94a6c1e7203198),
    u128_of(0x5f10bfca3d646401, 0xbc6dd52c3a342eb),
    u128_of(0xf9530f050886d756, 0xbf9136f64a17ca4),
    u128_of(0x35bfac0f965612e2, 0xc2b4915da89e0b2),
    u128_of(0xc6718c1dfd2aa612, 0xc5d7e4435cfff45),
];
const SC_C2U: [u128; 64] = [
    u128_of(0xffffffffffffffff, 0xffffffffffffffff),
    u128_of(0x491a703231e0a12e, 0xfffffb10b0d19f76),
    u128_of(0xec9e2e75cb525f2c, 0xffffec42c3773235),
    u128_of(0x6276b75b91de105e, 0xffffd3963882d553),
    u128_of(0x3031437d7eccb9df, 0xffffb10b10e80e95),
    u128_of(0x858425d8b397dee6, 0xffff84a14dfbcc6a),
    u128_of(0x177338053fd93920, 0xffff4e58f17465de),
    u128_of(0x3a11d60588d8b96e, 0xffff0e31fd699a85),
    u128_of(0x38e310779edfec68, 0xfffec42c7454926b),
    u128_of(0xedd8e1034213f22b, 0xfffe7048590fddf8),
    u128_of(0x96f351efc65556cf, 0xfffe1285aed775d8),
    u128_of(0xea80aedd6a19710f, 0xfffdaae47948bad5),
    u128_of(0x69fff9ae0dedb047, 0xfffd3964bc6275ba),
    u128_of(0xf3a703b987eca44a, 0xfffcbe067c84d725),
    u128_of(0x928db07a0e70ba36, 0xfffc38c9be717763),
    u128_of(0x8d800bed6653dcba, 0xfffba9ae874b563a),
    u128_of(0xb47903f7a19f8ee2, 0xfffb10b4dc96dabb),
    u128_of(0xecc7b9244a48eb19, 0xfffa6ddcc439d30a),
    u128_of(0xfbe18032d0016082, 0xfff9c126447b7424),
    u128_of(0x90e2d2eaf6da4d1e, 0xfff90a91640459a1),
    u128_of(0x8cc193c5d508e13f, 0xfff84a1e29de8571),
    u128_of(0x89332d07a713477e, 0xfff77fcc9d755f99),
    u128_of(0x9e4938f661aa140c, 0xfff6ab9cc695b5e8),
    u128_of(0x66c785e86dfbb75f, 0xfff5cd8ead6dbbab),
    u128_of(0x43366df666fd54ff, 0xfff4e5a25a8d095b),
    u128_of(0xdbb49f29fa872a83, 0xfff3f3d7d6e49c49),
    u128_of(0xe08b96133ecce0bd, 0xfff2f82f2bc6d648),
    u128_of(0x98a31bcda3def20, 0xfff1f2a862e77d4e),
    u128_of(0x5428ed0647c9e5d1, 0xfff0e343865bbb13),
    u128_of(0x807b6e7a4a723dae, 0xffefca00a09a1cb3),
    u128_of(0xccf344c647917821, 0xffeea6dfbc7a9242),
    u128_of(0xf0f7cb05bde024f1, 0xffed79e0e5366e63),
    u128_of(0x5657552366961732, 0xffec4304266865d9),
    u128_of(0x9195e99fbca2f10a, 0xffeb02498c0c8f12),
    u128_of(0x191df31aaa6f7f45, 0xffe9b7b1228061b6),
    u128_of(0x3b57790bf77b6b2d, 0xffe8633af682b627),
    u128_of(0x53aa9423bb0adc21, 0xffe704e71533c508),
    u128_of(0x3e71f7d99688082a, 0xffe59cb58c1526b9),
    u128_of(0xbe28fbec7cfb8a6, 0xffe42aa66909d2d2),
    u128_of(0xf1ed54343fe7be24, 0xffe2aeb9ba561f99),
    u128_of(0x7d209f32d42d864e, 0xffe128ef8e9fc17a),
    u128_of(0x8e6ee05573d420, 0xffdf9947f4edca6f),
    u128_of(0x44bd28b8d85b530a, 0xffddffc2fca8a970),
    u128_of(0x75a8951fc304b914, 0xffdc5c60b59a29dc),
    u128_of(0x4fd8f038449ec436, 0xffdaaf212fed72db),
    u128_of(0x8c9611f0b1d8f023, 0xffd8f8047c2f06be),
    u128_of(0x8d3cd437dc7fa9d2, 0xffd7370aab4cc25e),
    u128_of(0x45bd035edb0a65f5, 0xffd56c33ce95dc73),
    u128_of(0x664649b4d541b9c5, 0xffd3977ff7bae4e9),
    u128_of(0xc42aac754bedcfde, 0xffd1b8ef38cdc433),
    u128_of(0x1fd552bf146b4a6, 0xffcfd081a441ba99),
    u128_of(0x76f487bb853a6989, 0xffcdde374ceb5f7d),
    u128_of(0x5595ca3f421ae09c, 0xffcbe2104600a0a9),
    u128_of(0x11b369083a7a62e5, 0xffc9dc0ca318c18b),
    u128_of(0x5c2a6019679e41f, 0xffc7cc2c782c5a76),
    u128_of(0x579207cfe424dcb7, 0xffc5b26fd99557dd),
    u128_of(0x1c676208aa3be545, 0xffc38ed6dc0ef98b),
    u128_of(0xbc8d54e81d94f831, 0xffc1616194b5d1d3),
    u128_of(0x965827f33d906c7c, 0xffbf2a101907c4c5),
    u128_of(0xe0aa07fcb29eef39, 0xffbce8e27ee40754),
    u128_of(0xccfed60a91097c48, 0xffba9dd8dc8b1e83),
    u128_of(0xe907d9a298ab1feb, 0xffb848f3489ede86),
    u128_of(0xbfdfce09aea7ac02, 0xffb5ea31da2269e5),
    u128_of(0xbadfe70a1ef51116, 0xffb38194a87a3097),
];
const SC_U1: [[f64; 4]; 128] = [
    [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x1p+0"), hf!("0x0p+0")],
    [hf!("0x1.92155f7a3667ep-6"), hf!("-0x1.b1d63091a013p-64"), hf!("0x1.ffd886084cd0dp-1"), hf!("-0x1.1354d4556e4cbp-55")],
    [hf!("0x1.91f65f10dd814p-5"), hf!("-0x1.912bd0d569a9p-61"), hf!("0x1.ff621e3796d7ep-1"), hf!("-0x1.c57bc2e24aa15p-57")],
    [hf!("0x1.2d52092ce19f6p-4"), hf!("-0x1.9a088a8bf6b2cp-59"), hf!("0x1.fe9cdad01883ap-1"), hf!("0x1.521ecd0c67e35p-57")],
    [hf!("0x1.917a6bc29b42cp-4"), hf!("-0x1.e2718d26ed688p-60"), hf!("0x1.fd88da3d12526p-1"), hf!("-0x1.87df6378811c7p-55")],
    [hf!("0x1.f564e56a9730ep-4"), hf!("0x1.a2704729ae56dp-59"), hf!("0x1.fc26470e19fd3p-1"), hf!("0x1.1ec8668ecaceep-55")],
    [hf!("0x1.2c8106e8e613ap-3"), hf!("0x1.13000a89a11ep-58"), hf!("0x1.fa7557f08a517p-1"), hf!("-0x1.7a0a8ca13571fp-55")],
    [hf!("0x1.5e214448b3fc6p-3"), hf!("0x1.531ff779ddac6p-57"), hf!("0x1.f8764fa714ba9p-1"), hf!("0x1.ab256778ffcb6p-56")],
    [hf!("0x1.8f8b83c69a60bp-3"), hf!("-0x1.26d19b9ff8d82p-57"), hf!("0x1.f6297cff75cbp-1"), hf!("0x1.562172a361fd3p-56")],
    [hf!("0x1.c0b826a7e4f63p-3"), hf!("-0x1.af1439e521935p-62"), hf!("0x1.f38f3ac64e589p-1"), hf!("-0x1.d7bafb51f72e6p-56")],
    [hf!("0x1.f19f97b215f1bp-3"), hf!("-0x1.42deef11da2c4p-57"), hf!("0x1.f0a7efb9230d7p-1"), hf!("0x1.52c7adc6b4989p-56")],
    [hf!("0x1.111d262b1f677p-2"), hf!("0x1.824c20ab7aa9ap-56"), hf!("0x1.ed740e7684963p-1"), hf!("0x1.e82c791f59cc2p-56")],
    [hf!("0x1.294062ed59f06p-2"), hf!("-0x1.5d28da2c4612dp-56"), hf!("0x1.e9f4156c62ddap-1"), hf!("0x1.760b1e2e3f81ep-55")],
    [hf!("0x1.4135c94176601p-2"), hf!("0x1.0c97c4afa2518p-56"), hf!("0x1.e6288ec48e112p-1"), hf!("-0x1.16b56f2847754p-57")],
    [hf!("0x1.58f9a75ab1fddp-2"), hf!("-0x1.efdc0d58cf62p-62"), hf!("0x1.e212104f686e5p-1"), hf!("-0x1.014c76c126527p-55")],
    [hf!("0x1.7088530fa459fp-2"), hf!("-0x1.44b19e0864c5dp-56"), hf!("0x1.ddb13b6ccc23cp-1"), hf!("0x1.83c37c6107db3p-55")],
    [hf!("0x1.87de2a6aea963p-2"), hf!("-0x1.72cedd3d5a61p-57"), hf!("0x1.d906bcf328d46p-1"), hf!("0x1.457e610231ac2p-56")],
    [hf!("0x1.9ef7943a8ed8ap-2"), hf!("0x1.6da81290bdbabp-57"), hf!("0x1.d4134d14dc93ap-1"), hf!("-0x1.4ef5295d25af2p-55")],
    [hf!("0x1.b5d1009e15ccp-2"), hf!("0x1.5b362cb974183p-57"), hf!("0x1.ced7af43cc773p-1"), hf!("-0x1.e7b6bb5ab58aep-58")],
    [hf!("0x1.cc66e9931c45ep-2"), hf!("0x1.6850e59c37f8fp-58"), hf!("0x1.c954b213411f5p-1"), hf!("-0x1.2fb761e946603p-58")],
    [hf!("0x1.e2b5d3806f63bp-2"), hf!("0x1.e0d891d3c6841p-58"), hf!("0x1.c38b2f180bdb1p-1"), hf!("-0x1.6e0b1757c8d07p-56")],
    [hf!("0x1.f8ba4dbf89abap-2"), hf!("-0x1.2ec1fc1b776b8p-60"), hf!("0x1.bd7c0ac6f952ap-1"), hf!("-0x1.825a732ac700ap-55")],
    [hf!("0x1.073879922ffeep-1"), hf!("-0x1.a5a014347406cp-55"), hf!("0x1.b728345196e3ep-1"), hf!("-0x1.bc69f324e6d61p-55")],
    [hf!("0x1.11eb3541b4b23p-1"), hf!("-0x1.ef23b69abe4f1p-55"), hf!("0x1.b090a581502p-1"), hf!("-0x1.926da300ffccep-55")],
    [hf!("0x1.1c73b39ae68c8p-1"), hf!("0x1.b25dd267f66p-55"), hf!("0x1.a9b66290ea1a3p-1"), hf!("0x1.9f630e8b6dac8p-60")],
    [hf!("0x1.26d054cdd12dfp-1"), hf!("-0x1.5da743ef3770cp-55"), hf!("0x1.a29a7a0462782p-1"), hf!("-0x1.128bb015df175p-56")],
    [hf!("0x1.30ff7fce17035p-1"), hf!("-0x1.efcc626f74a6fp-57"), hf!("0x1.9b3e047f38741p-1"), hf!("-0x1.30ee286712474p-55")],
    [hf!("0x1.3affa292050b9p-1"), hf!("0x1.e3e25e3954964p-56"), hf!("0x1.93a22499263fbp-1"), hf!("0x1.3d419a920df0bp-55")],
    [hf!("0x1.44cf325091dd6p-1"), hf!("0x1.8076a2cfdc6b3p-57"), hf!("0x1.8bc806b151741p-1"), hf!("-0x1.2c5e12ed1336dp-55")],
    [hf!("0x1.4e6cabbe3e5e9p-1"), hf!("0x1.3c293edceb327p-57"), hf!("0x1.83b0e0bff976ep-1"), hf!("-0x1.6f420f8ea3475p-56")],
    [hf!("0x1.57d69348cecap-1"), hf!("-0x1.75720992bfbb2p-55"), hf!("0x1.7b5df226aafafp-1"), hf!("-0x1.0f537acdf0ad7p-56")],
    [hf!("0x1.610b7551d2cdfp-1"), hf!("-0x1.251b352ff2a37p-56"), hf!("0x1.72d0837efff96p-1"), hf!("0x1.0d4ef0f1d915cp-55")],
    [hf!("0x1.6a09e667f3bcdp-1"), hf!("-0x1.bdd3413b26456p-55"), hf!("0x1.6a09e667f3bcdp-1"), hf!("-0x1.bdd3413b26456p-55")],
    [hf!("0x1.72d0837efff96p-1"), hf!("0x1.0d4ef0f1d915cp-55"), hf!("0x1.610b7551d2cdfp-1"), hf!("-0x1.251b352ff2a37p-56")],
    [hf!("0x1.7b5df226aafafp-1"), hf!("-0x1.0f537acdf0ad7p-56"), hf!("0x1.57d69348cecap-1"), hf!("-0x1.75720992bfbb2p-55")],
    [hf!("0x1.83b0e0bff976ep-1"), hf!("-0x1.6f420f8ea3475p-56"), hf!("0x1.4e6cabbe3e5e9p-1"), hf!("0x1.3c293edceb327p-57")],
    [hf!("0x1.8bc806b151741p-1"), hf!("-0x1.2c5e12ed1336dp-55"), hf!("0x1.44cf325091dd6p-1"), hf!("0x1.8076a2cfdc6b3p-57")],
    [hf!("0x1.93a22499263fbp-1"), hf!("0x1.3d419a920df0bp-55"), hf!("0x1.3affa292050b9p-1"), hf!("0x1.e3e25e3954964p-56")],
    [hf!("0x1.9b3e047f38741p-1"), hf!("-0x1.30ee286712474p-55"), hf!("0x1.30ff7fce17035p-1"), hf!("-0x1.efcc626f74a6fp-57")],
    [hf!("0x1.a29a7a0462782p-1"), hf!("-0x1.128bb015df175p-56"), hf!("0x1.26d054cdd12dfp-1"), hf!("-0x1.5da743ef3770cp-55")],
    [hf!("0x1.a9b66290ea1a3p-1"), hf!("0x1.9f630e8b6dac8p-60"), hf!("0x1.1c73b39ae68c8p-1"), hf!("0x1.b25dd267f66p-55")],
    [hf!("0x1.b090a581502p-1"), hf!("-0x1.926da300ffccep-55"), hf!("0x1.11eb3541b4b23p-1"), hf!("-0x1.ef23b69abe4f1p-55")],
    [hf!("0x1.b728345196e3ep-1"), hf!("-0x1.bc69f324e6d61p-55"), hf!("0x1.073879922ffeep-1"), hf!("-0x1.a5a014347406cp-55")],
    [hf!("0x1.bd7c0ac6f952ap-1"), hf!("-0x1.825a732ac700ap-55"), hf!("0x1.f8ba4dbf89abap-2"), hf!("-0x1.2ec1fc1b776b8p-60")],
    [hf!("0x1.c38b2f180bdb1p-1"), hf!("-0x1.6e0b1757c8d07p-56"), hf!("0x1.e2b5d3806f63bp-2"), hf!("0x1.e0d891d3c6841p-58")],
    [hf!("0x1.c954b213411f5p-1"), hf!("-0x1.2fb761e946603p-58"), hf!("0x1.cc66e9931c45ep-2"), hf!("0x1.6850e59c37f8fp-58")],
    [hf!("0x1.ced7af43cc773p-1"), hf!("-0x1.e7b6bb5ab58aep-58"), hf!("0x1.b5d1009e15ccp-2"), hf!("0x1.5b362cb974183p-57")],
    [hf!("0x1.d4134d14dc93ap-1"), hf!("-0x1.4ef5295d25af2p-55"), hf!("0x1.9ef7943a8ed8ap-2"), hf!("0x1.6da81290bdbabp-57")],
    [hf!("0x1.d906bcf328d46p-1"), hf!("0x1.457e610231ac2p-56"), hf!("0x1.87de2a6aea963p-2"), hf!("-0x1.72cedd3d5a61p-57")],
    [hf!("0x1.ddb13b6ccc23cp-1"), hf!("0x1.83c37c6107db3p-55"), hf!("0x1.7088530fa459fp-2"), hf!("-0x1.44b19e0864c5dp-56")],
    [hf!("0x1.e212104f686e5p-1"), hf!("-0x1.014c76c126527p-55"), hf!("0x1.58f9a75ab1fddp-2"), hf!("-0x1.efdc0d58cf62p-62")],
    [hf!("0x1.e6288ec48e112p-1"), hf!("-0x1.16b56f2847754p-57"), hf!("0x1.4135c94176601p-2"), hf!("0x1.0c97c4afa2518p-56")],
    [hf!("0x1.e9f4156c62ddap-1"), hf!("0x1.760b1e2e3f81ep-55"), hf!("0x1.294062ed59f06p-2"), hf!("-0x1.5d28da2c4612dp-56")],
    [hf!("0x1.ed740e7684963p-1"), hf!("0x1.e82c791f59cc2p-56"), hf!("0x1.111d262b1f677p-2"), hf!("0x1.824c20ab7aa9ap-56")],
    [hf!("0x1.f0a7efb9230d7p-1"), hf!("0x1.52c7adc6b4989p-56"), hf!("0x1.f19f97b215f1bp-3"), hf!("-0x1.42deef11da2c4p-57")],
    [hf!("0x1.f38f3ac64e589p-1"), hf!("-0x1.d7bafb51f72e6p-56"), hf!("0x1.c0b826a7e4f63p-3"), hf!("-0x1.af1439e521935p-62")],
    [hf!("0x1.f6297cff75cbp-1"), hf!("0x1.562172a361fd3p-56"), hf!("0x1.8f8b83c69a60bp-3"), hf!("-0x1.26d19b9ff8d82p-57")],
    [hf!("0x1.f8764fa714ba9p-1"), hf!("0x1.ab256778ffcb6p-56"), hf!("0x1.5e214448b3fc6p-3"), hf!("0x1.531ff779ddac6p-57")],
    [hf!("0x1.fa7557f08a517p-1"), hf!("-0x1.7a0a8ca13571fp-55"), hf!("0x1.2c8106e8e613ap-3"), hf!("0x1.13000a89a11ep-58")],
    [hf!("0x1.fc26470e19fd3p-1"), hf!("0x1.1ec8668ecaceep-55"), hf!("0x1.f564e56a9730ep-4"), hf!("0x1.a2704729ae56dp-59")],
    [hf!("0x1.fd88da3d12526p-1"), hf!("-0x1.87df6378811c7p-55"), hf!("0x1.917a6bc29b42cp-4"), hf!("-0x1.e2718d26ed688p-60")],
    [hf!("0x1.fe9cdad01883ap-1"), hf!("0x1.521ecd0c67e35p-57"), hf!("0x1.2d52092ce19f6p-4"), hf!("-0x1.9a088a8bf6b2cp-59")],
    [hf!("0x1.ff621e3796d7ep-1"), hf!("-0x1.c57bc2e24aa15p-57"), hf!("0x1.91f65f10dd814p-5"), hf!("-0x1.912bd0d569a9p-61")],
    [hf!("0x1.ffd886084cd0dp-1"), hf!("-0x1.1354d4556e4cbp-55"), hf!("0x1.92155f7a3667ep-6"), hf!("-0x1.b1d63091a013p-64")],
    [hf!("0x1p+0"), hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("0x1.ffd886084cd0dp-1"), hf!("-0x1.1354d4556e4cbp-55"), hf!("-0x1.92155f7a3667ep-6"), hf!("0x1.b1d63091a013p-64")],
    [hf!("0x1.ff621e3796d7ep-1"), hf!("-0x1.c57bc2e24aa15p-57"), hf!("-0x1.91f65f10dd814p-5"), hf!("0x1.912bd0d569a9p-61")],
    [hf!("0x1.fe9cdad01883ap-1"), hf!("0x1.521ecd0c67e35p-57"), hf!("-0x1.2d52092ce19f6p-4"), hf!("0x1.9a088a8bf6b2cp-59")],
    [hf!("0x1.fd88da3d12526p-1"), hf!("-0x1.87df6378811c7p-55"), hf!("-0x1.917a6bc29b42cp-4"), hf!("0x1.e2718d26ed688p-60")],
    [hf!("0x1.fc26470e19fd3p-1"), hf!("0x1.1ec8668ecaceep-55"), hf!("-0x1.f564e56a9730ep-4"), hf!("-0x1.a2704729ae56dp-59")],
    [hf!("0x1.fa7557f08a517p-1"), hf!("-0x1.7a0a8ca13571fp-55"), hf!("-0x1.2c8106e8e613ap-3"), hf!("-0x1.13000a89a11ep-58")],
    [hf!("0x1.f8764fa714ba9p-1"), hf!("0x1.ab256778ffcb6p-56"), hf!("-0x1.5e214448b3fc6p-3"), hf!("-0x1.531ff779ddac6p-57")],
    [hf!("0x1.f6297cff75cbp-1"), hf!("0x1.562172a361fd3p-56"), hf!("-0x1.8f8b83c69a60bp-3"), hf!("0x1.26d19b9ff8d82p-57")],
    [hf!("0x1.f38f3ac64e589p-1"), hf!("-0x1.d7bafb51f72e6p-56"), hf!("-0x1.c0b826a7e4f63p-3"), hf!("0x1.af1439e521935p-62")],
    [hf!("0x1.f0a7efb9230d7p-1"), hf!("0x1.52c7adc6b4989p-56"), hf!("-0x1.f19f97b215f1bp-3"), hf!("0x1.42deef11da2c4p-57")],
    [hf!("0x1.ed740e7684963p-1"), hf!("0x1.e82c791f59cc2p-56"), hf!("-0x1.111d262b1f677p-2"), hf!("-0x1.824c20ab7aa9ap-56")],
    [hf!("0x1.e9f4156c62ddap-1"), hf!("0x1.760b1e2e3f81ep-55"), hf!("-0x1.294062ed59f06p-2"), hf!("0x1.5d28da2c4612dp-56")],
    [hf!("0x1.e6288ec48e112p-1"), hf!("-0x1.16b56f2847754p-57"), hf!("-0x1.4135c94176601p-2"), hf!("-0x1.0c97c4afa2518p-56")],
    [hf!("0x1.e212104f686e5p-1"), hf!("-0x1.014c76c126527p-55"), hf!("-0x1.58f9a75ab1fddp-2"), hf!("0x1.efdc0d58cf62p-62")],
    [hf!("0x1.ddb13b6ccc23cp-1"), hf!("0x1.83c37c6107db3p-55"), hf!("-0x1.7088530fa459fp-2"), hf!("0x1.44b19e0864c5dp-56")],
    [hf!("0x1.d906bcf328d46p-1"), hf!("0x1.457e610231ac2p-56"), hf!("-0x1.87de2a6aea963p-2"), hf!("0x1.72cedd3d5a61p-57")],
    [hf!("0x1.d4134d14dc93ap-1"), hf!("-0x1.4ef5295d25af2p-55"), hf!("-0x1.9ef7943a8ed8ap-2"), hf!("-0x1.6da81290bdbabp-57")],
    [hf!("0x1.ced7af43cc773p-1"), hf!("-0x1.e7b6bb5ab58aep-58"), hf!("-0x1.b5d1009e15ccp-2"), hf!("-0x1.5b362cb974183p-57")],
    [hf!("0x1.c954b213411f5p-1"), hf!("-0x1.2fb761e946603p-58"), hf!("-0x1.cc66e9931c45ep-2"), hf!("-0x1.6850e59c37f8fp-58")],
    [hf!("0x1.c38b2f180bdb1p-1"), hf!("-0x1.6e0b1757c8d07p-56"), hf!("-0x1.e2b5d3806f63bp-2"), hf!("-0x1.e0d891d3c6841p-58")],
    [hf!("0x1.bd7c0ac6f952ap-1"), hf!("-0x1.825a732ac700ap-55"), hf!("-0x1.f8ba4dbf89abap-2"), hf!("0x1.2ec1fc1b776b8p-60")],
    [hf!("0x1.b728345196e3ep-1"), hf!("-0x1.bc69f324e6d61p-55"), hf!("-0x1.073879922ffeep-1"), hf!("0x1.a5a014347406cp-55")],
    [hf!("0x1.b090a581502p-1"), hf!("-0x1.926da300ffccep-55"), hf!("-0x1.11eb3541b4b23p-1"), hf!("0x1.ef23b69abe4f1p-55")],
    [hf!("0x1.a9b66290ea1a3p-1"), hf!("0x1.9f630e8b6dac8p-60"), hf!("-0x1.1c73b39ae68c8p-1"), hf!("-0x1.b25dd267f66p-55")],
    [hf!("0x1.a29a7a0462782p-1"), hf!("-0x1.128bb015df175p-56"), hf!("-0x1.26d054cdd12dfp-1"), hf!("0x1.5da743ef3770cp-55")],
    [hf!("0x1.9b3e047f38741p-1"), hf!("-0x1.30ee286712474p-55"), hf!("-0x1.30ff7fce17035p-1"), hf!("0x1.efcc626f74a6fp-57")],
    [hf!("0x1.93a22499263fbp-1"), hf!("0x1.3d419a920df0bp-55"), hf!("-0x1.3affa292050b9p-1"), hf!("-0x1.e3e25e3954964p-56")],
    [hf!("0x1.8bc806b151741p-1"), hf!("-0x1.2c5e12ed1336dp-55"), hf!("-0x1.44cf325091dd6p-1"), hf!("-0x1.8076a2cfdc6b3p-57")],
    [hf!("0x1.83b0e0bff976ep-1"), hf!("-0x1.6f420f8ea3475p-56"), hf!("-0x1.4e6cabbe3e5e9p-1"), hf!("-0x1.3c293edceb327p-57")],
    [hf!("0x1.7b5df226aafafp-1"), hf!("-0x1.0f537acdf0ad7p-56"), hf!("-0x1.57d69348cecap-1"), hf!("0x1.75720992bfbb2p-55")],
    [hf!("0x1.72d0837efff96p-1"), hf!("0x1.0d4ef0f1d915cp-55"), hf!("-0x1.610b7551d2cdfp-1"), hf!("0x1.251b352ff2a37p-56")],
    [hf!("0x1.6a09e667f3bcdp-1"), hf!("-0x1.bdd3413b26456p-55"), hf!("-0x1.6a09e667f3bcdp-1"), hf!("0x1.bdd3413b26456p-55")],
    [hf!("0x1.610b7551d2cdfp-1"), hf!("-0x1.251b352ff2a37p-56"), hf!("-0x1.72d0837efff96p-1"), hf!("-0x1.0d4ef0f1d915cp-55")],
    [hf!("0x1.57d69348cecap-1"), hf!("-0x1.75720992bfbb2p-55"), hf!("-0x1.7b5df226aafafp-1"), hf!("0x1.0f537acdf0ad7p-56")],
    [hf!("0x1.4e6cabbe3e5e9p-1"), hf!("0x1.3c293edceb327p-57"), hf!("-0x1.83b0e0bff976ep-1"), hf!("0x1.6f420f8ea3475p-56")],
    [hf!("0x1.44cf325091dd6p-1"), hf!("0x1.8076a2cfdc6b3p-57"), hf!("-0x1.8bc806b151741p-1"), hf!("0x1.2c5e12ed1336dp-55")],
    [hf!("0x1.3affa292050b9p-1"), hf!("0x1.e3e25e3954964p-56"), hf!("-0x1.93a22499263fbp-1"), hf!("-0x1.3d419a920df0bp-55")],
    [hf!("0x1.30ff7fce17035p-1"), hf!("-0x1.efcc626f74a6fp-57"), hf!("-0x1.9b3e047f38741p-1"), hf!("0x1.30ee286712474p-55")],
    [hf!("0x1.26d054cdd12dfp-1"), hf!("-0x1.5da743ef3770cp-55"), hf!("-0x1.a29a7a0462782p-1"), hf!("0x1.128bb015df175p-56")],
    [hf!("0x1.1c73b39ae68c8p-1"), hf!("0x1.b25dd267f66p-55"), hf!("-0x1.a9b66290ea1a3p-1"), hf!("-0x1.9f630e8b6dac8p-60")],
    [hf!("0x1.11eb3541b4b23p-1"), hf!("-0x1.ef23b69abe4f1p-55"), hf!("-0x1.b090a581502p-1"), hf!("0x1.926da300ffccep-55")],
    [hf!("0x1.073879922ffeep-1"), hf!("-0x1.a5a014347406cp-55"), hf!("-0x1.b728345196e3ep-1"), hf!("0x1.bc69f324e6d61p-55")],
    [hf!("0x1.f8ba4dbf89abap-2"), hf!("-0x1.2ec1fc1b776b8p-60"), hf!("-0x1.bd7c0ac6f952ap-1"), hf!("0x1.825a732ac700ap-55")],
    [hf!("0x1.e2b5d3806f63bp-2"), hf!("0x1.e0d891d3c6841p-58"), hf!("-0x1.c38b2f180bdb1p-1"), hf!("0x1.6e0b1757c8d07p-56")],
    [hf!("0x1.cc66e9931c45ep-2"), hf!("0x1.6850e59c37f8fp-58"), hf!("-0x1.c954b213411f5p-1"), hf!("0x1.2fb761e946603p-58")],
    [hf!("0x1.b5d1009e15ccp-2"), hf!("0x1.5b362cb974183p-57"), hf!("-0x1.ced7af43cc773p-1"), hf!("0x1.e7b6bb5ab58aep-58")],
    [hf!("0x1.9ef7943a8ed8ap-2"), hf!("0x1.6da81290bdbabp-57"), hf!("-0x1.d4134d14dc93ap-1"), hf!("0x1.4ef5295d25af2p-55")],
    [hf!("0x1.87de2a6aea963p-2"), hf!("-0x1.72cedd3d5a61p-57"), hf!("-0x1.d906bcf328d46p-1"), hf!("-0x1.457e610231ac2p-56")],
    [hf!("0x1.7088530fa459fp-2"), hf!("-0x1.44b19e0864c5dp-56"), hf!("-0x1.ddb13b6ccc23cp-1"), hf!("-0x1.83c37c6107db3p-55")],
    [hf!("0x1.58f9a75ab1fddp-2"), hf!("-0x1.efdc0d58cf62p-62"), hf!("-0x1.e212104f686e5p-1"), hf!("0x1.014c76c126527p-55")],
    [hf!("0x1.4135c94176601p-2"), hf!("0x1.0c97c4afa2518p-56"), hf!("-0x1.e6288ec48e112p-1"), hf!("0x1.16b56f2847754p-57")],
    [hf!("0x1.294062ed59f06p-2"), hf!("-0x1.5d28da2c4612dp-56"), hf!("-0x1.e9f4156c62ddap-1"), hf!("-0x1.760b1e2e3f81ep-55")],
    [hf!("0x1.111d262b1f677p-2"), hf!("0x1.824c20ab7aa9ap-56"), hf!("-0x1.ed740e7684963p-1"), hf!("-0x1.e82c791f59cc2p-56")],
    [hf!("0x1.f19f97b215f1bp-3"), hf!("-0x1.42deef11da2c4p-57"), hf!("-0x1.f0a7efb9230d7p-1"), hf!("-0x1.52c7adc6b4989p-56")],
    [hf!("0x1.c0b826a7e4f63p-3"), hf!("-0x1.af1439e521935p-62"), hf!("-0x1.f38f3ac64e589p-1"), hf!("0x1.d7bafb51f72e6p-56")],
    [hf!("0x1.8f8b83c69a60bp-3"), hf!("-0x1.26d19b9ff8d82p-57"), hf!("-0x1.f6297cff75cbp-1"), hf!("-0x1.562172a361fd3p-56")],
    [hf!("0x1.5e214448b3fc6p-3"), hf!("0x1.531ff779ddac6p-57"), hf!("-0x1.f8764fa714ba9p-1"), hf!("-0x1.ab256778ffcb6p-56")],
    [hf!("0x1.2c8106e8e613ap-3"), hf!("0x1.13000a89a11ep-58"), hf!("-0x1.fa7557f08a517p-1"), hf!("0x1.7a0a8ca13571fp-55")],
    [hf!("0x1.f564e56a9730ep-4"), hf!("0x1.a2704729ae56dp-59"), hf!("-0x1.fc26470e19fd3p-1"), hf!("-0x1.1ec8668ecaceep-55")],
    [hf!("0x1.917a6bc29b42cp-4"), hf!("-0x1.e2718d26ed688p-60"), hf!("-0x1.fd88da3d12526p-1"), hf!("0x1.87df6378811c7p-55")],
    [hf!("0x1.2d52092ce19f6p-4"), hf!("-0x1.9a088a8bf6b2cp-59"), hf!("-0x1.fe9cdad01883ap-1"), hf!("-0x1.521ecd0c67e35p-57")],
    [hf!("0x1.91f65f10dd814p-5"), hf!("-0x1.912bd0d569a9p-61"), hf!("-0x1.ff621e3796d7ep-1"), hf!("0x1.c57bc2e24aa15p-57")],
    [hf!("0x1.92155f7a3667ep-6"), hf!("-0x1.b1d63091a013p-64"), hf!("-0x1.ffd886084cd0dp-1"), hf!("0x1.1354d4556e4cbp-55")],
];
const SC_U2: [[f64; 4]; 128] = [
    [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x1p+0"), hf!("0x0p+0")],
    [hf!("0x1.921fb51aeb57cp-13"), hf!("-0x1.a6e1d4916c435p-67"), hf!("0x1.ffffff621619cp-1"), hf!("-0x1.7507dbbbd8fe6p-55")],
    [hf!("0x1.921fb49ee4ea6p-12"), hf!("0x1.e894d744a453ep-66"), hf!("0x1.fffffd8858675p-1"), hf!("-0x1.79f0e54748eabp-55")],
    [hf!("0x1.2d97c6dc23a75p-11"), hf!("-0x1.1c27727253849p-66"), hf!("0x1.fffffa72c6e9dp-1"), hf!("0x1.ffa0e2a0e5c29p-56")],
    [hf!("0x1.921fb2aecb36p-11"), hf!("0x1.876157e566b4cp-65"), hf!("0x1.fffff62161a34p-1"), hf!("-0x1.136dcb1f9b9c4p-57")],
    [hf!("0x1.f6a79d8965ebap-11"), hf!("-0x1.a2a951670a396p-65"), hf!("0x1.fffff09428963p-1"), hf!("0x1.2f505fba9c0bp-55")],
    [hf!("0x1.2d97c396f8497p-10"), hf!("-0x1.45cb4cc3d0fb1p-66"), hf!("0x1.ffffe9cb1bc62p-1"), hf!("0x1.0fe9fa3478ec9p-56")],
    [hf!("0x1.5fdbb7af33fbbp-10"), hf!("0x1.c0c37a5d5101dp-65"), hf!("0x1.ffffe1c63b373p-1"), hf!("0x1.a50f155e87e56p-55")],
    [hf!("0x1.921faaee6472ep-10"), hf!("-0x1.ee52e284a9df8p-64"), hf!("0x1.ffffd88586ee6p-1"), hf!("0x1.1af64f173ae5bp-55")],
    [hf!("0x1.c4639d358815ap-10"), hf!("0x1.0ffa0e86b4dccp-69"), hf!("0x1.ffffce08fef16p-1"), hf!("0x1.92e420a03bf59p-58")],
    [hf!("0x1.f6a78e659d4b6p-10"), hf!("0x1.cb8a9b355ac8p-64"), hf!("0x1.ffffc250a346ap-1"), hf!("0x1.d099c02280c58p-56")],
    [hf!("0x1.1475bf2fd13e2p-9"), hf!("-0x1.4ae6ded9797ccp-63"), hf!("0x1.ffffb55c73f56p-1"), hf!("0x1.ee2ae1596963ap-55")],
    [hf!("0x1.2d97b6824b087p-9"), hf!("-0x1.9dae69dd4f97fp-63"), hf!("0x1.ffffa72c7105bp-1"), hf!("-0x1.564ec4a452371p-55")],
    [hf!("0x1.46b9ad1abb397p-9"), hf!("-0x1.ac1b1950e9dc6p-64"), hf!("0x1.ffff97c09a803p-1"), hf!("-0x1.961ec991858f1p-56")],
    [hf!("0x1.5fdba2e9a1066p-9"), hf!("0x1.f1ed8abaaa608p-64"), hf!("0x1.ffff8718f06e7p-1"), hf!("0x1.793938ee3fc9ap-57")],
    [hf!("0x1.78fd97df7ba51p-9"), hf!("-0x1.2f2580c9ba856p-63"), hf!("0x1.ffff753572dacp-1"), hf!("-0x1.5df4d689b3227p-57")],
    [hf!("0x1.921f8becca4bap-9"), hf!("0x1.2ba407bcab5b2p-63"), hf!("0x1.ffff621621d02p-1"), hf!("-0x1.6acfcebc82813p-56")],
    [hf!("0x1.ab417f020c31p-9"), hf!("0x1.7fb6c9ae3781ap-65"), hf!("0x1.ffff4dbafd5a6p-1"), hf!("-0x1.d017de84ebc3fp-55")],
    [hf!("0x1.c463710fc08c9p-9"), hf!("-0x1.f621bbef801cfp-64"), hf!("0x1.ffff38240586p-1"), hf!("-0x1.f949383d834ep-61")],
    [hf!("0x1.dd85620666965p-9"), hf!("0x1.5a1a4ecd8345ap-65"), hf!("0x1.ffff21513a606p-1"), hf!("0x1.ee48b39cc31cfp-56")],
    [hf!("0x1.f6a751d67d871p-9"), hf!("-0x1.66bdef183ff59p-63"), hf!("0x1.ffff09429bf7ap-1"), hf!("-0x1.cabd3ded13a63p-55")],
    [hf!("0x1.07e4a038424c1p-8"), hf!("0x1.7e6886ed9bec7p-63"), hf!("0x1.fffeeff82a5a7p-1"), hf!("0x1.6efc1cf23e273p-55")],
    [hf!("0x1.147596e27d81fp-8"), hf!("-0x1.bbfe9edba714ap-62"), hf!("0x1.fffed571e5989p-1"), hf!("0x1.151c0e15503cfp-55")],
    [hf!("0x1.21068ce230028p-8"), hf!("0x1.6ce44ca79798dp-63"), hf!("0x1.fffeb9afcdc25p-1"), hf!("0x1.32c5af9456b9fp-57")],
    [hf!("0x1.2d97822f996bcp-8"), hf!("0x1.3e5a15ed6aa3ep-62"), hf!("0x1.fffe9cb1e2e8dp-1"), hf!("-0x1.10f44663fd601p-55")],
    [hf!("0x1.3a2876c2f95cp-8"), hf!("0x1.03f5805a36f7ep-63"), hf!("0x1.fffe7e78251dep-1"), hf!("0x1.89b8834c8800cp-55")],
    [hf!("0x1.46b96a948f72p-8"), hf!("-0x1.3fbff884c87dap-65"), hf!("0x1.fffe5f0294744p-1"), hf!("0x1.5e809bdc855fcp-55")],
    [hf!("0x1.534a5d9c9b4dp-8"), hf!("-0x1.8653d3b3f3bf5p-62"), hf!("0x1.fffe3e5130ff5p-1"), hf!("0x1.8d94f3d6ca2d6p-57")],
    [hf!("0x1.5fdb4fd35c8cbp-8"), hf!("-0x1.4b73d73e9b437p-62"), hf!("0x1.fffe1c63fad33p-1"), hf!("0x1.429d08eb02c47p-55")],
    [hf!("0x1.6c6c413112d15p-8"), hf!("-0x1.c66913985b2a8p-63"), hf!("0x1.fffdf93af204ep-1"), hf!("-0x1.4ade22d9f9483p-56")],
    [hf!("0x1.78fd31adfdbbap-8"), hf!("-0x1.03bf7bee2893dp-64"), hf!("0x1.fffdd4d616aap-1"), hf!("-0x1.422710e8c8595p-55")],
    [hf!("0x1.858e21425cecfp-8"), hf!("-0x1.5af2befb31c3cp-63"), hf!("0x1.fffdaf3568d9p-1"), hf!("0x1.99c62dc3a22acp-58")],
    [hf!("0x1.921f0fe670071p-8"), hf!("0x1.ab967fe6b7a9bp-64"), hf!("0x1.fffd8858e8a92p-1"), hf!("0x1.359c71883bcf7p-55")],
    [hf!("0x1.9eaffd9276ac8p-8"), hf!("-0x1.558e4e5ccafc7p-62"), hf!("0x1.fffd604096326p-1"), hf!("-0x1.7d6bdd1c1f436p-60")],
    [hf!("0x1.ab40ea3eb0803p-8"), hf!("-0x1.7fe2a8e15f257p-67"), hf!("0x1.fffd36ec718d7p-1"), hf!("-0x1.5c59ffcfba7e4p-56")],
    [hf!("0x1.b7d1d5e35d25dp-8"), hf!("0x1.9cfe67f192cd7p-62"), hf!("0x1.fffd0c5c7ad3dp-1"), hf!("-0x1.19d99906d21e9p-55")],
    [hf!("0x1.c462c078bc41bp-8"), hf!("0x1.9f6db9a6ada3cp-62"), hf!("0x1.fffce090b21fcp-1"), hf!("-0x1.0389138f7e5efp-55")],
    [hf!("0x1.d0f3a9f70d78cp-8"), hf!("-0x1.a08e48b732df4p-65"), hf!("0x1.fffcb389178c4p-1"), hf!("0x1.2883b1fe7d578p-56")],
    [hf!("0x1.dd84925690709p-8"), hf!("-0x1.0441c939bd6dap-62"), hf!("0x1.fffc8545ab352p-1"), hf!("0x1.61157c68f984bp-55")],
    [hf!("0x1.ea15798f84cf7p-8"), hf!("-0x1.bd41d0fe0c595p-62"), hf!("0x1.fffc55c66d36fp-1"), hf!("-0x1.ab98d6fcf9cd6p-58")],
    [hf!("0x1.f6a65f9a2a3c6p-8"), hf!("-0x1.de8c48783f3aep-62"), hf!("0x1.fffc250b5daefp-1"), hf!("-0x1.13b48657081cdp-55")],
    [hf!("0x1.019ba237602f9p-7"), hf!("-0x1.2479c7145927dp-61"), hf!("0x1.fffbf3147cbb3p-1"), hf!("-0x1.6a078c1216e21p-55")],
    [hf!("0x1.07e41402c3701p-7"), hf!("-0x1.93e58a2a04d27p-67"), hf!("0x1.fffbbfe1ca7a8p-1"), hf!("-0x1.698b82e41cfaep-56")],
    [hf!("0x1.0e2c852b5eb46p-7"), hf!("-0x1.9b8495e4ec41dp-61"), hf!("0x1.fffb8b73470c8p-1"), hf!("-0x1.bc4e4be396442p-55")],
    [hf!("0x1.1474f5ad51d17p-7"), hf!("-0x1.a0fb850f9330dp-62"), hf!("0x1.fffb55c8f2917p-1"), hf!("0x1.6af540576eb51p-55")],
    [hf!("0x1.1abd6584bc9cbp-7"), hf!("0x1.21b927d9670ccp-61"), hf!("0x1.fffb1ee2cd2a9p-1"), hf!("-0x1.3ee83959a5f1dp-56")],
    [hf!("0x1.2105d4adbeecp-7"), hf!("0x1.4e6ed5742dcf7p-61"), hf!("0x1.fffae6c0d6f9ap-1"), hf!("-0x1.102fd2cb5b72p-56")],
    [hf!("0x1.274e43247895ap-7"), hf!("-0x1.46ca3539434eap-63"), hf!("0x1.fffaad6310214p-1"), hf!("0x1.b8629443a759ap-55")],
    [hf!("0x1.2d96b0e509703p-7"), hf!("-0x1.1e9131ff52dc9p-63"), hf!("0x1.fffa72c978c4fp-1"), hf!("-0x1.22cb000328f91p-55")],
    [hf!("0x1.33df1deb9152dp-7"), hf!("0x1.f5fb935dbf892p-62"), hf!("0x1.fffa36f41108bp-1"), hf!("0x1.55d1c829905c6p-57")],
    [hf!("0x1.3a278a3430152p-7"), hf!("-0x1.2c26d82855518p-63"), hf!("0x1.fff9f9e2d9118p-1"), hf!("0x1.102f90f3495ep-57")],
    [hf!("0x1.406ff5bb058f1p-7"), hf!("0x1.6e66ff4bcd327p-61"), hf!("0x1.fff9bb95d105p-1"), hf!("0x1.7fb680db05f83p-55")],
    [hf!("0x1.46b8607c31993p-7"), hf!("0x1.91d1ac2a2ced6p-61"), hf!("0x1.fff97c0cf909bp-1"), hf!("-0x1.b418b1f88cf02p-57")],
    [hf!("0x1.4d00ca73d40c8p-7"), hf!("-0x1.fae7469c8dbd1p-61"), hf!("0x1.fff93b485146bp-1"), hf!("-0x1.43e02406fb373p-55")],
    [hf!("0x1.5349339e0cc25p-7"), hf!("-0x1.ec016ea8e8f27p-64"), hf!("0x1.fff8f947d9e3fp-1"), hf!("-0x1.2cefd02ebe75cp-59")],
    [hf!("0x1.59919bf6fb94bp-7"), hf!("-0x1.1ca7261e51e18p-62"), hf!("0x1.fff8b60b930a3p-1"), hf!("0x1.97dbe1fdcab9p-56")],
    [hf!("0x1.5fda037ac05e1p-7"), hf!("-0x1.ff59bf4b574eep-61"), hf!("0x1.fff871937ce2fp-1"), hf!("-0x1.38dae49f0be32p-57")],
    [hf!("0x1.66226a257af95p-7"), hf!("0x1.3cd7a66dfafc8p-61"), hf!("0x1.fff82bdf97986p-1"), hf!("-0x1.507b1e2913e3bp-57")],
    [hf!("0x1.6c6acff34b421p-7"), hf!("0x1.b03798bbe7197p-63"), hf!("0x1.fff7e4efe3558p-1"), hf!("0x1.ebe425d873a16p-57")],
    [hf!("0x1.72b334e051144p-7"), hf!("0x1.caf2df425ef35p-62"), hf!("0x1.fff79cc460462p-1"), hf!("-0x1.6c8d94412b92ap-55")],
    [hf!("0x1.78fb98e8ac4c8p-7"), hf!("-0x1.555202816f3a5p-61"), hf!("0x1.fff7535d0e96bp-1"), hf!("-0x1.c5727ff41299bp-56")],
    [hf!("0x1.7f43fc087cc7dp-7"), hf!("0x1.00a2a3a85d253p-61"), hf!("0x1.fff708b9ee748p-1"), hf!("-0x1.7ff8f5cefe85ap-60")],
    [hf!("0x1.858c5e3be264p-7"), hf!("-0x1.ee9c7105192d8p-62"), hf!("0x1.fff6bcdb000dap-1"), hf!("-0x1.65348e4f5cd16p-57")],
    [hf!("0x1.8bd4bf7efcff3p-7"), hf!("0x1.66640846e6109p-63"), hf!("0x1.fff66fc04390dp-1"), hf!("0x1.77f5704f2756cp-55")],
    [hf!("0x1.921d1fcdec784p-7"), hf!("0x1.9878ebe836d9dp-61"), hf!("0x1.fff62169b92dbp-1"), hf!("0x1.5dda3c81fbd0dp-55")],
    [hf!("0x1.98657f24d0aeap-7"), hf!("0x1.11d4d1d1806d2p-61"), hf!("0x1.fff5d1d761149p-1"), hf!("0x1.e7b86f31e2875p-63")],
    [hf!("0x1.9eaddd7fc9825p-7"), hf!("-0x1.5adb5adfd3669p-62"), hf!("0x1.fff581093b768p-1"), hf!("-0x1.3eeee9513ae4cp-55")],
    [hf!("0x1.a4f63adaf6d3ep-7"), hf!("-0x1.f838d8dd726dcp-64"), hf!("0x1.fff52eff48855p-1"), hf!("-0x1.514532e82de3fp-57")],
    [hf!("0x1.ab3e973278849p-7"), hf!("0x1.35b145a18353cp-61"), hf!("0x1.fff4dbb98873ap-1"), hf!("0x1.857663dc92252p-55")],
    [hf!("0x1.b186f2826e765p-7"), hf!("-0x1.6b3b32921e88cp-61"), hf!("0x1.fff48737fb74ep-1"), hf!("-0x1.d462b0c1681e7p-58")],
    [hf!("0x1.b7cf4cc6f88b8p-7"), hf!("-0x1.32c6a4623533p-62"), hf!("0x1.fff4317aa1bd2p-1"), hf!("-0x1.6a0039355b637p-55")],
    [hf!("0x1.be17a5fc36a75p-7"), hf!("0x1.c404548edfc51p-63"), hf!("0x1.fff3da817b814p-1"), hf!("-0x1.2b464e14730cp-55")],
    [hf!("0x1.c45ffe1e48ad9p-7"), hf!("0x1.4060e4bd32e79p-63"), hf!("0x1.fff3824c88f6fp-1"), hf!("-0x1.ed820f3fe698p-55")],
    [hf!("0x1.caa855294e82bp-7"), hf!("0x1.eca8fa79834dep-66"), hf!("0x1.fff328dbca549p-1"), hf!("-0x1.6ca1af321dc1cp-55")],
    [hf!("0x1.d0f0ab19680bdp-7"), hf!("-0x1.e9c612f8a4102p-64"), hf!("0x1.fff2ce2f3fd15p-1"), hf!("-0x1.62ccf8bdb122fp-56")],
    [hf!("0x1.d738ffeab52ecp-7"), hf!("-0x1.c110bc5257c8cp-62"), hf!("0x1.fff27246e9a52p-1"), hf!("-0x1.16d6346f3f55fp-59")],
    [hf!("0x1.dd81539955d2p-7"), hf!("-0x1.eaf6d880c7f01p-61"), hf!("0x1.fff21522c808bp-1"), hf!("0x1.a190e2d2eaf6ep-56")],
    [hf!("0x1.e3c9a62169dcbp-7"), hf!("0x1.6666333e35e32p-61"), hf!("0x1.fff1b6c2db358p-1"), hf!("-0x1.f4664a9ad833cp-56")],
    [hf!("0x1.ea11f77f1136ep-7"), hf!("-0x1.7a617506aacb8p-62"), hf!("0x1.fff157272365bp-1"), hf!("0x1.44ef64386476p-57")],
    [hf!("0x1.f05a47ae6bc91p-7"), hf!("-0x1.0935bb936be66p-64"), hf!("0x1.fff0f64fa0d45p-1"), hf!("-0x1.ac9acb9bb8d2dp-56")],
    [hf!("0x1.f6a296ab997cbp-7"), hf!("-0x1.f2943d8fe7033p-61"), hf!("0x1.fff0943c53bd1p-1"), hf!("-0x1.47399f361d158p-55")],
    [hf!("0x1.fceae472ba3bcp-7"), hf!("-0x1.3a08b1804396p-64"), hf!("0x1.fff030ed3c5c7p-1"), hf!("-0x1.2504b1dc047e8p-55")],
    [hf!("0x1.0199987ff6f89p-6"), hf!("0x1.8daccef2e2556p-60"), hf!("0x1.ffefcc625aefbp-1"), hf!("0x1.fbb0dd6af1603p-59")],
    [hf!("0x1.04bdbe27aa444p-6"), hf!("0x1.0c87a06c6956dp-60"), hf!("0x1.ffef669bafb4ep-1"), hf!("-0x1.b5a4e5318177bp-58")],
    [hf!("0x1.07e1e32e86f72p-6"), hf!("-0x1.f40145dde0463p-60"), hf!("0x1.ffeeff993aeacp-1"), hf!("-0x1.99db334be163bp-58")],
    [hf!("0x1.0b0607929d07ap-6"), hf!("0x1.f989b780d54e7p-61"), hf!("0x1.ffee975afcd0ep-1"), hf!("-0x1.2df82b9320ecdp-55")],
    [hf!("0x1.0e2a2b51fc6cep-6"), hf!("-0x1.2ca118aaa212fp-61"), hf!("0x1.ffee2de0f5a78p-1"), hf!("0x1.9daa217acc1bp-58")],
    [hf!("0x1.114e4e6ab51e2p-6"), hf!("0x1.10d53d5e0ffc5p-62"), hf!("0x1.ffedc32b25afcp-1"), hf!("-0x1.bb89d7b0d4487p-64")],
    [hf!("0x1.147270dad7133p-6"), hf!("0x1.8769e00e018p-63"), hf!("0x1.ffed57398d2b7p-1"), hf!("-0x1.0bb0db6384cf3p-55")],
    [hf!("0x1.179692a072443p-6"), hf!("0x1.d40c977f2fe27p-60"), hf!("0x1.ffecea0c2c5d2p-1"), hf!("-0x1.7a22a10e4cb4fp-55")],
    [hf!("0x1.1abab3b996a9dp-6"), hf!("-0x1.e21a2ef2391d3p-60"), hf!("0x1.ffec7ba303882p-1"), hf!("0x1.b209ec7100e1ap-56")],
    [hf!("0x1.1dded424543cep-6"), hf!("0x1.2ecdb3d03a70bp-61"), hf!("0x1.ffec0bfe12f0ap-1"), hf!("0x1.8b1483b4090edp-56")],
    [hf!("0x1.2102f3debaf6fp-6"), hf!("-0x1.45a1ea37e10eap-62"), hf!("0x1.ffeb9b1d5adb7p-1"), hf!("0x1.d5b363c2f437p-55")],
    [hf!("0x1.242712e6dad1cp-6"), hf!("0x1.0317d8ce1d1b9p-60"), hf!("0x1.ffeb2900db8e4p-1"), hf!("0x1.18f6a66301d6p-57")],
    [hf!("0x1.274b313ac3c7ap-6"), hf!("0x1.b29e49acf7e7ep-60"), hf!("0x1.ffeab5a8954f6p-1"), hf!("0x1.0652cfe4cebfap-55")],
    [hf!("0x1.2a6f4ed885d35p-6"), hf!("-0x1.5a8a13d8f9966p-60"), hf!("0x1.ffea41148866p-1"), hf!("0x1.b77e2735c69f9p-55")],
    [hf!("0x1.2d936bbe30efdp-6"), hf!("0x1.b5f91ee371d64p-61"), hf!("0x1.ffe9cb44b51a1p-1"), hf!("0x1.5b43366df667p-56")],
    [hf!("0x1.30b787e9d518dp-6"), hf!("0x1.b620c940df42ap-60"), hf!("0x1.ffe954391bb43p-1"), hf!("0x1.ddd5377beef1ap-56")],
    [hf!("0x1.33dba359824a6p-6"), hf!("-0x1.6c4020b5f32a8p-61"), hf!("0x1.ffe8dbf1bc7dep-1"), hf!("-0x1.cc391831cbcdp-55")],
    [hf!("0x1.36ffbe0b4880ep-6"), hf!("0x1.4b88026f4e07bp-61"), hf!("0x1.ffe8626e97c13p-1"), hf!("0x1.cdb27525fcaf7p-56")],
    [hf!("0x1.3a23d7fd37b96p-6"), hf!("-0x1.dd9e849a0a5d5p-60"), hf!("0x1.ffe7e7afadc94p-1"), hf!("-0x1.db1225b06b02cp-55")],
    [hf!("0x1.3d47f12d5ff12p-6"), hf!("0x1.add51eab25dd4p-60"), hf!("0x1.ffe76bb4fee1ap-1"), hf!("-0x1.0c43dae9e89c6p-57")],
    [hf!("0x1.406c0999d1263p-6"), hf!("-0x1.cf7cbeea1ddcfp-61"), hf!("0x1.ffe6ee7e8b56ep-1"), hf!("0x1.7ecac48a7b7bcp-58")],
    [hf!("0x1.439021409b56cp-6"), hf!("0x1.81352c74c7ae2p-62"), hf!("0x1.ffe6700c53764p-1"), hf!("-0x1.4f502302afd49p-55")],
    [hf!("0x1.46b4381fce81bp-6"), hf!("0x1.ff9f89fb65be3p-60"), hf!("0x1.ffe5f05e578dbp-1"), hf!("-0x1.b71f7469ecc13p-56")],
    [hf!("0x1.49d84e357aa66p-6"), hf!("-0x1.9143373e36698p-61"), hf!("0x1.ffe56f7497ecp-1"), hf!("-0x1.ddf92a8d40b3p-55")],
    [hf!("0x1.4cfc637fafc48p-6"), hf!("-0x1.a3541bb15d5bap-60"), hf!("0x1.ffe4ed4f14e0ap-1"), hf!("0x1.e48478b2f0ba1p-56")],
    [hf!("0x1.502077fc7ddc5p-6"), hf!("0x1.25236a8347d96p-60"), hf!("0x1.ffe469edcebbfp-1"), hf!("0x1.8fc7557d6bc53p-55")],
    [hf!("0x1.53448ba9f4eebp-6"), hf!("0x1.e6adde30ec695p-61"), hf!("0x1.ffe3e550c5cfp-1"), hf!("-0x1.58fb3ae72192ep-55")],
    [hf!("0x1.56689e8624fcep-6"), hf!("-0x1.b967a2d3ee5b3p-61"), hf!("0x1.ffe35f77fa6b8p-1"), hf!("-0x1.a7661b121429ap-57")],
    [hf!("0x1.598cb08f1e089p-6"), hf!("0x1.56f9c34c216b4p-60"), hf!("0x1.ffe2d8636ce41p-1"), hf!("0x1.b4243168ab5a4p-57")],
    [hf!("0x1.5cb0c1c2f0142p-6"), hf!("0x1.c2c42ac4d436cp-60"), hf!("0x1.ffe250131d8cp-1"), hf!("0x1.ed2d09d5789d3p-55")],
    [hf!("0x1.5fd4d21fab226p-6"), hf!("-0x1.0c0a91c37851cp-61"), hf!("0x1.ffe1c6870cb77p-1"), hf!("0x1.89aa14768323ep-55")],
    [hf!("0x1.62f8e1a35f369p-6"), hf!("-0x1.44ab93e20133fp-60"), hf!("0x1.ffe13bbf3abb3p-1"), hf!("0x1.6721eee289b1dp-55")],
    [hf!("0x1.661cf04c1c548p-6"), hf!("0x1.3d6cc7ce6ff57p-60"), hf!("0x1.ffe0afbba7ecep-1"), hf!("0x1.6ecd981464044p-57")],
    [hf!("0x1.6940fe17f280bp-6"), hf!("-0x1.84bf8988cc42p-60"), hf!("0x1.ffe0227c54a2dp-1"), hf!("0x1.eeed1d70e13e2p-55")],
    [hf!("0x1.6c650b04f1bfep-6"), hf!("0x1.53e382471fa0cp-69"), hf!("0x1.ffdf940141344p-1"), hf!("-0x1.a63fc248c2dacp-55")],
    [hf!("0x1.6f8917112a179p-6"), hf!("0x1.b6de0ad6e9445p-60"), hf!("0x1.ffdf044a6df8fp-1"), hf!("-0x1.798cfb498d8b1p-55")],
    [hf!("0x1.72ad223aab8ddp-6"), hf!("-0x1.cf17a0ad13b4ap-60"), hf!("0x1.ffde7357db499p-1"), hf!("0x1.09337deb3ff5ap-59")],
    [hf!("0x1.75d12c7f8629p-6"), hf!("-0x1.07d8473495aaep-60"), hf!("0x1.ffdde129897f9p-1"), hf!("0x1.44e8786dedb6bp-55")],
    [hf!("0x1.78f535ddc9f04p-6"), hf!("0x1.b194ad9b1aa97p-61"), hf!("0x1.ffdd4dbf78f52p-1"), hf!("0x1.216679a26323dp-55")],
    [hf!("0x1.7c193e5386eb4p-6"), hf!("0x1.725118c2860e7p-63"), hf!("0x1.ffdcb919aa053p-1"), hf!("-0x1.55c1ce37ae6f6p-56")],
    [hf!("0x1.7f3d45decd222p-6"), hf!("0x1.2fe8cfe80809dp-60"), hf!("0x1.ffdc23381d0b6p-1"), hf!("0x1.00d15f9603fedp-57")],
    [hf!("0x1.82614c7dac9dbp-6"), hf!("0x1.e95f011ac18c6p-63"), hf!("0x1.ffdb8c1ad2643p-1"), hf!("0x1.e79471744a0cbp-56")],
    [hf!("0x1.8585522e35674p-6"), hf!("-0x1.d5a766c5894c1p-60"), hf!("0x1.ffdaf3c1ca6cep-1"), hf!("-0x1.9c0f0834fa422p-56")],
    [hf!("0x1.88a956ee7788ap-6"), hf!("0x1.19dfbd12ff726p-61"), hf!("0x1.ffda5a2d05835p-1"), hf!("0x1.6dbc405ff8e25p-55")],
    [hf!("0x1.8bcd5abc830c7p-6"), hf!("-0x1.f7d609f14a311p-60"), hf!("0x1.ffd9bf5c84066p-1"), hf!("-0x1.35167a6ce828dp-55")],
    [hf!("0x1.8ef15d9667fdap-6"), hf!("-0x1.668dc9ba82a7p-60"), hf!("0x1.ffd9235046557p-1"), hf!("-0x1.c3c6e16616fb2p-56")],
];

// ---------------------------------------------------------------------------
// tan
//
// From src/binary64/tan/tan.c:
//   Correctly-rounded tangent function for binary64 value.
//   Copyright (c) 2022-2025 Paul Zimmermann and Tom Hubrecht
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// tan.c carries its own copy of the 128-bit arithmetic (from dint.h and
// pow.[ch]), which differs from log's in its exponent convention and its
// operations, so it is kept separately here as TanDint.
// ---------------------------------------------------------------------------

/// (-1)^sgn * (hi/2^64 + lo/2^128) * 2^ex; `r` is hi and lo as one integer.
#[derive(Clone, Copy)]
struct TanDint {
    r: u128,
    ex: i64,
    sgn: u64,
}

impl TanDint {
    const fn new(hi: u64, lo: u64, ex: i64, sgn: u64) -> TanDint {
        TanDint { r: ((hi as u128) << 64) | lo as u128, ex, sgn }
    }
    #[inline(always)]
    fn hi(&self) -> u64 {
        (self.r >> 64) as u64
    }
    #[inline(always)]
    fn lo(&self) -> u64 {
        self.r as u64
    }
    #[inline(always)]
    fn set(&mut self, hi: u64, lo: u64) {
        self.r = ((hi as u128) << 64) | lo as u128;
    }
}

/// 0, chosen so that tan_dint_tod(ZERO) = 0
const TAN_ZERO: TanDint = TanDint::new(0, 0, -1076, 0);
const TAN_ONE: TanDint = TanDint::new(0x8000000000000000, 0, 1, 0);
/// 1/2^11
const TAN_MAGIC: TanDint = TanDint::new(0x8000000000000000, 0, -10, 0);

fn tan_cmp_dint_abs(a: &TanDint, b: &TanDint) -> i32 {
    if a.hi() == 0 {
        return if b.hi() == 0 { 0 } else { -1 };
    }
    if b.hi() == 0 {
        return 1;
    }
    if a.ex != b.ex {
        return if a.ex > b.ex { 1 } else { -1 };
    }
    if a.r != b.r {
        return if a.r > b.r { 1 } else { -1 };
    }
    0
}

/// Sum, error at most 2 ulps; exact in the Sterbenz case.
fn tan_add_dint(a: &TanDint, b: &TanDint) -> TanDint {
    if a.hi() | a.lo() == 0 {
        return *b;
    }
    let (a, b) = match tan_cmp_dint_abs(a, b) {
        0 => {
            if a.sgn ^ b.sgn != 0 {
                return TAN_ZERO;
            }
            let mut r = *a;
            r.ex += 1;
            return r;
        }
        -1 => (b, a),
        _ => (a, b),
    };
    // |a| > |b|, so a.ex >= b.ex
    let aa = a.r;
    let mut bb = b.r;
    let k = (a.ex - b.ex) as u64;
    if k > 0 {
        bb = if k < 128 { bb >> k } else { 0 };
    }
    let sgn = a.sgn;
    let mut r = TanDint { r: 0, ex: a.ex, sgn };
    let mut c;
    if a.sgn ^ b.sgn != 0 {
        c = aa.wrapping_sub(bb);
        let ch = (c >> 64) as u64;
        let mut ex = if ch != 0 {
            ch.leading_zeros()
        } else {
            64 + (c as u64).leading_zeros()
        };
        if ex > 0 {
            c = if k == 1 {
                (aa << ex).wrapping_sub(b.r << (ex - 1)) // the Sterbenz case
            } else {
                (aa << ex).wrapping_sub(bb << ex)
            };
            r.ex -= ex as i64;
            ex = ((c >> 64) as u64).leading_zeros();
        }
        c = if ex < 128 { c << ex } else { 0 };
        r.ex -= ex as i64;
    } else {
        c = aa.wrapping_add(bb);
        if c < aa {
            c = (1u128 << 127) | (c >> 1);
            r.ex += 1;
        }
    }
    r.r = c;
    r
}

/// Product, error at most 6 ulps.
fn tan_mul_dint(a: &TanDint, b: &TanDint) -> TanDint {
    let bh = b.hi() as u128;
    let bl = b.lo() as u128;
    let m1 = a.hi() as u128 * bl;
    let m2 = a.lo() as u128 * bh;
    let mut r = a.hi() as u128 * bh;
    r = r.wrapping_add((m1 >> 64) + (m2 >> 64));
    let ex = (r >> 127) as u64; // make hi start with a 1
    r <<= 1 - ex;
    TanDint { r, ex: a.ex + b.ex + ex as i64 - 1, sgn: a.sgn ^ b.sgn }
}

/// Product with b's low part zero, error at most 2 ulps.
fn tan_mul_dint_21(a: &TanDint, b: &TanDint) -> TanDint {
    let bh = b.hi() as u128;
    let hi = a.hi() as u128 * bh;
    let lo = a.lo() as u128 * bh;
    let mut r = hi.wrapping_add(lo >> 64);
    let ex = (r >> 127) as u64;
    r <<= 1 - ex;
    TanDint { r, ex: a.ex + b.ex + ex as i64 - 1, sgn: a.sgn ^ b.sgn }
}

/// 1/a (a non-zero), error at most 4.003 ulps.
fn tan_inv_dint(a: &TanDint) -> TanDint {
    let h = a.hi(); // 2^63 <= h < 2^64
    let i = ((h >> 55) & 0xff) as usize;
    let mut t = TAN_TINV[i];
    // three Newton iterations on the 64-bit integer inverse
    let mut e = (1u128 << 127).wrapping_sub(h as u128 * t as u128);
    e = t as u128 * (e >> 55);
    t = t.wrapping_add((e >> 72) as u64);
    e = (1u128 << 127).wrapping_sub(h as u128 * t as u128);
    e = t as u128 * (e >> 47);
    t = t.wrapping_add((e >> 80) as u64);
    e = (1u128 << 127).wrapping_sub(h as u128 * t as u128);
    e = t as u128 * (e >> 31);
    t = t.wrapping_add((e >> 96) as u64);
    let mut r = TanDint::new(t, 0, 1 - a.ex, 1);
    // one more Newton step in 128 bits: r + r*(1 - a*r)
    let mut q = tan_mul_dint_21(a, &r); // -a*r
    r.sgn = 0;
    q = tan_add_dint(&TAN_ONE, &q);
    q = tan_mul_dint(&r, &q);
    tan_add_dint(&r, &q)
}

/// b/a (a non-zero), relative error < 2^-123.67.
fn tan_div_dint(b: &TanDint, a: &TanDint) -> TanDint {
    let r = tan_inv_dint(a);
    tan_mul_dint(&r, b)
}

/// A non-zero double as a TanDint.
fn tan_dint_fromd(b: f64) -> TanDint {
    let u = b.to_bits();
    let e = ((u >> 52) & 0x7ff) as i64;
    let hi = (u & (!0u64 >> 12)) + if e != 0 { 1u64 << 52 } else { 0 };
    let ex = e - 0x3fe;
    let t = hi.leading_zeros() as i64;
    TanDint::new(hi << t, 0, ex - if t > 11 { t - 12 } else { 0 }, (b < 0.0) as u64)
}

/// Round a TanDint below the normal range to the subnormal precision
/// (round to nearest, as the C does for FE_TONEAREST).
fn tan_subnormalize_dint(a: &mut TanDint) {
    if a.ex > -1023 {
        return;
    }
    let ex = (-(1011 + a.ex)) as u64;
    let mut hi = a.hi() >> ex;
    let md = (a.hi() >> (ex - 1)) & 1;
    let lo = ((a.hi() & (!0u64 >> ex)) != 0 || a.lo() != 0) as u64;
    hi += if lo != 0 { md } else { hi & md };
    a.set(hi << ex, 0);
    if a.hi() == 0 {
        a.ex += 1;
        a.set(1u64 << 63, 0);
    }
}

/// A TanDint as the nearest double.
fn tan_dint_tod(a: &mut TanDint) -> f64 {
    tan_subnormalize_dint(a);
    let hi = a.hi();
    let mut r = (hi >> 11) | (0x3ffu64 << 52);
    let mut rd = 0.0;
    if (hi >> 10) & 1 != 0 {
        rd += hf!("0x1p-53");
    }
    if hi & 0x3ff != 0 || a.lo() != 0 {
        rd += hf!("0x1p-54");
    }
    if a.sgn != 0 {
        rd = -rd;
    }
    r |= a.sgn << 63;
    let mut rf = f64::from_bits(r) + rd;
    let ef;
    if a.ex > -1022 {
        if a.ex > 1024 {
            if a.ex == 1025 {
                rf *= hf!("0x1p+1");
                ef = hf!("0x1p+1023");
            } else {
                rf = hf!("0x1.fffffffffffffp+1023");
                ef = hf!("0x1.fffffffffffffp+1023");
            }
        } else {
            ef = f64::from_bits((((a.ex + 1022) & 0x7ff) as u64) << 52);
        }
    } else if a.ex < -1073 {
        if a.ex == -1074 {
            rf *= hf!("0x1p-1");
            ef = hf!("0x1p-1074");
        } else {
            rf = hf!("0x0.0000000000001p-1022");
            ef = hf!("0x0.0000000000001p-1022");
        }
    } else {
        // 64-bit, as intended (the C's `1l` is 32 bits on Windows)
        ef = f64::from_bits(1u64 << (a.ex + 1073));
    }
    rf * ef
}

#[inline(always)]
fn tan_a_mul(a: f64, b: f64) -> (f64, f64) {
    let hi = a * b;
    (hi, fma(a, b, -hi))
}

/// a * (bh + bl), error at most ulp(lo).
#[inline(always)]
fn tan_s_mul(a: f64, bh: f64, bl: f64) -> (f64, f64) {
    let (hi, lo) = tan_a_mul(a, bh);
    (hi, fma(a, bl, lo))
}

#[inline(always)]
fn tan_d_mul(ah: f64, al: f64, bh: f64, bl: f64) -> (f64, f64) {
    let (hi, s) = tan_a_mul(ah, bh);
    let t = fma(al, bh, s);
    (hi, fma(ah, bl, t))
}

/// sin2pi(xh + xl) for -2^-24 <= xh+xl < 2^-11 + 2^-24, uh + ul ~ x^2.
fn tan_eval_ps_fast(xh: f64, xl: f64, uh: f64, ul: f64) -> (f64, f64) {
    let p = &TAN_PSFAST;
    let mut h = p[4];
    h = fma(h, uh, p[3]);
    h = fma(h, uh, p[2]);
    let (h1, l1) = tan_s_mul(h, uh, ul);
    let (h2, t) = fasttwosum(p[0], h1);
    let l2 = l1 + (p[1] + t);
    tan_d_mul(h2, l2, xh, xl)
}

/// cos2pi(xh + xl), likewise.
fn tan_eval_pc_fast(uh: f64, ul: f64) -> (f64, f64) {
    let p = &TAN_PCFAST;
    let mut h = p[4];
    h = fma(h, uh, p[3]);
    h = fma(h, uh, p[2]);
    let (h1, l1) = tan_s_mul(h, uh, ul);
    let (h2, t) = fasttwosum(p[0], h1);
    (h2, l1 + (p[1] + t))
}

/// sin2pi(X) for 0 <= X < 2^-11 (X2 ~ X^2).
fn tan_eval_ps(x: &TanDint, x2: &TanDint) -> TanDint {
    let mut y = tan_mul_dint_21(x2, &TAN_PS[5]);
    y = tan_add_dint(&y, &TAN_PS[4]);
    for k in (0..4).rev() {
        y = tan_mul_dint(&y, x2);
        y = tan_add_dint(&y, &TAN_PS[k]);
    }
    tan_mul_dint(&y, x)
}

/// cos2pi(X) for 0 <= X < 2^-11.
fn tan_eval_pc(x2: &TanDint) -> TanDint {
    let mut y = tan_mul_dint_21(x2, &TAN_PC[5]);
    y = tan_add_dint(&y, &TAN_PC[4]);
    for k in (0..4).rev() {
        y = tan_mul_dint(&y, x2);
        y = tan_add_dint(&y, &TAN_PC[k]);
    }
    y
}

fn tan_normalize(x: &mut TanDint) {
    let (mut hi, mut lo) = (x.hi(), x.lo());
    if hi != 0 {
        let cnt = hi.leading_zeros();
        if cnt != 0 {
            hi = (hi << cnt) | (lo >> (64 - cnt));
            lo <<= cnt;
        }
        x.ex -= cnt as i64;
    } else if lo != 0 {
        let cnt = lo.leading_zeros();
        hi = lo << cnt;
        lo = 0;
        x.ex -= 64 + cnt as i64;
    }
    x.set(hi, lo);
}

/// X/(2pi) mod 1, relative error < 2^-126.67 (X normalized in and out).
fn tan_reduce(x: &mut TanDint) {
    let e = x.ex as i32;
    if e <= 1 {
        // |X| < 2: multiply by T[0]/2^64 + T[1]/2^128
        let xh = x.hi();
        let mut u = xh as u128 * TAN_T[1] as u128;
        let tiny = u as u64;
        let mut lo = (u >> 64) as u64;
        u = xh as u128 * TAN_T[0] as u128;
        lo = lo.wrapping_add(u as u64);
        let hi = ((u >> 64) as u64).wrapping_add((lo < u as u64) as u64);
        x.set(hi, lo);
        let e0 = x.ex;
        tan_normalize(x);
        let d = e0 - x.ex;
        if d != 0 {
            let lo = x.lo() | (tiny >> (64 - d));
            x.set(x.hi(), lo);
        }
        return;
    }
    let i = if e < 127 { 0 } else { ((e - 127 + 64 - 1) / 64) as usize };
    let xh = x.hi() as u128;
    let mut c = [0u64; 5];
    let mut u = xh * TAN_T[i + 3] as u128;
    c[0] = u as u64;
    c[1] = (u >> 64) as u64;
    u = xh * TAN_T[i + 2] as u128;
    c[1] = c[1].wrapping_add(u as u64);
    c[2] = ((u >> 64) as u64).wrapping_add((c[1] < u as u64) as u64);
    u = xh * TAN_T[i + 1] as u128;
    c[2] = c[2].wrapping_add(u as u64);
    c[3] = ((u >> 64) as u64).wrapping_add((c[2] < u as u64) as u64);
    u = xh * TAN_T[i] as u128;
    c[3] = c[3].wrapping_add(u as u64);
    c[4] = ((u >> 64) as u64).wrapping_add((c[3] < u as u64) as u64);
    let f = e - 64 * i as i32; // hi*T[i]/2^128 is multiplied by 2^f
    let (hi, lo, tiny);
    if f < 64 {
        hi = (c[4] << f) | (c[3] >> (64 - f));
        lo = (c[3] << f) | (c[2] >> (64 - f));
        tiny = (c[2] << f) | (c[1] >> (64 - f));
    } else if f == 64 {
        hi = c[3];
        lo = c[2];
        tiny = c[1];
    } else {
        // 65 <= f <= 127
        let g = f - 64;
        let u = (xh * TAN_T[i + 4] as u128) >> 64;
        let c0 = (c[0] as u128).wrapping_add(u) as u64;
        let carry = (c0 as u128) < u;
        c[0] = c0;
        c[1] = c[1].wrapping_add(carry as u64);
        c[2] = c[2].wrapping_add((carry && c[1] == 0) as u64);
        c[3] = c[3].wrapping_add((carry && c[1] == 0 && c[2] == 0) as u64);
        c[4] = c[4].wrapping_add((carry && c[1] == 0 && c[2] == 0 && c[3] == 0) as u64);
        hi = (c[3] << g) | (c[2] >> (64 - g));
        lo = (c[2] << g) | (c[1] >> (64 - g));
        tiny = (c[1] << g) | (c[0] >> (64 - g));
    }
    x.set(hi, lo);
    x.ex = 0;
    tan_normalize(x);
    if x.ex < 0 {
        let lo = x.lo() | (tiny >> (64 + x.ex));
        x.set(x.hi(), lo);
    }
}

/// X = i/2^11 + Xout with 0 <= Xout < 2^-11, for 0 <= X < 1 (exact).
fn tan_reduce2(x: &mut TanDint) -> i32 {
    if x.ex <= -11 {
        return 0;
    }
    let sh = (64 - 11 - x.ex) as u32;
    let i = (x.hi() >> sh) as i32;
    x.set(x.hi() & ((1u64 << sh) - 1), x.lo());
    tan_normalize(x);
    i
}

/// c1/2^64 + c0/2^128 as a double-double (truncated).
fn tan_set_dd(mut c1: u64, mut c0: u64) -> (f64, f64) {
    if c1 != 0 {
        let e = c1.leading_zeros() as u64;
        if e != 0 {
            c1 = (c1 << e) | (c0 >> (64 - e));
            c0 <<= e;
        }
        let f = 0x3fe - e;
        let h = f64::from_bits((f << 52) | ((c1 << 1) >> 12));
        c0 = (c1 << 53) | (c0 >> 11);
        if c0 != 0 {
            let g = c0.leading_zeros() as u64;
            if g != 0 {
                c0 <<= g;
            }
            let l = f64::from_bits((f.wrapping_sub(53 + g) << 52) | ((c0 << 1) >> 12));
            return (h, l);
        }
        (h, 0.0)
    } else if c0 != 0 {
        let e = c0.leading_zeros() as u64;
        let f = 0x3fe - 64 - e;
        c0 = if e == 63 { 0 } else { c0 << (e + 1) };
        let h = f64::from_bits((f << 52) | (c0 >> 12));
        c0 <<= 52;
        if c0 != 0 {
            let g = c0.leading_zeros() as u64;
            c0 <<= g + 1;
            let l = f64::from_bits((f.wrapping_sub(53 + g) << 52) | (c0 >> 12));
            return (h, l);
        }
        (h, 0.0)
    } else {
        (0.0, 0.0)
    }
}

/// For 0x1.7137449123ef6p-26 < x: i and h + l with i/2^11 + h + l ~
/// frac(x/(2pi)), error < 2^-104.815, |h| < 2^-11, |l| < 2^-52.36.
fn tan_reduce_fast(x: f64) -> (i32, f64, f64) {
    let (mut h, l);
    if x <= hf!("0x1.921fb54442d17p+2") {
        // x < 2pi: multiply by CH + CL ~ 1/(2pi)
        const CH: f64 = hf!("0x1.45f306dc9c883p-3");
        const CL: f64 = hf!("-0x1.6b01ec5417056p-57");
        let (a, b) = tan_a_mul(CH, x);
        h = a;
        l = fma(CL, x, b);
    } else {
        let tu = x.to_bits();
        let mut e = ((tu >> 52) & 0x7ff) as i32;
        let m = (1u64 << 52) | (tu & 0xfffffffffffff);
        let mut c = [0u64; 3];
        if e <= 1074 {
            let v = m as u128 * TAN_T[2] as u128;
            let mut u = m as u128 * TAN_T[1] as u128;
            c[0] = (u as u64).wrapping_add((v >> 64) as u64);
            c[1] = ((u >> 64) as u64).wrapping_add((c[0] < u as u64) as u64);
            u = m as u128 * TAN_T[0] as u128;
            c[1] = c[1].wrapping_add(u as u64);
            c[2] = ((u >> 64) as u64).wrapping_add((c[1] < u as u64) as u64);
            e = 1075 - e;
        } else {
            let i = ((e - 1138 + 63) / 64) as usize;
            let v = m as u128 * TAN_T[i + 3] as u128;
            let mut u = m as u128 * TAN_T[i + 2] as u128;
            c[0] = (u as u64).wrapping_add((v >> 64) as u64);
            c[1] = ((u >> 64) as u64).wrapping_add((c[0] < u as u64) as u64);
            u = m as u128 * TAN_T[i + 1] as u128;
            c[1] = c[1].wrapping_add(u as u64);
            c[2] = ((u >> 64) as u64).wrapping_add((c[1] < u as u64) as u64);
            u = m as u128 * TAN_T[i] as u128;
            c[2] = c[2].wrapping_add(u as u64);
            e = 1139 + ((i as i32) << 6) - e;
        }
        if e == 64 {
            c[0] = c[1];
            c[1] = c[2];
        } else {
            c[0] = (c[1] << (64 - e)) | (c[0] >> e);
            c[1] = (c[2] << (64 - e)) | (c[1] >> e);
        }
        let (a, b) = tan_set_dd(c[1], c[0]);
        h = a;
        l = b;
    }
    // h * 2^11 is in [0, 2^11): truncation is floor, and core has no floor
    let i = (h * hf!("0x1p11")) as i64 as f64;
    h = fma(i, hf!("-0x1p-11"), h);
    (i as i32, h, l)
}

/// (bh + bl) / (ah + al)
#[inline(always)]
fn tan_fast_div(bh: f64, bl: f64, ah: f64, al: f64) -> (f64, f64) {
    let y = 1.0 / ah;
    let h = bh * y;
    let eh = fma(ah, -h, bh);
    let el = fma(al, -h, bl);
    (h, y * (eh + el))
}

/// The fast path: (h, l, err) with tan(x) ~ h + l within err.
fn tan_fast(x: f64) -> (f64, f64, f64) {
    let mut neg = (x < 0.0) as i32;
    let mut is_tan = 1;
    let absx = if neg != 0 { -x } else { x };
    let (mut i, mut h, mut l) = tan_reduce_fast(absx);
    i &= 0x3ff;
    // x/(2pi) mod 1 in [1/2, 1): tan(x) = tan(x - pi)
    is_tan ^= i >> 9;
    neg ^= i >> 9;
    i &= 0x1ff;
    // in [1/4, 1/2): tan(x) = -1/tan(pi/2 - x)
    if i & 0x100 != 0 {
        is_tan = (is_tan == 0) as i32;
        i = 0x1ff - i;
        h = hf!("0x1p-11") - h;
        l = -l;
    }
    if i == 0 && h < hf!("0x1p-37") {
        return (h, l, hf!("0x1p0")); // forces the accurate path
    }
    let i = i as usize;
    h -= TAN_SC[i][0];
    let (h0, l0) = fasttwosum(h, l);
    let (uh, ul0) = tan_a_mul(h0, h0);
    let ul = fma(h0 + h0, l0, ul0);
    let (sh, sl) = tan_eval_ps_fast(h0, l0, uh, ul);
    let (ch, cl) = tan_eval_pc_fast(uh, ul);
    // sin(a+b) = sin a cos b + cos a sin b
    let (sh0, sl0) = tan_s_mul(TAN_SC[i][2], sh, sl);
    let (ch0, cl0) = tan_s_mul(TAN_SC[i][1], ch, cl);
    let (h1, l1a) = fasttwosum(ch0, sh0);
    let l1 = l1a + (sl0 + cl0);
    // cos(a+b) = cos a cos b - sin a sin b
    let (ch2, cl2) = tan_s_mul(TAN_SC[i][2], ch, cl);
    let (sh2, sl2) = tan_s_mul(TAN_SC[i][1], sh, sl);
    let (h2, l2a) = fasttwosum(ch2, -sh2);
    let l2 = l2a + (cl2 - sl2);
    let (mut rh, mut rl) = if is_tan != 0 {
        tan_fast_div(h1, l1, h2, l2)
    } else {
        tan_fast_div(h2, l2, h1, l1)
    };
    let s = if neg != 0 { -1.0 } else { 1.0 };
    rh *= s;
    rl *= s;
    (rh, rl, rh * hf!("0x1.1ap-66"))
}

/// The accurate path, in 128-bit arithmetic.
#[cold]
fn tan_accurate(x: f64) -> f64 {
    let absx = if x > 0.0 { x } else { -x };
    let mut xd = tan_dint_fromd(absx);
    tan_reduce(&mut xd);
    let mut is_tan = true;
    let mut neg = x < 0.0;
    let mut i = tan_reduce2(&mut xd);
    i &= 0x3ff;
    if i & 0x200 != 0 {
        is_tan = false;
        neg = !neg;
        i &= 0x1ff;
    }
    if i & 0x100 != 0 {
        is_tan = !is_tan;
        xd.sgn = 1;
        xd = tan_add_dint(&TAN_MAGIC, &xd); // 2^-11 - X
        i = 0x1ff - i;
    }
    let i = i as usize;
    let x2 = tan_mul_dint(&xd, &xd);
    let mut u = tan_eval_pc(&x2);
    let mut v = tan_eval_ps(&xd, &x2);
    let uu = tan_mul_dint(&TAN_S[i], &u);
    let vv = tan_mul_dint(&TAN_C[i], &v);
    let sin = tan_add_dint(&uu, &vv);
    u = tan_mul_dint(&TAN_C[i], &u);
    v = tan_mul_dint(&TAN_S[i], &v);
    v.sgn = 1 - v.sgn;
    let cos = tan_add_dint(&u, &v);
    let mut q = if is_tan { tan_div_dint(&sin, &cos) } else { tan_div_dint(&cos, &sin) };
    // the hardest cases, decided ahead of time
    const ERR: u64 = 86;
    let lo0 = q.lo().wrapping_sub(ERR);
    let hi0 = q.hi().wrapping_sub((lo0 > q.lo()) as u64);
    let lo1 = q.lo().wrapping_add(ERR);
    let hi1 = q.hi().wrapping_add((lo1 < q.lo()) as u64);
    if (hi0 >> 10) != (hi1 >> 10) {
        const EXCEPTIONS: [[f64; 3]; 2] = [
            [hf!("0x1.dffffffffff1fp-22"), hf!("0x1.e000000000151p-22"), hf!("0x1.fffffffffffffp-76")],
            [hf!("0x1.dfffffffffc7cp-21"), hf!("0x1.e000000000546p-21"), hf!("-0x1.658bcedb6e1d4p-147")],
        ];
        for row in &EXCEPTIONS {
            if x.abs() == row[0] {
                return if x > 0.0 { row[1] + row[2] } else { -row[1] - row[2] };
            }
        }
    }
    if neg {
        q.sgn = 1 - q.sgn;
    }
    tan_dint_tod(&mut q)
}

/// Tangent, correctly rounded.
pub fn cr_tan(x: f64) -> f64 {
    let tu = x.to_bits();
    let e = ((tu >> 52) & 0x7ff) as i32;
    if e == 0x7ff {
        if (tu << 1) == 0x7ffu64 << 53 {
            return f64::NAN; // tan(+/-Inf) = NaN
        }
        return x + x; // NaN
    }
    let ux = tu & 0x7fffffffffffffff;
    if ux <= 0x3e4d12ed0af1a27e {
        // |x| <= 0x1.d12ed0af1a27ep-27: tan(x) rounds as x nudged away
        if x == 0.0 {
            return x;
        }
        return fma(x, hf!("0x1p-54"), x);
    }
    let (h, l, err) = tan_fast(x);
    let left = h + (l - err);
    let right = h + (l + err);
    if left == right {
        return left;
    }
    tan_accurate(x)
}

// tan's tables. TAN_S[i] and TAN_C[i] hold sin and cos of 2pi*i/2^11 in
// 128 bits; TAN_SC[i] = {xi - i/2^11, sin2pi(xi), cos2pi(xi)} for points xi
// chosen so the doubles are accurate to 53+15 bits; TAN_T approximates
// 1/(2pi) to 1280 bits; TAN_PS/TAN_PC and TAN_PSFAST/TAN_PCFAST are the
// sin2pi/cos2pi polynomials of the accurate and fast paths.
const TAN_S: [TanDint; 256] = [
    TanDint::new(0x0, 0x0, 128, 0),
    TanDint::new(0xc90fc5f66525d257, 0x480f7956b6470765, -8, 0),
    TanDint::new(0xc90f87f3380388d5, 0xcb3ff35bd4d81baa, -7, 0),
    TanDint::new(0x96cb587284b81770, 0xb767005691b9d9d1, -6, 0),
    TanDint::new(0xc90e8fe6f63c2330, 0xf1d7d06db39ea9fc, -6, 0),
    TanDint::new(0xfb514b55ccbe541a, 0xd784e031f9af76d6, -6, 0),
    TanDint::new(0x96c9b5df1877e9b5, 0xf91ee371d6467dca, -5, 0),
    TanDint::new(0xafea690fd5912ef3, 0xf56e3c87ae3c56df, -5, 0),
    TanDint::new(0xc90aafbd1b33efc9, 0xc539edcbfda0cf2c, -5, 0),
    TanDint::new(0xe22a7a6729d8e453, 0x850021e392744a4f, -5, 0),
    TanDint::new(0xfb49b98e8e7807f6, 0xb21ccebc9caac3, -5, 0),
    TanDint::new(0x8a342eda160bf5ae, 0xde5b1068d174be9c, -4, 0),
    TanDint::new(0x96c32baca2ae68b4, 0x37b2dd49d5fca3c0, -4, 0),
    TanDint::new(0xa351cb7fc30bc889, 0xb56007d16d4ad5a3, -4, 0),
    TanDint::new(0xafe00694866a1b44, 0xcd34d2751c2e1da7, -4, 0),
    TanDint::new(0xbc6dd52c3a342eb5, 0xf10bfca3d6464012, -4, 0),
    TanDint::new(0xc8fb2f886ec09f37, 0x6a17954b2b7c5171, -4, 0),
    TanDint::new(0xd5880deafc18b534, 0x73d1472472f4a390, -4, 0),
    TanDint::new(0xe214689606bf1676, 0x438b4a73aecd2541, -4, 0),
    TanDint::new(0xeea037cc04764844, 0xc4e92d01a2f42935, -4, 0),
    TanDint::new(0xfb2b73cfc106ff68, 0xf0a0e36a000c7350, -4, 0),
    TanDint::new(0x83db0a7231831d8f, 0x60e782313f6161af, -3, 0),
    TanDint::new(0x8a2009a6b84d9402, 0x77724a2b2a669bc4, -3, 0),
    TanDint::new(0x9064b3a76a22640c, 0x56e0a8b0d177b55d, -3, 0),
    TanDint::new(0x96a9049670cfae65, 0xf77574094d3c35c4, -3, 0),
    TanDint::new(0x9cecf8962d14c822, 0x50ffe4f5caa7f1fa, -3, 0),
    TanDint::new(0xa3308bc93904ad69, 0xdec1b7f2768bdafa, -3, 0),
    TanDint::new(0xa973ba526a6850d9, 0x76f8c63986598c79, -3, 0),
    TanDint::new(0xafb68054d520c60b, 0xfdd2fc0936594c2d, -3, 0),
    TanDint::new(0xb5f8d9f3cd8945d6, 0x924bef13600f9852, -3, 0),
    TanDint::new(0xbc3ac352ead90abe, 0xeb13e106732687f1, -3, 0),
    TanDint::new(0xc27c389609850433, 0xb228a03916371f6f, -3, 0),
    TanDint::new(0xc8bd35e14da15f0e, 0xc7396c894bbf7389, -3, 0),
    TanDint::new(0xcefdb7592542e1e9, 0x6b47b8c44e5b037e, -3, 0),
    TanDint::new(0xd53db9224ae01bca, 0x7337412cf70716cb, -3, 0),
    TanDint::new(0xdb7d3761c7b263b6, 0xbb286d23e11c8337, -3, 0),
    TanDint::new(0xe1bc2e3cf616a7ac, 0x31883b30137c6e62, -3, 0),
    TanDint::new(0xe7fa99d983ee098f, 0xeeb8f9c33340a2f2, -3, 0),
    TanDint::new(0xee38765d74fe4897, 0xed16b994af6c18ae, -3, 0),
    TanDint::new(0xf475bfef2551f5b9, 0x14e1a5488eaeab96, -3, 0),
    TanDint::new(0xfab272b54b9871a2, 0x704729ae56d78a37, -3, 0),
    TanDint::new(0x8077456b7dc2d967, 0x3eac8308f1113e5e, -2, 0),
    TanDint::new(0x8395023dd418e919, 0xdb1f70118c9c2198, -2, 0),
    TanDint::new(0x86b26de5933c2e8e, 0xc5a9decdfaad4db5, -2, 0),
    TanDint::new(0x89cf8676d7abb55b, 0x97965c9860c34e44, -2, 0),
    TanDint::new(0x8cec4a05f12739e8, 0xdcdca90cc73b116a, -2, 0),
    TanDint::new(0x9008b6a763de75b7, 0xa6e3df5975cca9da, -2, 0),
    TanDint::new(0x9324ca6fe9a04b4e, 0x899c4de737feec22, -2, 0),
    TanDint::new(0x964083747309d113, 0xa89a11e07c1fe, -2, 0),
    TanDint::new(0x995bdfca28b53a54, 0x49c4863de522b217, -2, 0),
    TanDint::new(0x9c76dd866c689dcc, 0xe7bc08111d0bfca4, -2, 0),
    TanDint::new(0x9f917abeda4498df, 0xf3ff913a4aadb85e, -2, 0),
    TanDint::new(0xa2abb58949f2ced7, 0xa5dbee6084ee1260, -2, 0),
    TanDint::new(0xa5c58bfbcfd4436a, 0x69fcb11e19f58619, -2, 0),
    TanDint::new(0xa8defc2cbe2f8fcc, 0xcd12a1f6ab6b095, -2, 0),
    TanDint::new(0xabf80432a65ef190, 0x8c95c4c91179176b, -2, 0),
    TanDint::new(0xaf10a22459fe32a6, 0x3feef3bb58b1f10d, -2, 0),
    TanDint::new(0xb228d418ec1869ad, 0x16031a34d4fc855d, -2, 0),
    TanDint::new(0xb5409827b25591f0, 0xcd73fb5d8d45d302, -2, 0),
    TanDint::new(0xb857ec684627fa4c, 0x187e26d290714d70, -2, 0),
    TanDint::new(0xbb6ecef285f98a3a, 0xbddd8a0365d6b1d3, -2, 0),
    TanDint::new(0xbe853dde9658dc60, 0xdfe1b074e22fc666, -2, 0),
    TanDint::new(0xc19b3744e3262dcd, 0xad5a41de48f6b26f, -2, 0),
    TanDint::new(0xc4b0b93e20c0213f, 0xdab4e426409b23a0, -2, 0),
    TanDint::new(0xc7c5c1e34d3055b2, 0x5cc8c00e4fccd850, -2, 0),
    TanDint::new(0xcada4f4db157cf77, 0xfa6171200ab2efc3, -2, 0),
    TanDint::new(0xcdee5f96e21b332c, 0x65a3132adfb7dfd5, -2, 0),
    TanDint::new(0xd101f0d8c18ed1c1, 0xaadb580a1eba209f, -2, 0),
    TanDint::new(0xd415012d802284f0, 0xdf4005ef6a64aa02, -2, 0),
    TanDint::new(0xd7278eaf9dcd5b55, 0x1779df36d1cc8912, -2, 0),
    TanDint::new(0xda399779eb391377, 0xcbabaeb97af8e8aa, -2, 0),
    TanDint::new(0xdd4b19a78aed6515, 0xece7f445cecf1e28, -2, 0),
    TanDint::new(0xe05c1353f27b17e5, 0xebc61ade6ca83cd, -2, 0),
    TanDint::new(0xe36c829aeba6e720, 0x26a0eecdb4f16266, -2, 0),
    TanDint::new(0xe67c659895943123, 0x82b0aecadf808123, -2, 0),
    TanDint::new(0xe98bba6965ef725f, 0xb91caf23416e7e80, -2, 0),
    TanDint::new(0xec9a7f2a2a188aeb, 0x7244ee20f591983b, -2, 0),
    TanDint::new(0xefa8b1f8084ccdfc, 0x1050cdf22f34182f, -2, 0),
    TanDint::new(0xf2b650f080d0da8d, 0x587f3fa044e2d27d, -2, 0),
    TanDint::new(0xf5c35a316f1a3c80, 0x643720de93ba81bd, -2, 0),
    TanDint::new(0xf8cfcbd90af8d57a, 0x4221dc4ba772598d, -2, 0),
    TanDint::new(0xfbdba405e9c00cca, 0xd24d3023da491920, -2, 0),
    TanDint::new(0xfee6e0d6ff6fc5a4, 0x8b74fe2508ab8fc2, -2, 0),
    TanDint::new(0x80f8c035cfee8d76, 0xfd958d68e8b49e6b, -1, 0),
    TanDint::new(0x827dc071bfed6ffa, 0xfb4c92369f0cf008, -1, 0),
    TanDint::new(0x8402702f5b30f2a9, 0xcb07b25a7b0372a7, -1, 0),
    TanDint::new(0x8586ce7ededc809d, 0x9d3dc689006896f4, -1, 0),
    TanDint::new(0x870ada70ba4e6d49, 0x9d52755ece3f70, -1, 0),
    TanDint::new(0x888e93158fb3bb04, 0x984156f553344306, -1, 0),
    TanDint::new(0x8a11f77e349bc245, 0xa66d1d936c38c329, -1, 0),
    TanDint::new(0x8b9506bbb28bb922, 0x575f33366be0afef, -1, 0),
    TanDint::new(0x8d17bfdf47921ac8, 0xcb590d74f64e77c9, -1, 0),
    TanDint::new(0x8e9a21fa66d9ee8d, 0xf2be3ecae62789d4, -1, 0),
    TanDint::new(0x901c2c1eb93dee39, 0x632b9cff5cfee724, -1, 0),
    TanDint::new(0x919ddd5e1ddb8b33, 0x609c464b3dd676ec, -1, 0),
    TanDint::new(0x931f34caaaa5d23a, 0x6a1ff8bfe6396e28, -1, 0),
    TanDint::new(0x94a03176acf82d45, 0xae4ba773da6bf754, -1, 0),
    TanDint::new(0x9620d274aa290339, 0xe06a955a5b8e301d, -1, 0),
    TanDint::new(0x97a116d7601c3515, 0xfc8b7184b21f2d50, -1, 0),
    TanDint::new(0x9920fdb1c5d5783d, 0x9dd1eedf18a2e4df, -1, 0),
    TanDint::new(0x9aa086170c0a8d86, 0x9ffa0d23f3c26c62, -1, 0),
    TanDint::new(0x9c1faf1a9db554af, 0xdab6b478577e7be5, -1, 0),
    TanDint::new(0x9d9e77d020a5bbe6, 0xdb895384528d0d60, -1, 0),
    TanDint::new(0x9f1cdf4b76138b02, 0x98dbd3555ebcdefe, -1, 0),
    TanDint::new(0xa09ae4a0bb300a19, 0x2f895f44a303cc0b, -1, 0),
    TanDint::new(0xa21886e449b78316, 0xd29d23a624acd00c, -1, 0),
    TanDint::new(0xa395c52ab8829dfc, 0x2be036401ba87cc2, -1, 0),
    TanDint::new(0xa5129e88dc17976a, 0x82d9495ead5be348, -1, 0),
    TanDint::new(0xa68f1213c73b5124, 0x17218792857f4c5a, -1, 0),
    TanDint::new(0xa80b1ee0cb823c27, 0x3269f4702b88324a, -1, 0),
    TanDint::new(0xa986c40579e11c0a, 0x8e3bdf8085321556, -1, 0),
    TanDint::new(0xab020097a33da341, 0xc1654b64a0081b46, -1, 0),
    TanDint::new(0xac7cd3ad58fee7f0, 0x811f953984eff83e, -1, 0),
    TanDint::new(0xadf73c5ced9db0f3, 0x9a5318ac6fe94e4d, -1, 0),
    TanDint::new(0xaf7139bcf5349ac6, 0x9fe5f4ea48965e2c, -1, 0),
    TanDint::new(0xb0eacae4461013ed, 0x63c66682bae74898, -1, 0),
    TanDint::new(0xb263eee9f93e3088, 0x695a5332090bb09b, -1, 0),
    TanDint::new(0xb3dca4e56b1e54bb, 0x992d96e5021e3c37, -1, 0),
    TanDint::new(0xb554ebee3bf0b58e, 0x971f4da709ad4378, -1, 0),
    TanDint::new(0xb6ccc31c5065afee, 0x35ebacd79f209137, -1, 0),
    TanDint::new(0xb8442987d22cf576, 0x9cc3ef36746de3b8, -1, 0),
    TanDint::new(0xb9bb1e4930848ead, 0xcdb0531c4e58484b, -1, 0),
    TanDint::new(0xbb31a07920c7b256, 0x55b92083658bb897, -1, 0),
    TanDint::new(0xbca7af309efd7182, 0xa4b0d21fc5036a5, -1, 0),
    TanDint::new(0xbe1d4988ee67380c, 0xd1f90f79f46c7e01, -1, 0),
    TanDint::new(0xbf926e9b9a0f2127, 0x91a1b5eb79658c67, -1, 0),
    TanDint::new(0xc1071d8275561f9b, 0x721853f8e528a934, -1, 0),
    TanDint::new(0xc27b55579c81f96d, 0xcdc2bd470675104d, -1, 0),
    TanDint::new(0xc3ef1535754b168d, 0x3122c2a59efddc37, -1, 0),
    TanDint::new(0xc5625c36af6a222f, 0xf4ff2895ab6ebe89, -1, 0),
    TanDint::new(0xc6d5297645257e8d, 0x14d24739de27e2e9, -1, 0),
    TanDint::new(0xc8477c0f7bde8a98, 0x4ce0246ad4fa74, -1, 0),
    TanDint::new(0xc9b9531de49eb968, 0x4319e5ad5b0dcb84, -1, 0),
    TanDint::new(0xcb2aadbd5ca47af5, 0xfaa3dfe675a65ee2, -1, 0),
    TanDint::new(0xcc9b8b0a0deff5d4, 0x2e663b3c7555a6c3, -1, 0),
    TanDint::new(0xce0bea206fcf9192, 0x3c540a9eec47af38, -1, 0),
    TanDint::new(0xcf7bca1d476c516d, 0xa81290bdbaad62e4, -1, 0),
    TanDint::new(0xd0eb2a1da855fefd, 0xb9302788604e88f1, -1, 0),
    TanDint::new(0xd25a093ef50f2482, 0x721fc87ba1d42456, -1, 0),
    TanDint::new(0xd3c8669edf98d680, 0x87967926fdcecec4, -1, 0),
    TanDint::new(0xd536415b69fe4c54, 0x1df22346611c6b4b, -1, 0),
    TanDint::new(0xd6a39892e6e04764, 0x3090d44db12c418c, -1, 0),
    TanDint::new(0xd8106b63fa0048a0, 0xa573f2aa90434ba5, -1, 0),
    TanDint::new(0xd97cb8ed98cb93f5, 0x2e349483e3fb2a6a, -1, 0),
    TanDint::new(0xdae8804f0ae6015b, 0x362cb974182e3030, -1, 0),
    TanDint::new(0xdc53c0a7eab49b35, 0x3ccca3982328ed8b, -1, 0),
    TanDint::new(0xddbe791825e8099e, 0x1a5bd9269d408d7e, -1, 0),
    TanDint::new(0xdf28a8bffe06ca56, 0xcce2634be2bf54df, -1, 0),
    TanDint::new(0xe0924ec008f734fd, 0x8aa895d5bf3e84ea, -1, 0),
    TanDint::new(0xe1fb6a3931894b38, 0xf7a1f9bd9ba13b6b, -1, 0),
    TanDint::new(0xe363fa4cb8005482, 0x7b32c72e31824e51, -1, 0),
    TanDint::new(0xe4cbfe1c329c453a, 0xd40e9e6b989f89e5, -1, 0),
    TanDint::new(0xe63374c98e22f0b4, 0x2872ce1bfc7ad1cd, -1, 0),
    TanDint::new(0xe79a5d770e6905dc, 0xf1b65cc5fd780262, -1, 0),
    TanDint::new(0xe900b7474edad637, 0x431626c10485bdda, -1, 0),
    TanDint::new(0xea66815d4304e6c8, 0xcc39cfcc29960b1, -1, 0),
    TanDint::new(0xebcbbadc371c4aaa, 0x1d90f780ae951140, -1, 0),
    TanDint::new(0xed3062e7d086c6f0, 0xc71debc372b6f9d4, -1, 0),
    TanDint::new(0xee9478a40e62bf86, 0x2a24164daec85ccb, -1, 0),
    TanDint::new(0xeff7fb354a0eecb1, 0x527233b40d3432bb, -1, 0),
    TanDint::new(0xf15ae9c037b1d8f0, 0x6c48e9e3420b0f1e, -1, 0),
    TanDint::new(0xf2bd4369e6c126d3, 0x7f232aee178c6323, -1, 0),
    TanDint::new(0xf41f0757c2889e84, 0x3c7f10db458c337c, -1, 0),
    TanDint::new(0xf58034af92b102a7, 0x93fa6107c4327527, -1, 0),
    TanDint::new(0xf6e0ca977bc6ac45, 0xe1079824233fef46, -1, 0),
    TanDint::new(0xf840c835ffbfed66, 0xa9a56012067c570c, -1, 0),
    TanDint::new(0xf9a02cb1fe833a0d, 0x8da894471de1a18, -1, 0),
    TanDint::new(0xfafef732b66d1742, 0x343fbf4a7d42af3, -1, 0),
    TanDint::new(0xfc5d26dfc4d5cfda, 0x27c07c911290b8d1, -1, 0),
    TanDint::new(0xfdbabae12696eea4, 0x2377c3799c052fa, -1, 0),
    TanDint::new(0xff17b25f38907dad, 0xa9c6ba50490539f, -1, 0),
    TanDint::new(0x803a06415c170525, 0x6f53873e2f1477ff, 0, 0),
    TanDint::new(0x80e7e43a61f5b6cb, 0x5ca183dc973abc22, 0, 0),
    TanDint::new(0x819572af6decac84, 0x9fba97fdf0c4d24c, 0, 0),
    TanDint::new(0x8242b1357110d372, 0x6fb2123fedfa6e22, 0, 0),
    TanDint::new(0x82ef9f618dc5b70e, 0x91a965931f1a200a, 0, 0),
    TanDint::new(0x839c3cc917ff6cb4, 0xbfd79717f2880abf, 0, 0),
    TanDint::new(0x8448890195846099, 0x246efcff30cb064a, 0, 0),
    TanDint::new(0x84f483a0be2f0403, 0x51917cac857fd5f5, 0, 0),
    TanDint::new(0x85a02c3c7c2f5ca5, 0x327888fe4b62687b, 0, 0),
    TanDint::new(0x864b826aec4c74e5, 0x85043222c9bdd18d, 0, 0),
    TanDint::new(0x86f685c25e25acf5, 0x7e0b9b07548471a2, 0, 0),
    TanDint::new(0x87a135d95473ec89, 0x4e091160e2430712, 0, 0),
    TanDint::new(0x884b9246854ab50b, 0x4f14c8afe4560291, 0, 0),
    TanDint::new(0x88f59aa0da591421, 0xb892ca8361d8c84c, 0, 0),
    TanDint::new(0x899f4e7f712a765e, 0xc88302a31afce54a, 0, 0),
    TanDint::new(0x8a48ad799b6759f3, 0x660558a02136130a, 0, 0),
    TanDint::new(0x8af1b726df15e13c, 0x545f7d79ead8fa19, 0, 0),
    TanDint::new(0x8b9a6b1ef6da4502, 0x21a6675f51580bc4, 0, 0),
    TanDint::new(0x8c42c8f9d2372644, 0x101a5adbcb9ffb43, 0, 0),
    TanDint::new(0x8cead04f95cdbf66, 0x4d49cbaf15aecd80, 0, 0),
    TanDint::new(0x8d9280b89b9df49b, 0xde2d43c6b67a7cbe, 0, 0),
    TanDint::new(0x8e39d9cd73464364, 0xbba4cfecbff54867, 0, 0),
    TanDint::new(0x8ee0db26e24390f8, 0xaf0e2345f3bd24b4, 0, 0),
    TanDint::new(0x8f87845de430d777, 0x9311a82459aa0f72, 0, 0),
    TanDint::new(0x902dd50bab06b1b7, 0xb144016c7a30b39a, 0, 0),
    TanDint::new(0x90d3ccc99f5ac58b, 0x9d1072e09b72292, 0, 0),
    TanDint::new(0x91796b31609f0c54, 0x6714fe6925b78cc4, 0, 0),
    TanDint::new(0x921eafdcc560f9c5, 0x33d0a284a8c954ad, 0, 0),
    TanDint::new(0x92c39a65db88809d, 0x1f8481e704e4a767, 0, 0),
    TanDint::new(0x93682a66e896f544, 0xb17821911e71c16e, 0, 0),
    TanDint::new(0x940c5f7a69e5ce1c, 0x1489a97671a42, 0, 0),
    TanDint::new(0x94b0393b14e54156, 0xd6c7af02d5c16fd9, 0, 0),
    TanDint::new(0x9553b743d75ac03f, 0xac0106650f4ef023, 0, 0),
    TanDint::new(0x95f6d92fd79f4fba, 0xd9f8e1a446e973b9, 0, 0),
    TanDint::new(0x96999e9a74ddbde3, 0xa7a7556c3b33abc1, 0, 0),
    TanDint::new(0x973c071f4750b49c, 0xc0a03934f0cce19b, 0, 0),
    TanDint::new(0x97de125a2080a8ed, 0xd243aa0843a2c144, 0, 0),
    TanDint::new(0x987fbfe70b81a708, 0x19cec845ac87a5c6, 0, 0),
    TanDint::new(0x99210f624d30facb, 0xc4b992a37fb9b9bd, 0, 0),
    TanDint::new(0x99c200686472b4a8, 0x1ab42d43235757b6, 0, 0),
    TanDint::new(0x9a6292960a6f0ab0, 0x7e92c655656e6b85, 0, 0),
    TanDint::new(0x9b02c58832cf95c0, 0x698b94f50326a043, 0, 0),
    TanDint::new(0x9ba298dc0bfc6a88, 0x9a5614e8ffbeac6f, 0, 0),
    TanDint::new(0x9c420c2eff590e5f, 0xc7fd954194e6d8aa, 0, 0),
    TanDint::new(0x9ce11f1eb18147b1, 0x3e93627de8fd5779, 0, 0),
    TanDint::new(0x9d7fd1490285c9e3, 0xe25e39549638ae68, 0, 0),
    TanDint::new(0x9e1e224c0e28bc94, 0x2cad377d5c9c35d8, 0, 0),
    TanDint::new(0x9ebc11c62c1a1dfb, 0xcc141e10c6460c8b, 0, 0),
    TanDint::new(0x9f599f55f0340061, 0xa88d5f46834bbf8d, 0, 0),
    TanDint::new(0x9ff6ca9a2ab6a26d, 0x22cc118a0c118aa0, 0, 0),
    TanDint::new(0xa0939331e8846237, 0x7cec6df5bea167cf, 0, 0),
    TanDint::new(0xa12ff8bc735d8af6, 0x71acea2819360c35, 0, 0),
    TanDint::new(0xa1cbfad9521bfd1b, 0x166c36e7bb3c402f, 0, 0),
    TanDint::new(0xa267992848eeb0c0, 0x3b5167ee359a234e, 0, 0),
    TanDint::new(0xa302d34959951243, 0x9443372e20d4377c, 0, 0),
    TanDint::new(0xa39da8dcc39a38e5, 0xca9a8a720d4c69c, 0, 0),
    TanDint::new(0xa4381983048ff747, 0xbf623cf5301a2dde, 0, 0),
    TanDint::new(0xa4d224dcd849c5b0, 0x23d251cc8d7975cc, 0, 0),
    TanDint::new(0xa56bca8b391785db, 0x189d39ffe11aaa2b, 0, 0),
    TanDint::new(0xa6050a2f60002049, 0x8c33ebf3aa8501fb, 0, 0),
    TanDint::new(0xa69de36ac4fbfadc, 0x9b3ad6e4022183d9, 0, 0),
    TanDint::new(0xa73655df1f2f489e, 0x149f6e75993468a3, 0, 0),
    TanDint::new(0xa7ce612e65243291, 0x6b2a39f856a69781, 0, 0),
    TanDint::new(0xa86604facd04d969, 0x3463a2c2e6e9cc55, 0, 0),
    TanDint::new(0xa8fd40e6ccd52ffd, 0x6cc14c4f53e2e82d, 0, 0),
    TanDint::new(0xa99414951aacae5e, 0xd147625fda929af8, 0, 0),
    TanDint::new(0xaa2a7fa8acefdd63, 0xb714ee81b53b4b9d, 0, 0),
    TanDint::new(0xaac081c4ba89ba8a, 0xe1b3dfc4dbda9bfd, 0, 0),
    TanDint::new(0xab561a8cbb24f410, 0xf17cee69b0d2ecde, 0, 0),
    TanDint::new(0xabeb49a46764fd15, 0x1becda8089c1a94c, 0, 0),
    TanDint::new(0xac800eafb91ef9a9, 0xf86ba0dde982fb59, 0, 0),
    TanDint::new(0xad146952eb9282af, 0x44bf16268608db96, 0, 0),
    TanDint::new(0xada859327ba24151, 0x9d30d4cfeb04f1fb, 0, 0),
    TanDint::new(0xae3bddf3280c620d, 0x3d53817865422565, 0, 0),
    TanDint::new(0xaecef739f1a2df10, 0xf74d099042e8f326, 0, 0),
    TanDint::new(0xaf61a4ac1b83a1de, 0xa89a9b8f726b95bf, 0, 0),
    TanDint::new(0xaff3e5ef2b507c06, 0x8c679e67fc462d51, 0, 0),
    TanDint::new(0xb085baa8e966f6da, 0xe4cad00d5c94bcd2, 0, 0),
    TanDint::new(0xb117227f6117f9f9, 0x8d8be132d576e614, 0, 0),
    TanDint::new(0xb1a81d18e0df4889, 0x24784f32c3e3e5bd, 0, 0),
    TanDint::new(0xb238aa1bfa9ad507, 0x8cc7d4bd05ffd5ae, 0, 0),
    TanDint::new(0xb2c8c92f83c1eb87, 0xac9f7ebbc469ef59, 0, 0),
    TanDint::new(0xb35879fa959c323c, 0x5d6635109164f740, 0, 0),
    TanDint::new(0xb3e7bc248d78802e, 0xa156468ef6c18c60, 0, 0),
    TanDint::new(0xb4768f550ce389fd, 0x4a85350f69018c55, 0, 0),
];
const TAN_C: [TanDint; 256] = [
    TanDint::new(0x8000000000000000, 0x0, 1, 0),
    TanDint::new(0xffffb10b10e80e95, 0x3031437d7eccb9df, 0, 0),
    TanDint::new(0xfffec42c7454926b, 0x38e310779edfec68, 0, 0),
    TanDint::new(0xfffd3964bc6275ba, 0x69fff9ae0dedb047, 0, 0),
    TanDint::new(0xfffb10b4dc96dabb, 0xb47903f7a19f8ee2, 0, 0),
    TanDint::new(0xfff84a1e29de8571, 0x8cc193c5d508e13f, 0, 0),
    TanDint::new(0xfff4e5a25a8d095b, 0x43366df666fd54ff, 0, 0),
    TanDint::new(0xfff0e343865bbb13, 0x5428ed0647c9e5d1, 0, 0),
    TanDint::new(0xffec4304266865d9, 0x5657552366961732, 0, 0),
    TanDint::new(0xffe704e71533c508, 0x53aa9423bb0adc21, 0, 0),
    TanDint::new(0xffe128ef8e9fc17a, 0x7d209f32d42d864e, 0, 0),
    TanDint::new(0xffdaaf212fed72db, 0x4fd8f038449ec436, 0, 0),
    TanDint::new(0xffd3977ff7bae4e9, 0x664649b4d541b9c5, 0, 0),
    TanDint::new(0xffcbe2104600a0a9, 0x5595ca3f421ae09c, 0, 0),
    TanDint::new(0xffc38ed6dc0ef98b, 0x1c676208aa3be545, 0, 0),
    TanDint::new(0xffba9dd8dc8b1e83, 0xccfed60a91097c48, 0, 0),
    TanDint::new(0xffb10f1bcb6bef1d, 0x421e8edaaf59453e, 0, 0),
    TanDint::new(0xffa6e2a58df6947d, 0xd2c665c2da3e7844, 0, 0),
    TanDint::new(0xff9c187c6abade6a, 0x1e1862cca089938b, 0, 0),
    TanDint::new(0xff90b0a7098f6443, 0x2dabd3195a05710f, 0, 0),
    TanDint::new(0xff84ab2c738d6a03, 0x519c314973ccae6b, 0, 0),
    TanDint::new(0xff780814130c893c, 0x3ea4f30adda3016f, 0, 0),
    TanDint::new(0xff6ac765b39e1e19, 0x1b9d5851979f28fb, 0, 0),
    TanDint::new(0xff5ce92982087867, 0x50a7bb6a6ee3b0f1, 0, 0),
    TanDint::new(0xff4e6d680c41d0a9, 0xf668633f1ab858a, 0, 0),
    TanDint::new(0xff3f542a416b0134, 0xb085c1828f69296a, 0, 0),
    TanDint::new(0xff2f9d7971ca0364, 0x27e31939e2eec09c, 0, 0),
    TanDint::new(0xff1f495f4ec430d7, 0xf5971326a3540ea9, 0, 0),
    TanDint::new(0xff0e57e5ead848d1, 0x1f1901544271c3f8, 0, 0),
    TanDint::new(0xfefcc917b99839a5, 0xe0abd3a9b64df725, 0, 0),
    TanDint::new(0xfeea9cff8fa2ae54, 0xec34413e87ef2740, 0, 0),
    TanDint::new(0xfed7d3a8a29c603b, 0x2f88b949a72ff96c, 0, 0),
    TanDint::new(0xfec46d1e89292cf0, 0x41390efdc726e9ef, 0, 0),
    TanDint::new(0xfeb0696d3ae4f04d, 0xb7b6cc53c3abc817, 0, 0),
    TanDint::new(0xfe9bc8a1105c22a5, 0xd3af6ee4f2101c20, 0, 0),
    TanDint::new(0xfe868ac6c3043b2e, 0xb4f70c910505e10, 0, 0),
    TanDint::new(0xfe70afeb6d33d6a2, 0x2907cf2b3f6feac2, 0, 0),
    TanDint::new(0xfe5a381c8a1aa224, 0xd54faa364b7da8f6, 0, 0),
    TanDint::new(0xfe432367f5b90a62, 0x87b8875373a818a4, 0, 0),
    TanDint::new(0xfe2b71dbecd7aefc, 0x8598c2c429caf7, 0, 0),
    TanDint::new(0xfe1323870cfe9a3d, 0x90cd1d959db674ef, 0, 0),
    TanDint::new(0xfdfa3878546c3d28, 0x9bfe5c51e91cbdcd, 0, 0),
    TanDint::new(0xfde0b0bf220c2fd4, 0xe276d247626a23fd, 0, 0),
    TanDint::new(0xfdc68c6b356db62f, 0x499ddb331d19539d, 0, 0),
    TanDint::new(0xfdabcb8caeba091b, 0xfac7397cc07a6470, 0, 0),
    TanDint::new(0xfd906e340eaa6401, 0xd6e270740a186977, 0, 0),
    TanDint::new(0xfd747472367dd6c5, 0x61beb8cd2696fc78, 0, 0),
    TanDint::new(0xfd57de5867eedc39, 0x6c696582f346fd91, 0, 0),
    TanDint::new(0xfd3aabf84528b50b, 0xeae6bd951c1dabbe, 0, 0),
    TanDint::new(0xfd1cdd63d0bc8735, 0x863b87258f11ad7e, 0, 0),
    TanDint::new(0xfcfe72ad6d9641f2, 0xa06fab9f9d106709, 0, 0),
    TanDint::new(0xfcdf6be7def1464c, 0xa4e064308f4999f4, 0, 0),
    TanDint::new(0xfcbfc926484cd43a, 0xa3e22b4d38917e73, 0, 0),
    TanDint::new(0xfc9f8a7c2d603c60, 0x5d582cac7cb4391c, 0, 0),
    TanDint::new(0xfc7eaffd720ed673, 0x2880268f2e62955, 0, 0),
    TanDint::new(0xfc5d39be5a5bbc4b, 0x1c0d254b6c8da4bd, 0, 0),
    TanDint::new(0xfc3b27d38a5d49ab, 0x256778ffcb5c1769, 0, 0),
    TanDint::new(0xfc187a52063060c2, 0x9433b49289417ea2, 0, 0),
    TanDint::new(0xfbf5314f31eb7375, 0x25aafd7fdba12c5f, 0, 0),
    TanDint::new(0xfbd14ce0d191516e, 0x7190c94899dff1b8, 0, 0),
    TanDint::new(0xfbaccd1d0903bb09, 0xe63ae8632b84473c, 0, 0),
    TanDint::new(0xfb87b21a5bf5b917, 0x75df66f0ec3dd459, 0, 0),
    TanDint::new(0xfb61fbefadddb985, 0x61ce9d5ef5a81487, 0, 0),
    TanDint::new(0xfb3baab441e770f7, 0xb4b54683879c9c17, 0, 0),
    TanDint::new(0xfb14be7fbae58156, 0x2172a361fd2a722f, 0, 0),
    TanDint::new(0xfaed376a1b42e559, 0x2079880c450348ac, 0, 0),
    TanDint::new(0xfac5158bc4f4211f, 0x4a188aa367f90ab1, 0, 0),
    TanDint::new(0xfa9c58fd796837d4, 0x10655ecd5cc771d8, 0, 0),
    TanDint::new(0xfa7301d859796671, 0x1fe196a53fb5b237, 0, 0),
    TanDint::new(0xfa491035e55da3a3, 0xd24377c77a591e24, 0, 0),
    TanDint::new(0xfa1e842ffc96e4e0, 0x431c393c7f62da65, 0, 0),
    TanDint::new(0xf9f35de0dde328ab, 0xba5dbf4510eddc8f, 0, 0),
    TanDint::new(0xf9c79d63272c4628, 0x4504ae08d19b2980, 0, 0),
    TanDint::new(0xf99b42d1d57781eb, 0x78685d850f80ecdc, 0, 0),
    TanDint::new(0xf96e4e4844d4e82a, 0x80e8c17bf80e8f02, 0, 0),
    TanDint::new(0xf940bfe2304e6c45, 0xc0e2a1352ed7f292, 0, 0),
    TanDint::new(0xf91297bbb1d6cdbe, 0x68fc6e4d6a920bd2, 0, 0),
    TanDint::new(0xf8e3d5f1423842a0, 0x9701914c7f8fbcd7, 0, 0),
    TanDint::new(0xf8b47a9fb902e76c, 0xac9f07f54ff5bc14, 0, 0),
    TanDint::new(0xf88485e44c7af48a, 0xb36a9dfaadafc1e1, 0, 0),
    TanDint::new(0xf853f7dc9186b952, 0xc7adc6b4988891bb, 0, 0),
    TanDint::new(0xf822d0a67b9c5cb5, 0xa776175bd284fe05, 0, 0),
    TanDint::new(0xf7f110605caf6390, 0xa76f7efc19aed41c, 0, 0),
    TanDint::new(0xf7beb728e51dfcb8, 0x730785813f78aa1e, 0, 0),
    TanDint::new(0xf78bc51f239e12c6, 0x214cffcee9dd33ca, 0, 0),
    TanDint::new(0xf7583a62852a23b2, 0x4becad887680c197, 0, 0),
    TanDint::new(0xf7241712d4edde49, 0xf99107e50d631330, 0, 0),
    TanDint::new(0xf6ef5b503c328589, 0x50ca117eb18beed7, 0, 0),
    TanDint::new(0xf6ba073b424b19e8, 0x2c791f59cc1ffc23, 0, 0),
    TanDint::new(0xf6841af4cc8048a4, 0xce8c455197cdf8a7, 0, 0),
    TanDint::new(0xf64d969e1dfc2119, 0x119d358de0493956, 0, 0),
    TanDint::new(0xf6167a58d7b59026, 0x9dc7e5954c5a8f24, 0, 0),
    TanDint::new(0xf5dec646f85ba1c6, 0xc8c615e72768d6b5, 0, 0),
    TanDint::new(0xf5a67a8adc4088ca, 0xed0dd4bf62edd13f, 0, 0),
    TanDint::new(0xf56d97473d446cda, 0x275a2bbb2bab6c8a, 0, 0),
    TanDint::new(0xf5341c9f32bffeb9, 0x8da64484aaa0febc, 0, 0),
    TanDint::new(0xf4fa0ab6316ed2ec, 0x163c5c7f03b718c5, 0, 0),
    TanDint::new(0xf4bf61b00b5982b7, 0x890ac4aafa6a37bf, 0, 0),
    TanDint::new(0xf48421b0efbf939b, 0xf8f9d3b87d11fd52, 0, 0),
    TanDint::new(0xf4484add6b01254b, 0x667e06866c07c369, 0, 0),
    TanDint::new(0xf40bdd5a6688662f, 0x5019794a1f5896e5, 0, 0),
    TanDint::new(0xf3ced94d28b2ce8a, 0x18ef535a7ffa7a3d, 0, 0),
    TanDint::new(0xf3913edb54ba2242, 0x50f29b4b49f31c37, 0, 0),
    TanDint::new(0xf3530e2aea9d3966, 0xd981acdcf6bc3e4, 0, 0),
    TanDint::new(0xf314476247088f74, 0xa5486bdc455d56a2, 0, 0),
    TanDint::new(0xf2d4eaa8233e997d, 0x431be53f92ece9e6, 0, 0),
    TanDint::new(0xf294f82394ffe320, 0xebadcdbf915e8f6c, 0, 0),
    TanDint::new(0xf2546ffc0e72f286, 0xaf0eed81e8c51e55, 0, 0),
    TanDint::new(0xf21352595e0bf350, 0xe7112e89103cc0c7, 0, 0),
    TanDint::new(0xf1d19f63ae7428a2, 0x844e6a35ddc2b713, 0, 0),
    TanDint::new(0xf18f574386712643, 0x8f6bac72988088b0, 0, 0),
    TanDint::new(0xf14c7a21c8cbd0f4, 0x2730081c758fb42b, 0, 0),
    TanDint::new(0xf1090827b43725fd, 0x67127db35b287316, 0, 0),
    TanDint::new(0xf0c5017ee336ca0f, 0xc4e557b119ef3185, 0, 0),
    TanDint::new(0xf08066514c055f7e, 0x973ea9903ed5125f, 0, 0),
    TanDint::new(0xf03b36c9407aa3e8, 0x992d39ec5c561d28, 0, 0),
    TanDint::new(0xeff573116df1555d, 0x62aef7b55319d1d4, 0, 0),
    TanDint::new(0xefaf1b54dd2cdf0f, 0xf03a18a5e16ab641, 0, 0),
    TanDint::new(0xef682fbef23ecda6, 0x767c0e8ad33bc085, 0, 0),
    TanDint::new(0xef20b07b6c6c0b37, 0xe2398bf0eeb28cde, 0, 0),
    TanDint::new(0xeed89db66611e307, 0x86f8c20fb664b01b, 0, 0),
    TanDint::new(0xee8ff79c548acd0f, 0xa1d2c3d018a9279f, 0, 0),
    TanDint::new(0xee46be5a0813016b, 0x7872773830d368be, 0, 0),
    TanDint::new(0xedfcf21cabacd3b1, 0xfee6a1eebfa13b4a, 0, 0),
    TanDint::new(0xedb29311c504d652, 0x11815196b9fbf5df, 0, 0),
    TanDint::new(0xed67a1673455c601, 0x7289102076a125e5, 0, 0),
    TanDint::new(0xed1c1d4b344c3d4f, 0xddffe98c4f8aa031, 0, 0),
    TanDint::new(0xecd006ec59ea306f, 0xa8392eb238578ab0, 0, 0),
    TanDint::new(0xec835e79946a3145, 0x7e610231ac1d6181, 0, 0),
    TanDint::new(0xec3624222d227bd1, 0x278047ae3dd0889, 0, 0),
    TanDint::new(0xebe85815c767cb00, 0x1e99ccb9adc62ca6, 0, 0),
    TanDint::new(0xeb99fa84606ff5ff, 0xdae311e656e0661, 0, 0),
    TanDint::new(0xeb4b0b9e4f345617, 0x39e39c6c2ab3655d, 0, 0),
    TanDint::new(0xeafb8b944453f52f, 0x3383bbb5156bf1d7, 0, 0),
    TanDint::new(0xeaab7a9749f584fe, 0x24db98ad3a0647a1, 0, 0),
    TanDint::new(0xea5ad8d8c3a91f05, 0x4a0ca5ea449b1c83, 0, 0),
    TanDint::new(0xea09a68a6e49cd62, 0x15ad45b4a1b5e823, 0, 0),
    TanDint::new(0xe9b7e3de5fdedc8b, 0xcd24d4bd1056c826, 0, 0),
    TanDint::new(0xe9659107077cf60f, 0x89a92b199adfbafa, 0, 0),
    TanDint::new(0xe912ae372d27045d, 0xacb1c26a06e5ae02, 0, 0),
    TanDint::new(0xe8bf3ba1f1aedfbb, 0xf8972affb3d98e1f, 0, 0),
    TanDint::new(0xe86b397ace95c46f, 0x9fec1e78c4376186, 0, 0),
    TanDint::new(0xe816a7f595ec9232, 0xbfe8378abfb87b6f, 0, 0),
    TanDint::new(0xe7c187467233d508, 0xdbfb0fe56c6f80fe, 0, 0),
    TanDint::new(0xe76bd7a1e63b9786, 0x125129529d48a92f, 0, 0),
    TanDint::new(0xe715993ccd02fe9c, 0xe2ba81b9ce96e02e, 0, 0),
    TanDint::new(0xe6becc4c5997af06, 0x82fcedb4c6434d76, 0, 0),
    TanDint::new(0xe667710616f4fc59, 0xdd2a3e32c3859960, 0, 0),
    TanDint::new(0xe60f879fe7e2e1e5, 0x7613b68f6ab03130, 0, 0),
    TanDint::new(0xe5b7105006d4c560, 0x9b695cd67c93bd79, 0, 0),
    TanDint::new(0xe55e0b4d05c80388, 0x5a7c210a3a15e7ea, 0, 0),
    TanDint::new(0xe50478cdce2246bc, 0xe1f5a58c80292554, 0, 0),
    TanDint::new(0xe4aa5909a08fa7b4, 0x122785ae67f5515d, 0, 0),
    TanDint::new(0xe44fac3814e09856, 0x20d63b5b9e3cd6ac, 0, 0),
    TanDint::new(0xe3f4729119e798d9, 0x56992551ae074e99, 0, 0),
    TanDint::new(0xe398ac4cf556b732, 0xd1197dc12c63176, 0, 0),
    TanDint::new(0xe33c59a4439cd8ec, 0x36563e2ffad8351a, 0, 0),
    TanDint::new(0xe2df7acff7c2cf83, 0xd6fe4dd22e60a4a2, 0, 0),
    TanDint::new(0xe28210095b483751, 0xfd39138aa2d508ed, 0, 0),
    TanDint::new(0xe224198a0e002123, 0xe0521df01a1be6f5, 0, 0),
    TanDint::new(0xe1c5978c05ed8691, 0xf4e8a8372f8c5810, 0, 0),
    TanDint::new(0xe1668a498f1f892c, 0xe2f9d4600f4d0325, 0, 0),
    TanDint::new(0xe106f1fd4b8d7c96, 0x6ba8a9d9ba877899, 0, 0),
    TanDint::new(0xe0a6cee232f2bb9c, 0x6d6c98fe79817946, 0, 0),
    TanDint::new(0xe046213392aa486c, 0x55ff6038a5197367, 0, 0),
    TanDint::new(0xdfe4e92d0d8a37f5, 0x720588ff6547d884, 0, 0),
    TanDint::new(0xdf83270a9bbee890, 0xab01350f013d78dd, 0, 0),
    TanDint::new(0xdf20db088aa60404, 0x64a58b2f103485dd, 0, 0),
    TanDint::new(0xdebe05637ca94cfb, 0x4b19aa71fec3ae6d, 0, 0),
    TanDint::new(0xde5aa65869193805, 0x4248f15548f69ca, 0, 0),
    TanDint::new(0xddf6be249c075037, 0xd597b10a01676659, 0, 0),
    TanDint::new(0xdd924d05b620678a, 0x739c45b982193b5e, 0, 0),
    TanDint::new(0xdd2d5339ac8692fd, 0x49c6e0ea76cbcaac, 0, 0),
    TanDint::new(0xdcc7d0fec8aaf2aa, 0xb2069fd0b482b4e8, 0, 0),
    TanDint::new(0xdc61c693a82745d5, 0xaca8017e375b64e5, 0, 0),
    TanDint::new(0xdbfb34373c974b0e, 0xccb7fd40d543f4a1, 0, 0),
    TanDint::new(0xdb941a28cb71ec87, 0x2c19b63253da43fc, 0, 0),
    TanDint::new(0xdb2c78a7ede238a9, 0x5a98479cbef2ecbc, 0, 0),
    TanDint::new(0xdac44ff490a02710, 0x5b267c1bcff0ab62, 0, 0),
    TanDint::new(0xda5ba04ef3c929f4, 0xe257bde73d83dc1a, 0, 0),
    TanDint::new(0xd9f269f7aab88c29, 0x28e81dcb6dab91ac, 0, 0),
    TanDint::new(0xd988ad2f9bdf9bbb, 0xc4e4dc69fc2fff6f, 0, 0),
    TanDint::new(0xd91e6a38009da15a, 0x1bb35ad6d2e74b67, 0, 0),
    TanDint::new(0xd8b3a1526517a48b, 0x1ed1a8ff78f1b632, 0, 0),
    TanDint::new(0xd84852c0a80ffcdb, 0x24b9fe00663574a4, 0, 0),
    TanDint::new(0xd7dc7ec4fabdb011, 0xced12d2899b803db, 0, 0),
    TanDint::new(0xd77025a1e0a39d8b, 0xcb78e80e67ba1b8, 0, 0),
    TanDint::new(0xd703479a2f6776cc, 0x6cb3bfd65b38562b, 0, 0),
    TanDint::new(0xd695e4f10ea88570, 0x83f082b570611d7, 0, 0),
    TanDint::new(0xd627fde9f7d63e7e, 0x7afbefc05e9f7d99, 0, 0),
    TanDint::new(0xd5b992c8b606a351, 0x7190b755535d4f18, 0, 0),
    TanDint::new(0xd54aa3d165cc7018, 0x7d00ae97abaa4096, 0, 0),
    TanDint::new(0xd4db3148750d1819, 0xf630e8b6dac83e69, 0, 0),
    TanDint::new(0xd46b3b72a2d68fc9, 0xdc4663a3168698d2, 0, 0),
    TanDint::new(0xd3fac294ff34e4d0, 0xb77d4f6bd0ee8591, 0, 0),
    TanDint::new(0xd389c6f4eb07a41c, 0xa8faac741a6394dc, 0, 0),
    TanDint::new(0xd31848d817d70e16, 0xeeeaddb72f00e0dd, 0, 0),
    TanDint::new(0xd2a6488487a91918, 0x4300fd1c1ce507e5, 0, 0),
    TanDint::new(0xd233c6408cd64236, 0x981ba7e42537275f, 0, 0),
    TanDint::new(0xd1c0c252c9de2c86, 0xda7485a5aeffeb4c, 0, 0),
    TanDint::new(0xd14d3d02313c0eed, 0x744fea20e8abef92, 0, 0),
    TanDint::new(0xd0d93696053af098, 0x77a18eb13d2ecde5, 0, 0),
    TanDint::new(0xd064af55d7c9b43e, 0x6b8a685f6cb61c21, 0, 0),
    TanDint::new(0xcfefa7898a4ef23c, 0xdaf200dd81212d10, 0, 0),
    TanDint::new(0xcf7a1f794d7ca1b1, 0xdfcb60445c1bf973, 0, 0),
    TanDint::new(0xcf04176da12390ac, 0x4d27090f10c454e, 0, 0),
    TanDint::new(0xce8d8faf5406ab8b, 0xf5babff66def7892, 0, 0),
    TanDint::new(0xce16888783ae13b3, 0x93e391861a034684, 0, 0),
    TanDint::new(0xcd9f023f9c3a059e, 0x23af31db7179a4aa, 0, 0),
    TanDint::new(0xcd26fd2158358e7d, 0x649474e36b8db9d3, 0, 0),
    TanDint::new(0xccae7976c0691177, 0x83e907fbd7aaf0b0, 0, 0),
    TanDint::new(0xcc35778a2bac9ca1, 0xf839ce18e08bfb50, 0, 0),
    TanDint::new(0xcbbbf7a63eba0dd5, 0x70cbb7f3343451be, 0, 0),
    TanDint::new(0xcb41fa15ebff0777, 0x2293661be51140ab, 0, 0),
    TanDint::new(0xcac77f24736eb553, 0xd9944be1631846d8, 0, 0),
    TanDint::new(0xca4c871d625361a9, 0x5328edeb3e6784de, 0, 0),
    TanDint::new(0xc9d1124c931fda7a, 0x8335241be1693225, 0, 0),
    TanDint::new(0xc95520fe2d40a74b, 0x83b0e96e1249c2b0, 0, 0),
    TanDint::new(0xc8d8b37ea4ed0f62, 0xb562c00b34ee771, 0, 0),
    TanDint::new(0xc85bca1abaf7f0a7, 0x65862939b83382e0, 0, 0),
    TanDint::new(0xc7de651f7ca06749, 0x2b31bc86877fd2c, 0, 0),
    TanDint::new(0xc76084da43624634, 0xd5c149509e9059f1, 0, 0),
    TanDint::new(0xc6e22998b4c6608e, 0xcfe6c1b1a6b4e2a4, 0, 0),
    TanDint::new(0xc66353a8c232a43c, 0xe993503baf5afb41, 0, 0),
    TanDint::new(0xc5e40358a8ba05a7, 0x43da25d99267326b, 0, 0),
    TanDint::new(0xc56438f6f0ec3cca, 0xab4906075507e74, 0, 0),
    TanDint::new(0xc4e3f4d26ea553b6, 0xdd40950cf1ed92fa, 0, 0),
    TanDint::new(0xc463373a40dd06a3, 0x9dd768f30ca8e85c, 0, 0),
    TanDint::new(0xc3e2007dd175f5a4, 0xa87e78136665cdb2, 0, 0),
    TanDint::new(0xc36050ecd50ca830, 0x8ac9e1386e4cbabb, 0, 0),
    TanDint::new(0xc2de28d74ac6628b, 0x74c8f010d986a9e0, 0, 0),
    TanDint::new(0xc25b888d7c1fcd38, 0xb7041e9bc8c18b0d, 0, 0),
    TanDint::new(0xc1d8705ffcbb6e90, 0xbdf0715cb8b20bd7, 0, 0),
    TanDint::new(0xc154e09faa2ff69a, 0x17858573216e0a22, 0, 0),
    TanDint::new(0xc0d0d99dabd65d44, 0x2bda5328933c854a, 0, 0),
    TanDint::new(0xc04c5bab7297d322, 0x6dd06968e0ed1957, 0, 0),
    TanDint::new(0xbfc7671ab8bb84c6, 0xe4e62d86dd136e78, 0, 0),
    TanDint::new(0xbf41fc3d81b430db, 0xd46655d6b012455, 0, 0),
    TanDint::new(0xbebc1b6619ed9116, 0x2715ef03f8543355, 0, 0),
    TanDint::new(0xbe35c4e716999630, 0x29d7f7b67d43b177, 0, 0),
    TanDint::new(0xbdaef913557d76f0, 0xac85320f528d6d5d, 0, 0),
    TanDint::new(0xbd27b83dfcbe9279, 0x2ea36923d5d8e213, 0, 0),
    TanDint::new(0xbca002ba7aaf25ea, 0x4a48496734be336d, 0, 0),
    TanDint::new(0xbc17d8dc859ad583, 0x727c405ffc73af56, 0, 0),
    TanDint::new(0xbb8f3af81b93095c, 0xfce8d84068e825b6, 0, 0),
    TanDint::new(0xbb062961823b1ddc, 0x5120e35e1c1a250c, 0, 0),
    TanDint::new(0xba7ca46d46946802, 0x33201477347447d8, 0, 0),
    TanDint::new(0xb9f2ac703cca0db3, 0x39db32d014440024, 0, 0),
    TanDint::new(0xb96841bf7ffcb21a, 0x9de1e3b22b8bf4db, 0, 0),
    TanDint::new(0xb8dd64b0720df647, 0xa726f4f0828585c9, 0, 0),
    TanDint::new(0xb8521598bb6bce26, 0x1c041d1ea5fb3fdb, 0, 0),
    TanDint::new(0xb7c654ce4adba9f2, 0x2e7a35723f3ed035, 0, 0),
    TanDint::new(0xb73a22a755457448, 0x7f86f63bb23f496a, 0, 0),
    TanDint::new(0xb6ad7f7a557e64f2, 0xeb2d28ef943dc88c, 0, 0),
    TanDint::new(0xb6206b9e0c13a892, 0xea7c015f12b987f7, 0, 0),
    TanDint::new(0xb592e7697f14dd4a, 0x737dd2824b608d13, 0, 0),
];
const TAN_PS: [TanDint; 6] = [
    TanDint::new(0xc90fdaa22168c234, 0xc4c6628b80dc1cd1, 3, 0),
    TanDint::new(0xa55de7312df295f5, 0x5dc72f712aa57db4, 6, 1),
    TanDint::new(0xa335e33bad570e92, 0x3f33be0021aa54d2, 7, 0),
    TanDint::new(0x9969667315ec2d9d, 0xe59d6ab8509a2025, 7, 1),
    TanDint::new(0xa83c1a43bf1c6485, 0x7d5f8f76fa7d74ed, 6, 0),
    TanDint::new(0xf16ab2898eae62f9, 0xa7f0339113b8b3c5, 4, 1),
];
const TAN_PC: [TanDint; 6] = [
    TanDint::new(0x8000000000000000, 0x0, 1, 0),
    TanDint::new(0x9de9e64df22ef2d2, 0x56e26cd9808c1949, 5, 1),
    TanDint::new(0x81e0f840dad61d9a, 0x9980f00630cb655e, 7, 0),
    TanDint::new(0xaae9e3f1e5ffcfe2, 0xa508509534006249, 7, 1),
    TanDint::new(0xf0fa83448dd1e094, 0xe0603ce7044eeba, 6, 0),
    TanDint::new(0xd368f6f4207cfe49, 0xec63157807ebffa, 5, 1),
];
/// Tinv[i] = floor(2^127/(2^63+i*2^55+2^55-1))
const TAN_TINV: [u64; 256] = [
    0xff00ff00ff00ff02,
    0xfe03f80fe03f80ff,
    0xfd08e5500fd08e56,
    0xfc0fc0fc0fc0fc11,
    0xfb18856506ddaba7,
    0xfa232cf252138ac1,
    0xf92fb2211855a867,
    0xf83e0f83e0f83e11,
    0xf74e3fc22c700f76,
    0xf6603d980f6603db,
    0xf57403d5d00f5742,
    0xf4898d5f85bb3952,
    0xf3a0d52cba872338,
    0xf2b9d6480f2b9d66,
    0xf1d48bcee0d399fc,
    0xf0f0f0f0f0f0f0f2,
    0xf00f00f00f00f010,
    0xef2eb71fc4345239,
    0xee500ee500ee5010,
    0xed7303b5cc0ed731,
    0xec979118f3fc4da3,
    0xebbdb2a5c1619c8d,
    0xeae56403ab959010,
    0xea0ea0ea0ea0ea10,
    0xe939651fe2d8d35d,
    0xe865ac7b7603a198,
    0xe79372e225fe30da,
    0xe6c2b4481cd8568a,
    0xe5f36cb00e5f36cc,
    0xe525982af70c880f,
    0xe45932d7dc52100f,
    0xe38e38e38e38e38f,
    0xe2c4a6886a4c2e11,
    0xe1fc780e1fc780e3,
    0xe135a9c97500e137,
    0xe070381c0e070383,
    0xdfac1f74346c5760,
    0xdee95c4ca037ba58,
    0xde27eb2c41f3d9d2,
    0xdd67c8a60dd67c8b,
    0xdca8f158c7f91ab9,
    0xdbeb61eed19c5959,
    0xdb2f171df770291a,
    0xda740da740da740f,
    0xd9ba4256c0366e92,
    0xd901b2036406c80f,
    0xd84a598ec9151f44,
    0xd79435e50d79435f,
    0xd6df43fca482f00e,
    0xd62b80d62b80d62c,
    0xd578e97c3f5fe552,
    0xd4c77b03531dec0e,
    0xd4173289870ac52e,
    0xd3680d3680d3680e,
    0xd2ba083b445250ac,
    0xd20d20d20d20d20e,
    0xd161543e28e50275,
    0xd0b69fcbd2580d0c,
    0xd00d00d00d00d00e,
    0xcf6474a8819ec8ea,
    0xcebcf8bb5b4169cc,
    0xce168a7725080ce2,
    0xcd712752a886d243,
    0xccccccccccccccce,
    0xcc29786c7607f99f,
    0xcb8727c065c393e1,
    0xcae5d85f1bbd6c96,
    0xca4587e6b74f032a,
    0xc9a633fcd967300d,
    0xc907da4e871146ad,
    0xc86a78900c86a78a,
    0xc7ce0c7ce0c7ce0d,
    0xc73293d789b9f839,
    0xc6980c6980c6980d,
    0xc5fe740317f9d00d,
    0xc565c87b5f9d4d1c,
    0xc4ce07b00c4ce07c,
    0xc4372f855d824ca6,
    0xc3a13de60495c774,
    0xc30c30c30c30c30d,
    0xc2780613c0309e02,
    0xc1e4bbd595f6e948,
    0xc152500c152500c2,
    0xc0c0c0c0c0c0c0c1,
    0xc0300c0300c0300d,
    0xbfa02fe80bfa02ff,
    0xbf112a8ad278e8de,
    0xbe82fa0be82fa0bf,
    0xbdf59c91700bdf5a,
    0xbd69104707661aa3,
    0xbcdd535db1cc5b7c,
    0xbc52640bc52640bd,
    0xbbc8408cd63069a1,
    0xbb3ee721a54d880c,
    0xbab656100bab6562,
    0xba2e8ba2e8ba2e8c,
    0xb9a7862a0ff46588,
    0xb92143fa36f5e02f,
    0xb89bc36ce3e0453b,
    0xb81702e05c0b8171,
    0xb79300b79300b794,
    0xb70fbb5a19be3659,
    0xb68d31340e4307d9,
    0xb60b60b60b60b60c,
    0xb58a485518d1e7e4,
    0xb509e68a9b948220,
    0xb48a39d44685fe97,
    0xb40b40b40b40b40c,
    0xb38cf9b00b38cf9b,
    0xb30f63528917c80c,
    0xb2927c29da5519d0,
    0xb21642c8590b2165,
    0xb19ab5c45606f00c,
    0xb11fd3b80b11fd3c,
    0xb0a59b418d749d54,
    0xb02c0b02c0b02c0b,
    0xafb321a1496fdf0f,
    0xaf3addc680af3ade,
    0xaec33e1f671529a5,
    0xae4c415c9882b931,
    0xadd5e6323fd48a87,
    0xad602b580ad602b6,
    0xaceb0f891e6551bc,
    0xac7691840ac76919,
    0xac02b00ac02b00ac,
    0xab8f69e28359cd12,
    0xab1cbdd3e2970f60,
    0xaaaaaaaaaaaaaaab,
    0xaa392f35dc17f00b,
    0xa9c84a47a07f5638,
    0xa957fab5402a55ff,
    0xa8e83f5717c0a8e9,
    0xa87917088e262b70,
    0xa80a80a80a80a80b,
    0xa79c7b16ea64d422,
    0xa72f05397829cbc2,
    0xa6c21df6e1625c80,
    0xa655c4392d7b73a8,
    0xa5e9f6ed347f0721,
    0xa57eb50295fad40b,
    0xa513fd6bb00a5140,
    0xa4a9cf1d96833751,
    0xa44029100a440291,
    0xa3d70a3d70a3d70b,
    0xa36e71a2cb033129,
    0xa3065e3fae7cd0e0,
    0xa29ecf163bb6500a,
    0xa237c32b16cfd772,
    0xa1d139855f7268ee,
    0xa16b312ea8fc377d,
    0xa105a932f2ca891f,
    0xa0a0a0a0a0a0a0a1,
    0xa03c1688732b3032,
    0x9fd809fd809fd80a,
    0x9f747a152d7836d0,
    0x9f1165e7254813e2,
    0x9eaecc8d53ae2ddf,
    0x9e4cad23dd5f3a20,
    0x9deb06c9194aa416,
    0x9d89d89d89d89d8a,
    0x9d2921c3d6411308,
    0x9cc8e160c3fb19b9,
    0x9c69169b30446dfa,
    0x9c09c09c09c09c0a,
    0x9baade8e4a2f6e10,
    0x9b4c6f9ef03a3caa,
    0x9aee72fcf957c10f,
    0x9a90e7d95bc609a9,
    0x9a33cd67009a33ce,
    0x99d722dabde58f06,
    0x997ae76b50efd00a,
    0x991f1a515885fb37,
    0x98c3bac74f5db00a,
    0x9868c809868c8099,
    0x980e4156201301c8,
    0x97b425ed097b425f,
    0x975a750ff68a58af,
    0x97012e025c04b80a,
    0x96a850096a850097,
    0x964fda6c0964fda7,
    0x95f7cc72d1b887e9,
    0x95a02568095a0257,
    0x9548e4979e0829fd,
    0x94f2094f2094f209,
    0x949b92ddc02526e5,
    0x9445809445809446,
    0x93efd1c50e726b7c,
    0x939a85c40939a85c,
    0x93459be6b009345a,
    0x92f113840497889c,
    0x929cebf48bbd90e5,
    0x9249249249249249,
    0x91f5bcb8bb02d9cd,
    0x91a2b3c4d5e6f809,
    0x9150091500915009,
    0x90fdbc090fdbc091,
    0x90abcc0242af3009,
    0x905a38633e06c43b,
    0x9009009009009009,
    0x8fb823ee08fb823f,
    0x8f67a1e3fdc26179,
    0x8f1779d9fdc3a219,
    0x8ec7ab397255e41d,
    0x8e78356d1408e783,
    0x8e2917e0e702c6ce,
    0x8dda520237694809,
    0x8d8be33f95d71590,
    0x8d3dcb08d3dcb08d,
    0x8cf008cf008cf009,
    0x8ca29c046514e023,
    0x8c55841c815ed5ca,
    0x8c08c08c08c08c09,
    0x8bbc50c8deb420c0,
    0x8b70344a139bc75b,
    0x8b246a87e19008b2,
    0x8ad8f2fba9386823,
    0x8a8dcd1feeae465c,
    0x8a42f8705669db46,
    0x89f87469a23920e0,
    0x89ae4089ae4089ae,
    0x89645c4f6e055dec,
    0x891ac73ae9819b50,
    0x88d180cd3a4133d7,
    0x8888888888888889,
    0x883fddf00883fddf,
    0x87f78087f78087f8,
    0x87af6fd5992d0d40,
    0x8767ab5f34e47ef1,
    0x872032ac13008720,
    0x86d905447a34acc6,
    0x869222b1acf1ce96,
    0x864b8a7de6d1d608,
    0x86053c345a0b8473,
    0x85bf37612cee3c9b,
    0x85797b917765ab89,
    0x8534085340853408,
    0x84eedd357c1b0085,
    0x84a9f9c8084a9f9d,
    0x84655d9bab2f1008,
    0x8421084210842108,
    0x83dcf94dc7570ce1,
    0x839930523fbe3368,
    0x8355ace3c897db10,
    0x83126e978d4fdf3b,
    0x82cf750393ac3319,
    0x828cbfbeb9a020a3,
    0x824a4e60b3262bc5,
    0x8208208208208208,
    0x81c635bc123fdf8e,
    0x81848da8faf0d277,
    0x814327e3b94f462f,
    0x8102040810204081,
    0x80c121b28bd1ba98,
    0x8080808080808081,
    0x8040201008040201,
    0x8000000000000000,
];
const TAN_T: [u64; 20] = [
    0x28be60db9391054a,
    0x7f09d5f47d4d3770,
    0x36d8a5664f10e410,
    0x7f9458eaf7aef158,
    0x6dc91b8e909374b8,
    0x1924bba82746487,
    0x3f877ac72c4a69cf,
    0xba208d7d4baed121,
    0x3a671c09ad17df90,
    0x4e64758e60d4ce7d,
    0x272117e2ef7e4a0e,
    0xc7fe25fff7816603,
    0xfbcbc462d6829b47,
    0xdb4d9fb3c9f2c26d,
    0xd3d18fd9a797fa8b,
    0x5d49eeb1faf97c5e,
    0xcf41ce7de294a4ba,
    0x9afed7ec47e35742,
    0x1580cc11bf1edaea,
    0xfc33ef0826bd0d87,
];
const TAN_PSFAST: [f64; 5] = [
    hf!("0x1.921fb54442d18p+2"),
    hf!("0x1.1a62645446203p-52"),
    hf!("-0x1.4abbce625be53p5"),
    hf!("0x1.466bc678d8d63p6"),
    hf!("-0x1.331554ca19669p6"),
];
const TAN_PCFAST: [f64; 5] = [
    hf!("0x1p+0"),
    hf!("-0x1.923015cp-77"),
    hf!("-0x1.3bd3cc9be45dep4"),
    hf!("0x1.03c1f080ad892p6"),
    hf!("-0x1.55a5c590f9e6ap6"),
];
const TAN_SC: [[f64; 3]; 256] = [
    [hf!("0x0p+0"), hf!("0x0p+0"), hf!("0x1p+0")],
    [hf!("-0x1.c0f6cp-35"), hf!("0x1.921f892b900fep-9"), hf!("0x1.ffff621623fap-1")],
    [hf!("-0x1.9c7935ep-35"), hf!("0x1.921f0ea27ce01p-8"), hf!("0x1.fffd8858eca2ep-1")],
    [hf!("-0x1.d14d1acp-34"), hf!("0x1.2d96af779b0bbp-7"), hf!("0x1.fffa72c986392p-1")],
    [hf!("-0x1.dba8f6a8p-33"), hf!("0x1.921d1ce2d0a1cp-7"), hf!("0x1.fff62169dddaap-1")],
    [hf!("0x1.a6b7cdfp-32"), hf!("0x1.f6a29bdb7377p-7"), hf!("0x1.fff0943c02419p-1")],
    [hf!("0x1.b49618dp-33"), hf!("0x1.2d936d1506f3dp-6"), hf!("0x1.ffe9cb44829cp-1")],
    [hf!("-0x1.398d6fcp-35"), hf!("0x1.5fd4d1e21de6dp-6"), hf!("0x1.ffe1c687174b1p-1")],
    [hf!("-0x1.e9e9a8c8p-31"), hf!("0x1.9215597791e0ap-6"), hf!("0x1.ffd886097afcfp-1")],
    [hf!("-0x1.34e844cp-32"), hf!("0x1.c454f2e9480c7p-6"), hf!("0x1.ffce09ce95933p-1")],
    [hf!("-0x1.989a8a4p-32"), hf!("0x1.f693709b94f92p-6"), hf!("0x1.ffc251dfbac0cp-1")],
    [hf!("0x1.04a9b99p-30"), hf!("0x1.146860e69a571p-5"), hf!("0x1.ffb55e40a5c43p-1")],
    [hf!("-0x1.56947cp-36"), hf!("0x1.2d865748774adp-5"), hf!("0x1.ffa72efff95d1p-1")],
    [hf!("-0x1.c348768p-35"), hf!("0x1.46a396d34121ap-5"), hf!("0x1.ff97c420a8451p-1")],
    [hf!("0x1.9e80552p-32"), hf!("0x1.5fc00e6e4c65cp-5"), hf!("0x1.ff871dacd8761p-1")],
    [hf!("0x1.3f11d74p-34"), hf!("0x1.78dbaa97099ebp-5"), hf!("0x1.ff753bb18af95p-1")],
    [hf!("0x1.c039af4p-33"), hf!("0x1.91f65fc0abc0ap-5"), hf!("0x1.ff621e370ca7ap-1")],
    [hf!("0x1.53e1f8p-35"), hf!("0x1.ab101bf74ac2ep-5"), hf!("0x1.ff4dc54b00181p-1")],
    [hf!("0x1.114a649p-29"), hf!("0x1.c428d7de920e9p-5"), hf!("0x1.ff3830f2e9043p-1")],
    [hf!("0x1.adf0ef4p-31"), hf!("0x1.dd40723a3cdfbp-5"), hf!("0x1.ff21614b9d9adp-1")],
    [hf!("-0x1.d21f5918p-30"), hf!("0x1.f656e1e9e59cdp-5"), hf!("0x1.ff09565e83d77p-1")],
    [hf!("-0x1.4f54d708p-30"), hf!("0x1.07b612d6be078p-4"), hf!("0x1.fef0102c634e3p-1")],
    [hf!("-0x1.1efec9ap-30"), hf!("0x1.1440118ba7bdp-4"), hf!("0x1.fed58ecf342dap-1")],
    [hf!("0x1.cc17ba88p-29"), hf!("0x1.20c96cf0a7eedp-4"), hf!("0x1.feb9d24646fa6p-1")],
    [hf!("0x1.121dbe4p-33"), hf!("0x1.2d5209628edfp-4"), hf!("0x1.fe9cdacf99cffp-1")],
    [hf!("-0x1.9ecf61p-34"), hf!("0x1.39d9f103bf7f7p-4"), hf!("0x1.fe7ea854e6b08p-1")],
    [hf!("-0x1.04ede8ep-31"), hf!("0x1.466116c629e5cp-4"), hf!("0x1.fe5f3af4ee201p-1")],
    [hf!("-0x1.1821cecp-31"), hf!("0x1.52e773c9920c7p-4"), hf!("0x1.fe3e92c0e4108p-1")],
    [hf!("0x1.cdec726p-31"), hf!("0x1.5f6d02131f0b2p-4"), hf!("0x1.fe1cafc7f1a24p-1")],
    [hf!("-0x1.edece4dp-31"), hf!("0x1.6bf1b2653648cp-4"), hf!("0x1.fdf99233c230cp-1")],
    [hf!("-0x1.2aa4d1cp-31"), hf!("0x1.787585bc45f0fp-4"), hf!("0x1.fdd53a01d11d9p-1")],
    [hf!("0x1.d461592p-32"), hf!("0x1.84f871e32cf68p-4"), hf!("0x1.fdafa74f16482p-1")],
    [hf!("0x1.f0cbd728p-29"), hf!("0x1.917a71d3d2956p-4"), hf!("0x1.fd88da29f302ep-1")],
    [hf!("-0x1.583247p-30"), hf!("0x1.9dfb6c9865b06p-4"), hf!("0x1.fd60d2e14a6b1p-1")],
    [hf!("-0x1.2e81bf4p-30"), hf!("0x1.aa7b706bfdbbap-4"), hf!("0x1.fd3791484ff5p-1")],
    [hf!("-0x1.13941418p-28"), hf!("0x1.b6fa680a05c27p-4"), hf!("0x1.fd0d15a4b8471p-1")],
    [hf!("0x1.71098ffp-30"), hf!("0x1.c3785eba12b42p-4"), hf!("0x1.fce15fceddccfp-1")],
    [hf!("-0x1.c3519e8p-32"), hf!("0x1.cff53302f059p-4"), hf!("0x1.fcb4703b969e1p-1")],
    [hf!("0x1.2f522a5p-27"), hf!("0x1.dc70fb84af16ep-4"), hf!("0x1.fc8646987fc1dp-1")],
    [hf!("-0x1.ae9bed8p-33"), hf!("0x1.e8eb7f8a589e2p-4"), hf!("0x1.fc56e3b91ca3ap-1")],
    [hf!("0x1.f8868b2p-30"), hf!("0x1.f564e87d2330fp-4"), hf!("0x1.fc264701f9a09p-1")],
    [hf!("-0x1.b07985f8p-29"), hf!("0x1.00ee8835051f4p-3"), hf!("0x1.fbf47105f7439p-1")],
    [hf!("0x1.cbdaa94p-30"), hf!("0x1.072a05e1d4d8ep-3"), hf!("0x1.fbc16172a9e36p-1")],
    [hf!("0x1.37c5b908p-28"), hf!("0x1.0d64df9619f0dp-3"), hf!("0x1.fb8d18b635327p-1")],
    [hf!("-0x1.068b5fc8p-28"), hf!("0x1.139f09bc617f5p-3"), hf!("0x1.fb5797351da85p-1")],
    [hf!("-0x1.8ea66818p-29"), hf!("0x1.19d8919fa4ec8p-3"), hf!("0x1.fb20dc7da8affp-1")],
    [hf!("0x1.6278ceb8p-28"), hf!("0x1.2011719d50b87p-3"), hf!("0x1.fae8e8bd4427fp-1")],
    [hf!("-0x1.096df84p-29"), hf!("0x1.264993433763ap-3"), hf!("0x1.faafbcbfca356p-1")],
    [hf!("0x1.9b2534fp-29"), hf!("0x1.2c810967bbf7p-3"), hf!("0x1.fa7557d8d987ep-1")],
    [hf!("0x1.215b4ep-34"), hf!("0x1.32b7bfa25c91bp-3"), hf!("0x1.fa39bac71954bp-1")],
    [hf!("-0x1.94db891p-30"), hf!("0x1.38edb9d29b39dp-3"), hf!("0x1.f9fce56700a6dp-1")],
    [hf!("0x1.7727f7b8p-29"), hf!("0x1.3f22f7c3cce3ap-3"), hf!("0x1.f9bed7b8c8d8cp-1")],
    [hf!("-0x1.0cb33038p-29"), hf!("0x1.45576971dd53p-3"), hf!("0x1.f97f925d53c83p-1")],
    [hf!("-0x1.9071106p-31"), hf!("0x1.4b8b175c71e22p-3"), hf!("0x1.f93f14feb8022p-1")],
    [hf!("0x1.62741e78p-29"), hf!("0x1.51bdfa7ea30d5p-3"), hf!("0x1.f8fd5fe3efac8p-1")],
    [hf!("0x1.f8e16d0cp-28"), hf!("0x1.57f00e80e6e12p-3"), hf!("0x1.f8ba733a1ceb1p-1")],
    [hf!("-0x1.76acbcap-31"), hf!("0x1.5e2143b7bc1c2p-3"), hf!("0x1.f8764fad5e9bfp-1")],
    [hf!("-0x1.0a0f73ap-30"), hf!("0x1.6451a76411746p-3"), hf!("0x1.f830f4ad232d8p-1")],
    [hf!("0x1.ca11d1bcp-28"), hf!("0x1.6a8135d7bd143p-3"), hf!("0x1.f7ea625eb5af7p-1")],
    [hf!("-0x1.02f23628p-29"), hf!("0x1.70afd74071191p-3"), hf!("0x1.f7a299d3f182ap-1")],
    [hf!("0x1.b34dcb8p-29"), hf!("0x1.76dda08544b5cp-3"), hf!("0x1.f7599a1ac7ecdp-1")],
    [hf!("0x1.161ff4p-32"), hf!("0x1.7d0a7bf2d4abap-3"), hf!("0x1.f70f64322da74p-1")],
    [hf!("-0x1.c49b8b4p-31"), hf!("0x1.83366ddb3de23p-3"), hf!("0x1.f6c3f7e7c2707p-1")],
    [hf!("0x1.21da851p-29"), hf!("0x1.8961743b1429p-3"), hf!("0x1.f6775552a6ba2p-1")],
    [hf!("0x1.ac63edap-30"), hf!("0x1.8f8b851098588p-3"), hf!("0x1.f6297cef0cdd6p-1")],
    [hf!("0x1.27ef489cp-27"), hf!("0x1.95b4a5b9f2cebp-3"), hf!("0x1.f5da6e7820551p-1")],
    [hf!("0x1.ae8937p-30"), hf!("0x1.9bdcc07900146p-3"), hf!("0x1.f58a2b0689c82p-1")],
    [hf!("0x1.eb48c7ep-29"), hf!("0x1.a203e4a4f950ep-3"), hf!("0x1.f538b1d392049p-1")],
    [hf!("-0x1.bfd282fp-29"), hf!("0x1.a829ffaad0d79p-3"), hf!("0x1.f4e603d51f1aap-1")],
    [hf!("0x1.7ccf638p-29"), hf!("0x1.ae4f1fa80e1b5p-3"), hf!("0x1.f492204c5ef9ep-1")],
    [hf!("-0x1.2435c578p-28"), hf!("0x1.b4732b72ebc86p-3"), hf!("0x1.f43d0890e1e72p-1")],
    [hf!("0x1.0293fecp-30"), hf!("0x1.ba9634155f866p-3"), hf!("0x1.f3e6bbb6c2ea4p-1")],
    [hf!("-0x1.7bb1f92p-29"), hf!("0x1.c0b82461f65ep-3"), hf!("0x1.f38f3ae6f9afcp-1")],
    [hf!("0x1.27aaebcp-29"), hf!("0x1.c6d906faacf65p-3"), hf!("0x1.f3368589e17a2p-1")],
    [hf!("-0x1.2e2bcd5p-27"), hf!("0x1.ccf8c3f74a6c9p-3"), hf!("0x1.f2dc9cfb5fa74p-1")],
    [hf!("-0x1.6f070acp-30"), hf!("0x1.d31773ba218a8p-3"), hf!("0x1.f2817fd4d045bp-1")],
    [hf!("0x1.469adfcp-29"), hf!("0x1.d935004779e57p-3"), hf!("0x1.f2252f59c122dp-1")],
    [hf!("0x1.4f51c18p-32"), hf!("0x1.df5164301377ap-3"), hf!("0x1.f1c7abdeaa3efp-1")],
    [hf!("0x1.78e44dap-29"), hf!("0x1.e56ca4202807cp-3"), hf!("0x1.f168f51c5d5d5p-1")],
    [hf!("0x1.49bb5f8p-32"), hf!("0x1.eb86b4a1b7e9bp-3"), hf!("0x1.f1090bc4b68p-1")],
    [hf!("-0x1.67ba541p-28"), hf!("0x1.f19f9369d5e93p-3"), hf!("0x1.f0a7effdc937fp-1")],
    [hf!("0x1.c0cab95p-29"), hf!("0x1.f7b74ab7219d2p-3"), hf!("0x1.f045a1219e594p-1")],
    [hf!("-0x1.2b77e32p-30"), hf!("0x1.fdcdc0ca3288dp-3"), hf!("0x1.efe220cf5c751p-1")],
    [hf!("-0x1.e0d8cbp-33"), hf!("0x1.01f18054c8362p-2"), hf!("0x1.ef7d6e54c347dp-1")],
    [hf!("-0x1.ecd5b9cp-29"), hf!("0x1.04fb7f6d35d68p-2"), hf!("0x1.ef178a6f9a987p-1")],
    [hf!("0x1.eb24de5p-29"), hf!("0x1.0804e1d369ff2p-2"), hf!("0x1.eeb074934fdfp-1")],
    [hf!("0x1.4a897c4p-30"), hf!("0x1.0b0d9d7b0d042p-2"), hf!("0x1.ee482e14bcdep-1")],
    [hf!("0x1.336c376p-30"), hf!("0x1.0e15b555e7becp-2"), hf!("0x1.eddeb6908ca8cp-1")],
    [hf!("-0x1.3952d9p-31"), hf!("0x1.111d25efd48b8p-2"), hf!("0x1.ed740e7eb8dd6p-1")],
    [hf!("0x1.fc2a5d4p-31"), hf!("0x1.1423ef5c7e1bdp-2"), hf!("0x1.ed0835dc24e89p-1")],
    [hf!("0x1.a88ed37p-29"), hf!("0x1.172a0eb8361dap-2"), hf!("0x1.ec9b2d0ec8288p-1")],
    [hf!("-0x1.8ca4cb94p-27"), hf!("0x1.1a2f7b10b6d7p-2"), hf!("0x1.ec2cf55d6117cp-1")],
    [hf!("0x1.0144524p-27"), hf!("0x1.1d3446fd0cd3fp-2"), hf!("0x1.ebbd8c1d62f96p-1")],
    [hf!("-0x1.abf810cp-28"), hf!("0x1.203855b85f89ap-2"), hf!("0x1.eb4cf57454132p-1")],
    [hf!("0x1.5d4c5d58p-28"), hf!("0x1.233bbcca40561p-2"), hf!("0x1.eadb2e40746cap-1")],
    [hf!("-0x1.a1b0c58p-29"), hf!("0x1.263e685b1d714p-2"), hf!("0x1.ea68396d87754p-1")],
    [hf!("-0x1.77c8dacp-29"), hf!("0x1.294061d2eb611p-2"), hf!("0x1.e9f41597393c8p-1")],
    [hf!("0x1.915540ep-30"), hf!("0x1.2c41a580014cfp-2"), hf!("0x1.e97ec348fb87fp-1")],
    [hf!("-0x1.abb6d9bp-28"), hf!("0x1.2f422b2d0990cp-2"), hf!("0x1.e90843c55b996p-1")],
    [hf!("-0x1.b8ee5d58p-28"), hf!("0x1.3241f8cea2836p-2"), hf!("0x1.e890962268c49p-1")],
    [hf!("-0x1.1cd29828p-28"), hf!("0x1.35410a8396266p-2"), hf!("0x1.e817baf85c094p-1")],
    [hf!("-0x1.e216afp-32"), hf!("0x1.383f5e08283e2p-2"), hf!("0x1.e79db2a188b0ap-1")],
    [hf!("-0x1.24afc3p-31"), hf!("0x1.3b3cef6993c0bp-2"), hf!("0x1.e7227dbf82004p-1")],
    [hf!("-0x1.aa1657cp-31"), hf!("0x1.3e39be4767224p-2"), hf!("0x1.e6a61c62d5274p-1")],
    [hf!("-0x1.c5b65fap-30"), hf!("0x1.4135c898485bbp-2"), hf!("0x1.e6288ee07fea5p-1")],
    [hf!("0x1.23e8978p-32"), hf!("0x1.44310de3c284bp-2"), hf!("0x1.e5a9d54bbd26cp-1")],
    [hf!("-0x1.2b1d77ap-29"), hf!("0x1.472b8976d498dp-2"), hf!("0x1.e529f06cb187dp-1")],
    [hf!("-0x1.daaa348p-31"), hf!("0x1.4a253cb97efd1p-2"), hf!("0x1.e4a8e007231a2p-1")],
    [hf!("-0x1.322f5708p-28"), hf!("0x1.4d1e2260c3422p-2"), hf!("0x1.e426a500f6e33p-1")],
    [hf!("0x1.64758e8p-29"), hf!("0x1.50163eca0b337p-2"), hf!("0x1.e3a33e996b722p-1")],
    [hf!("0x1.12486278p-28"), hf!("0x1.530d89a17e007p-2"), hf!("0x1.e31eae3fb917bp-1")],
    [hf!("-0x1.6c3416ccp-27"), hf!("0x1.5603fcf8cd8a3p-2"), hf!("0x1.e298f502a579bp-1")],
    [hf!("0x1.ab481ffp-29"), hf!("0x1.58f9a896aa209p-2"), hf!("0x1.e2121016e14fcp-1")],
    [hf!("-0x1.6eb838bp-29"), hf!("0x1.5bee77aaf890bp-2"), hf!("0x1.e18a032eb4df5p-1")],
    [hf!("-0x1.d159b8p-32"), hf!("0x1.5ee2734efeef5p-2"), hf!("0x1.e100ccaa6bd78p-1")],
    [hf!("-0x1.a42e4ap-34"), hf!("0x1.61d595bedeabcp-2"), hf!("0x1.e0766d944915ep-1")],
    [hf!("-0x1.43d0dcp-30"), hf!("0x1.64c7dd5cc0cd1p-2"), hf!("0x1.dfeae63903034p-1")],
    [hf!("-0x1.8c7bdb7p-27"), hf!("0x1.67b9453ca2122p-2"), hf!("0x1.df5e378482eaep-1")],
    [hf!("0x1.1c0ead6p-30"), hf!("0x1.6aa9d844c980ap-2"), hf!("0x1.ded05f6a23a52p-1")],
    [hf!("0x1.7d526p-31"), hf!("0x1.6d99867e90d92p-2"), hf!("0x1.de4160e97b2e2p-1")],
    [hf!("0x1.924e0368p-28"), hf!("0x1.7088555d3c816p-2"), hf!("0x1.ddb13afb14e37p-1")],
    [hf!("-0x1.74b7c3ep-30"), hf!("0x1.73763c09fba09p-2"), hf!("0x1.dd1fef5335416p-1")],
    [hf!("-0x1.7943adp-30"), hf!("0x1.766340685c982p-2"), hf!("0x1.dc8d7ccf2567ap-1")],
    [hf!("0x1.79dd614p-29"), hf!("0x1.794f5f7522b88p-2"), hf!("0x1.dbf9e402aa5c3p-1")],
    [hf!("0x1.7b64f32p-30"), hf!("0x1.7c3a939c32d81p-2"), hf!("0x1.db652607e0db1p-1")],
    [hf!("-0x1.2bea5ce8p-28"), hf!("0x1.7f24db825141cp-2"), hf!("0x1.dacf43268b5bp-1")],
    [hf!("0x1.733c024p-30"), hf!("0x1.820e3b8bf15ap-2"), hf!("0x1.da383a7aed887p-1")],
    [hf!("-0x1.eac0fc94p-27"), hf!("0x1.84f6a51d077b3p-2"), hf!("0x1.d9a00efd84537p-1")],
    [hf!("0x1.aca37338p-27"), hf!("0x1.87de2f4704f98p-2"), hf!("0x1.d906bbf17f4dap-1")],
    [hf!("-0x1.910c4fp-30"), hf!("0x1.8ac4b7dc0d986p-2"), hf!("0x1.d86c4862b5d6ep-1")],
    [hf!("-0x1.33bb86p-31"), hf!("0x1.8daa52b4dc041p-2"), hf!("0x1.d7d0b0374a559p-1")],
    [hf!("-0x1.69e1507p-27"), hf!("0x1.908ef408ad22p-2"), hf!("0x1.d733f5e71c3bcp-1")],
    [hf!("0x1.cffacf08p-27"), hf!("0x1.9372ab7784d36p-2"), hf!("0x1.d696161d786c9p-1")],
    [hf!("-0x1.8629d9fp-26"), hf!("0x1.965552b0849abp-2"), hf!("0x1.d5f7190eeae23p-1")],
    [hf!("0x1.415p-30"), hf!("0x1.99371687c64f3p-2"), hf!("0x1.d556f5155d9ddp-1")],
    [hf!("-0x1.bd37aad8p-27"), hf!("0x1.9c17cf40715cbp-2"), hf!("0x1.d4b5b2caf8386p-1")],
    [hf!("0x1.d02cde7p-26"), hf!("0x1.9ef79ea4d995dp-2"), hf!("0x1.d4134ac5eb246p-1")],
    [hf!("-0x1.10547acp-30"), hf!("0x1.a1d653d9adf5ep-2"), hf!("0x1.d36fc7d291602p-1")],
    [hf!("-0x1.01a1a228p-27"), hf!("0x1.a4b40f9c0120bp-2"), hf!("0x1.d2cb22b45236bp-1")],
    [hf!("0x1.3ce2bacp-29"), hf!("0x1.a790ce2056b9ap-2"), hf!("0x1.d2255c3ae11a5p-1")],
    [hf!("-0x1.ccb4a6p-32"), hf!("0x1.aa6c828db4ea8p-2"), hf!("0x1.d17e774d4e3e2p-1")],
    [hf!("0x1.5db4bp-29"), hf!("0x1.ad47321f29847p-2"), hf!("0x1.d0d672bc0b122p-1")],
    [hf!("0x1.32f6a6ep-29"), hf!("0x1.b020d7a285e23p-2"), hf!("0x1.d02d4fb84d334p-1")],
    [hf!("0x1.cf8e39bcp-26"), hf!("0x1.b2f97c27f7494p-2"), hf!("0x1.cf830c2248c5ep-1")],
    [hf!("0x1.8927bbp-30"), hf!("0x1.b5d10129a750ap-2"), hf!("0x1.ced7af22cb105p-1")],
    [hf!("-0x1.3dec3c1p-28"), hf!("0x1.b8a77f8d0bbc5p-2"), hf!("0x1.ce2b32e50d6cdp-1")],
    [hf!("-0x1.26ba536p-28"), hf!("0x1.bb7cf08f0290dp-2"), hf!("0x1.cd7d98fcf3b1ep-1")],
    [hf!("0x1.23c568ep-29"), hf!("0x1.be51524e3aa53p-2"), hf!("0x1.cccee1da3d56ep-1")],
    [hf!("-0x1.f3b3afp-29"), hf!("0x1.c1249c1f5f2f6p-2"), hf!("0x1.cc1f0f95e1e24p-1")],
    [hf!("-0x1.1286a47p-28"), hf!("0x1.c3f6d2ef7054bp-2"), hf!("0x1.cb6e20ff37e81p-1")],
    [hf!("0x1.641214ep-29"), hf!("0x1.c6c7f594003d9p-2"), hf!("0x1.cabc165bf1b6p-1")],
    [hf!("0x1.0cda7c9p-27"), hf!("0x1.c997ff2bffccbp-2"), hf!("0x1.ca08f0dee434cp-1")],
    [hf!("-0x1.5557ac9p-28"), hf!("0x1.cc66e7b42e8f1p-2"), hf!("0x1.c954b28bca62ep-1")],
    [hf!("0x1.555eb62p-28"), hf!("0x1.cf34bccc567a1p-2"), hf!("0x1.c89f57f6e20f3p-1")],
    [hf!("-0x1.4e0e361p-28"), hf!("0x1.d2016cbb5e39ap-2"), hf!("0x1.c7e8e59999e1fp-1")],
    [hf!("0x1.446da1ep-29"), hf!("0x1.d4cd039d0ed05p-2"), hf!("0x1.c731585f970ebp-1")],
    [hf!("0x1.103d328p-29"), hf!("0x1.d797767638decp-2"), hf!("0x1.c678b3174afe1p-1")],
    [hf!("0x1.5814d6p-28"), hf!("0x1.da60c7ae9dc22p-2"), hf!("0x1.c5bef522be6fbp-1")],
    [hf!("-0x1.5e2321ep-29"), hf!("0x1.dd28f054cbb3fp-2"), hf!("0x1.c5042052c8c42p-1")],
    [hf!("-0x1.a259ffep-29"), hf!("0x1.dfeff54854631p-2"), hf!("0x1.c44833611bc7dp-1")],
    [hf!("-0x1.4f28d8p-31"), hf!("0x1.e2b5d34665b35p-2"), hf!("0x1.c38b2f278ea7ep-1")],
    [hf!("-0x1.de571p-36"), hf!("0x1.e57a86d137f2p-2"), hf!("0x1.c2cd1493d05c2p-1")],
    [hf!("0x1.e0d8d14p-29"), hf!("0x1.e83e0ffb7bfb4p-2"), hf!("0x1.c20de3a08ea07p-1")],
    [hf!("-0x1.12a858ep-28"), hf!("0x1.eb0067e48baf4p-2"), hf!("0x1.c14d9e2bd511ep-1")],
    [hf!("0x1.9a17403p-27"), hf!("0x1.edc19997a4431p-2"), hf!("0x1.c08c413089b2ep-1")],
    [hf!("0x1.68c8636p-29"), hf!("0x1.f0819163d1bcp-2"), hf!("0x1.bfc9d21568f32p-1")],
    [hf!("0x1.4cc5eb8p-29"), hf!("0x1.f3405a482e11dp-2"), hf!("0x1.bf064dd580fc9p-1")],
    [hf!("-0x1.fce7cd8p-27"), hf!("0x1.f5fde8f3f11d4p-2"), hf!("0x1.be41b798f6b97p-1")],
    [hf!("-0x1.af8169p-29"), hf!("0x1.f8ba4c98a9816p-2"), hf!("0x1.bd7c0b1a7f14bp-1")],
    [hf!("0x1.6e39e2p-33"), hf!("0x1.fb7575d1ea75p-2"), hf!("0x1.bcb54cac5dde5p-1")],
    [hf!("0x1.30f9256p-28"), hf!("0x1.fe2f665dcd168p-2"), hf!("0x1.bbed7bd1e17bp-1")],
    [hf!("0x1.626de2p-31"), hf!("0x1.00740ca0d5fbbp-1"), hf!("0x1.bb2499f9fe7a3p-1")],
    [hf!("0x1.5cc703p-30"), hf!("0x1.01cfc8afeea0ep-1"), hf!("0x1.ba5aa650dd495p-1")],
    [hf!("-0x1.6191e6p-32"), hf!("0x1.032ae54fe4057p-1"), hf!("0x1.b98fa2065a5e6p-1")],
    [hf!("-0x1.6b1485p-31"), hf!("0x1.0485624c328c8p-1"), hf!("0x1.b8c38d39737bcp-1")],
    [hf!("-0x1.11fbc3ap-29"), hf!("0x1.05df3e66a716dp-1"), hf!("0x1.b7f668a580fdp-1")],
    [hf!("-0x1.0eca7fp-27"), hf!("0x1.07387825589ecp-1"), hf!("0x1.b728352c44517p-1")],
    [hf!("-0x1.8073bc9ep-25"), hf!("0x1.089109ef1284dp-1"), hf!("0x1.b658f630112edp-1")],
    [hf!("-0x1.9dcf0adp-27"), hf!("0x1.09e9051603e29p-1"), hf!("0x1.b588a13ab750fp-1")],
    [hf!("-0x1.06ea9fp-29"), hf!("0x1.0b405820e78e7p-1"), hf!("0x1.b4b740d3cc07bp-1")],
    [hf!("-0x1.36a8d0cp-30"), hf!("0x1.0c9704a1ea4e5p-1"), hf!("0x1.b3e4d40f5524dp-1")],
    [hf!("0x1.63d1f3p-30"), hf!("0x1.0ded0bc01a533p-1"), hf!("0x1.b3115a3a628afp-1")],
    [hf!("0x1.f3181f14p-26"), hf!("0x1.0f4270e4787bfp-1"), hf!("0x1.b23cd1314c779p-1")],
    [hf!("-0x1.f269b78p-29"), hf!("0x1.109723e75c5cfp-1"), hf!("0x1.b167430cfebdbp-1")],
    [hf!("0x1.1d84dc08p-27"), hf!("0x1.11eb36bc9db52p-1"), hf!("0x1.b090a4915ee88p-1")],
    [hf!("-0x1.08e60068p-27"), hf!("0x1.133e9ba0061d8p-1"), hf!("0x1.afb8fe69a6527p-1")],
    [hf!("0x1.cda72abp-27"), hf!("0x1.14915d557a7c9p-1"), hf!("0x1.aee049bc0aeep-1")],
    [hf!("-0x1.f32f95p-30"), hf!("0x1.15e36dfb6bb55p-1"), hf!("0x1.ae068f6991699p-1")],
    [hf!("0x1.138092dp-28"), hf!("0x1.1734d6f34d7fp-1"), hf!("0x1.ad2bc96c1e1f5p-1")],
    [hf!("0x1.6b382dd4p-26"), hf!("0x1.188595ae376a5p-1"), hf!("0x1.ac4ff962bdb6dp-1")],
    [hf!("-0x1.f12fafap-28"), hf!("0x1.19d59f592a587p-1"), hf!("0x1.ab7326685eb57p-1")],
    [hf!("-0x1.2909e5ap-28"), hf!("0x1.1b2500aed7ac6p-1"), hf!("0x1.aa954823cf815p-1")],
    [hf!("-0x1.d66a8978p-25"), hf!("0x1.1c73aa0150cf9p-1"), hf!("0x1.a9b668fb0503fp-1")],
    [hf!("0x1.311ea86p-27"), hf!("0x1.1dc1b7db74db1p-1"), hf!("0x1.a8d675d9c6cc8p-1")],
    [hf!("-0x1.41c02b8p-31"), hf!("0x1.1f0f08a1a06a4p-1"), hf!("0x1.a7f5853bb4309p-1")],
    [hf!("-0x1.ca1f4edp-26"), hf!("0x1.205ba57211271p-1"), hf!("0x1.a71391146958fp-1")],
    [hf!("-0x1.910ce77p-28"), hf!("0x1.21a7988f8326bp-1"), hf!("0x1.a63092626202fp-1")],
    [hf!("0x1.2bfadbeep-25"), hf!("0x1.22f2dc71afab6p-1"), hf!("0x1.a54c8cd9fd0d9p-1")],
    [hf!("-0x1.5f1c02a8p-27"), hf!("0x1.243d5df4afb93p-1"), hf!("0x1.a4678dbbe5e73p-1")],
    [hf!("-0x1.db12b9p-30"), hf!("0x1.2587347f493a4p-1"), hf!("0x1.a38184db0df23p-1")],
    [hf!("-0x1.7b29ep-30"), hf!("0x1.26d05490f2f61p-1"), hf!("0x1.a29a7a2f40b49p-1")],
    [hf!("-0x1.b3ddca4p-29"), hf!("0x1.2818be6930629p-1"), hf!("0x1.a1b26d8f070d7p-1")],
    [hf!("0x1.e112744p-29"), hf!("0x1.2960730ff2bcdp-1"), hf!("0x1.a0c95e3df5e0ep-1")],
    [hf!("-0x1.5269766p-28"), hf!("0x1.2aa76dafcbbf4p-1"), hf!("0x1.9fdf4fae1df6fp-1")],
    [hf!("-0x1.09777e1p-28"), hf!("0x1.2bedb1b6b4e15p-1"), hf!("0x1.9ef43f6cbe162p-1")],
    [hf!("0x1.ae2051fp-28"), hf!("0x1.2d333e4617f25p-1"), hf!("0x1.9e082e148680ep-1")],
    [hf!("-0x1.36f6ced8p-27"), hf!("0x1.2e780cb47180ep-1"), hf!("0x1.9d1b207f383c3p-1")],
    [hf!("-0x1.23fdc6bp-28"), hf!("0x1.2fbc23fba2f44p-1"), hf!("0x1.9c2d1197130a7p-1")],
    [hf!("0x1.bc540ep-33"), hf!("0x1.30ff7fd6d967dp-1"), hf!("0x1.9b3e0478b961bp-1")],
    [hf!("-0x1.cfb4ed7p-28"), hf!("0x1.32421da0bf0e9p-1"), hf!("0x1.9a4dfb1c89326p-1")],
    [hf!("0x1.55802aecp-26"), hf!("0x1.3384042a92b1dp-1"), hf!("0x1.995cf06920d11p-1")],
    [hf!("0x1.60719e4p-28"), hf!("0x1.34c52608e3a92p-1"), hf!("0x1.986aee6d6837ep-1")],
    [hf!("-0x1.cbf2e48p-30"), hf!("0x1.36058ac8863b6p-1"), hf!("0x1.9777ef832c986p-1")],
    [hf!("0x1.9061c32p-27"), hf!("0x1.374533ab707dp-1"), hf!("0x1.9683f2ad7e2ecp-1")],
    [hf!("-0x1.da84dfep-27"), hf!("0x1.3884160f9488fp-1"), hf!("0x1.958f000fdd50ap-1")],
    [hf!("0x1.92e8a74p-29"), hf!("0x1.39c23eba6b22ap-1"), hf!("0x1.94990dd9cee51p-1")],
    [hf!("-0x1.bff5d9ap-29"), hf!("0x1.3affa20756bddp-1"), hf!("0x1.93a225056084ap-1")],
    [hf!("0x1.4c462p-36"), hf!("0x1.3c3c4498e98ebp-1"), hf!("0x1.92aa41fbb951cp-1")],
    [hf!("-0x1.e4613e9p-28"), hf!("0x1.3d782261dff62p-1"), hf!("0x1.91b167e92d706p-1")],
    [hf!("0x1.0eb2964p-30"), hf!("0x1.3eb33ed579bbep-1"), hf!("0x1.90b794146043cp-1")],
    [hf!("-0x1.60abec2p-29"), hf!("0x1.3fed94c834d8ap-1"), hf!("0x1.8fbcca9583479p-1")],
    [hf!("0x1.6954977p-27"), hf!("0x1.4127281ddac03p-1"), hf!("0x1.8ec1085083553p-1")],
    [hf!("0x1.a16fec2p-29"), hf!("0x1.425ff1f841235p-1"), hf!("0x1.8dc452ca328d3p-1")],
    [hf!("-0x1.27bcdd3p-27"), hf!("0x1.4397f44aa44f2p-1"), hf!("0x1.8cc6a8771e165p-1")],
    [hf!("-0x1.60dded4p-28"), hf!("0x1.44cf317a563dbp-1"), hf!("0x1.8bc8076122736p-1")],
    [hf!("-0x1.9a8f405cp-26"), hf!("0x1.4605a2b02d705p-1"), hf!("0x1.8ac875232f3efp-1")],
    [hf!("0x1.32777dcp-27"), hf!("0x1.473b532bc5a67p-1"), hf!("0x1.89c7e8713120cp-1")],
    [hf!("-0x1.1418a7bp-26"), hf!("0x1.4870306ca20e2p-1"), hf!("0x1.88c670a0ea774p-1")],
    [hf!("-0x1.fed182ep-28"), hf!("0x1.49a44886b534p-1"), hf!("0x1.87c401fdf05e5p-1")],
    [hf!("0x1.86144d8p-27"), hf!("0x1.4ad796ea1410cp-1"), hf!("0x1.86c0a04dbacc5p-1")],
    [hf!("0x1.1bc2e6p-33"), hf!("0x1.4c0a14640d2afp-1"), hf!("0x1.85bc51aa114c2p-1")],
    [hf!("-0x1.f53d2fep-28"), hf!("0x1.4d3bc5aaa8cd5p-1"), hf!("0x1.84b7121b30a13p-1")],
    [hf!("-0x1.2e100ap-30"), hf!("0x1.4e6cab91556bep-1"), hf!("0x1.83b0e0e6b6cccp-1")],
    [hf!("-0x1.fa58c62p-29"), hf!("0x1.4f9cc1c69fddep-1"), hf!("0x1.82a9c1c1ab463p-1")],
    [hf!("0x1.bb491ep-33"), hf!("0x1.50cc09fdcbd92p-1"), hf!("0x1.81a1b3342f858p-1")],
    [hf!("0x1.a11541p-28"), hf!("0x1.51fa82c3aa029p-1"), hf!("0x1.8098b67ea8509p-1")],
    [hf!("0x1.ab0a5d3p-27"), hf!("0x1.53282b20b96b6p-1"), hf!("0x1.7f8ecc791953p-1")],
    [hf!("-0x1.cba0438p-28"), hf!("0x1.5454fe43a7d7cp-1"), hf!("0x1.7e83f96af78ap-1")],
    [hf!("-0x1.0dd83a4p-29"), hf!("0x1.5581033a81573p-1"), hf!("0x1.7d783712e20ecp-1")],
    [hf!("-0x1.e9a8299p-28"), hf!("0x1.56ac33fbb8253p-1"), hf!("0x1.7c6b8acf90fa6p-1")],
    [hf!("0x1.225c4aap-29"), hf!("0x1.57d6939d4b513p-1"), hf!("0x1.7b5df1da18065p-1")],
    [hf!("-0x1.82e66ep-27"), hf!("0x1.59001b9e64d79p-1"), hf!("0x1.7a4f72157cfdfp-1")],
    [hf!("0x1.51a6a354p-26"), hf!("0x1.5a28d5b36d597p-1"), hf!("0x1.794002a7c9023p-1")],
    [hf!("0x1.13917f4p-26"), hf!("0x1.5b50b4e10bec1p-1"), hf!("0x1.782faf6dc7ba2p-1")],
    [hf!("0x1.49310ccp-30"), hf!("0x1.5c77bc15ab4efp-1"), hf!("0x1.771e75c43942ep-1")],
    [hf!("0x1.24d493cp-30"), hf!("0x1.5d9dee9de49dbp-1"), hf!("0x1.760c529bc17bp-1")],
    [hf!("-0x1.04638f7p-26"), hf!("0x1.5ec347044e0f4p-1"), hf!("0x1.74f94b0af972p-1")],
    [hf!("-0x1.3f41b28p-29"), hf!("0x1.5fe7cb834600cp-1"), hf!("0x1.73e55936a516p-1")],
    [hf!("-0x1.a5f6f5cp-30"), hf!("0x1.610b7515d1562p-1"), hf!("0x1.72d083b8214ebp-1")],
    [hf!("0x1.19fb2ep-28"), hf!("0x1.622e459eafbc1p-1"), hf!("0x1.71bac8c7b0592p-1")],
    [hf!("-0x1.56d2c2bp-28"), hf!("0x1.6350396fe4e62p-1"), hf!("0x1.70a42bec51665p-1")],
    [hf!("-0x1.3c156c2p-28"), hf!("0x1.64715385bed93p-1"), hf!("0x1.6f8caa4969708p-1")],
    [hf!("-0x1.f23e576p-29"), hf!("0x1.659191d2fd57fp-1"), hf!("0x1.6e7445d74f711p-1")],
    [hf!("0x1.1e4be38p-30"), hf!("0x1.66b0f41d484c4p-1"), hf!("0x1.6d5afecd4938dp-1")],
    [hf!("-0x1.397cc8d8p-27"), hf!("0x1.67cf76eac73dfp-1"), hf!("0x1.6c40d89625f63p-1")],
    [hf!("-0x1.202f686p-28"), hf!("0x1.68ed1e0990551p-1"), hf!("0x1.6b25cf728c35p-1")],
];

// ---------------------------------------------------------------------------
// asin and acos
//
// From src/binary64/asin/asin.c:
//   Correctly-rounded binary64 arcsine function.
//   Copyright (c) 2022-2026 Alexei Sibidanov <sibid@uvic.ca>.
// From src/binary64/acos/acos.c:
//   Correctly-rounded arc cosine of binary64 value.
//   Copyright (c) 2024-2025 Alexei Sibidanov.
// Both files are part of the CORE-MATH project
// (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// The two files carry identical cc, s, c and ct tables; kept once here.
// ---------------------------------------------------------------------------

/// asin's and acos's polydd (unlike log2's: c[n-1] + l by fasttwosum, and
/// fastsum at each step).
fn asin_polydd(xh: f64, xl: f64, c: &[[f64; 2]], l: f64) -> (f64, f64) {
    let mut i = c.len() - 1;
    let (mut ch, l1) = fasttwosum(c[i][0], l);
    let mut cl = c[i][1] + l1;
    while i > 0 {
        i -= 1;
        let (h, lo) = sc_muldd(xh, xl, ch, cl);
        let (h2, l2) = exp_fastsum(c[i][0], c[i][1], h, lo);
        ch = h2;
        cl = l2;
    }
    (ch, cl)
}

/// The fast-path polynomial for both: c[0] + c[1] + t*(...), times z, plus
/// f0; then a rounding test.
#[inline(always)]
fn asin_tail(j: i64, t: f64, z: f64, zl: f64, f0h: f64, f0l: f64, eps: f64) -> (f64, f64) {
    let c = &ASIN_CC[j as usize];
    let t2 = t * t;
    let d = t * ((c[2] + t * c[3]) + t2 * ((c[4] + t * c[5]) + t2 * (c[6] + t * c[7])));
    let fh = c[0];
    let fl = c[1] + d;
    let (fh, fl) = sc_muldd(z, zl, fh, fl);
    let (fh, fl) = exp_fastsum(f0h, f0l, fh, fl);
    (fh + (fl - eps), fh + (fl + eps))
}

/// Arcsine, correctly rounded.
pub fn cr_asin(x: f64) -> f64 {
    let ixu = x.to_bits();
    let ax = ixu << 1;
    let (t, z, zl, jd, f0h, f0l, eps);
    if ax > 0x7fc0000000000000 {
        // |x| > 0.5
        let k = (ixu >> 63) as usize;
        f0h = ASIN_OFF[k][0];
        f0l = ASIN_OFF[k][1];
        if ax >= 0x7fe0000000000000 {
            if ax == 0x7fe0000000000000 {
                return f0h + f0l; // +/-1
            }
            if ax > 0xffe0000000000000 {
                return x + x; // NaN
            }
            return f64::NAN; // |x| > 1
        }
        let t0 = 2.0 - 2.0 * x.abs();
        jd = roundeven_finite(t0 * hf!("0x1p5"));
        z = sqrt(t0).copysign(-x);
        zl = fma(z, z, -t0) * ((-0.5 / t0) * z);
        t = 0.25 * t0 - jd * hf!("0x1p-7");
        eps = (z * t).abs() * hf!("0x1.99p-52");
    } else {
        if ax < 0x7cae26e892247dec {
            return fma(hf!("0x1p-55"), x, x); // tiny x
        }
        f0h = 0.0;
        f0l = 0.0;
        let t0 = x * x;
        jd = roundeven_finite(t0 * hf!("0x1p7"));
        t = fma(x, x, hf!("-0x1p-7") * jd);
        z = x;
        zl = 0.0;
        eps = (z * t).abs() * hf!("0x1.77p-52");
    }
    let (lb, ub) = asin_tail(jd as i64, t, z, zl, f0h, f0l, eps);
    if lb != ub {
        return asin_refine(x, lb);
    }
    lb
}

/// asin's and acos's shared refinement: (v, dv) with sin(phi_j) and
/// cos(phi_j) from ASIN_S, and the evaluation of the series for asin(v).
fn asin_refine_core(x: f64, j: usize) -> (f64, f64, f64, f64) {
    let s2 = x * x;
    let dx2 = fma(x, x, -s2);
    let (c2h, c2l) = fasttwosum(1.0, -s2);
    let (c2h, c2l) = fasttwosum(c2h, c2l - dx2);
    let ch = sqrt(c2h);
    let cl = (c2l - fma(ch, ch, -c2h)) * (0.5 / ch);
    let (cbh, cbl, sh, sl) = (ASIN_S[32 - j][1], ASIN_S[32 - j][0], ASIN_S[j][1], ASIN_S[j][0]);
    let ax = x.abs();
    let dsh = ax - sh;
    let dsl = -sl;
    let dch = ch - cbh;
    let dcl = cl - cbl;
    const MAGIC: f64 = hf!("0x1.8p-4");
    let sc = fma(sh, dch, MAGIC) - MAGIC;
    let dsc = fma(sh, dch, -sc);
    let cs = fma(cbh, dsh, MAGIC) - MAGIC;
    let dcs = fma(cbh, dsh, -cs);
    let v = cs - sc;
    let dv = (cbh * dsl + cbl * dsh) - (sh * dcl + sl * dch) - (dsc - dcs);
    let (v, dv) = fasttwosum(v, dv);
    let (v2, dv2) = sc_muldd(v, dv, v, dv);
    (v, dv, v2, dv2)
}

/// The series for asin(v)/v - 1 evaluated at v^2, times v.
fn asin_series(v: f64, dv: f64, v2: f64, dv2: f64) -> (f64, f64) {
    let ct = &ASIN_CT;
    let fl = v2 * (ct[0] + v2 * (ct[1] + v2 * ct[2]));
    let (fh, fl) = asin_polydd(v2, dv2, &ASIN_C, fl);
    sc_muldd(v, dv, fh, fl)
}

#[cold]
fn asin_refine(x: f64, phi: f64) -> f64 {
    let jf = roundeven_finite(phi.abs() * hf!("0x1.45f306dc9c883p+4"));
    let j = jf as i64 as usize;
    let (v, dv, v2, dv2) = asin_refine_core(x, j);
    let sgn = 1.0f64.copysign(x);
    let jt = jf * sgn;
    let (fh, fl) = asin_series(v * sgn, dv * sgn, v2, dv2);
    const PIH: f64 = hf!("0x1.921fb54442dp-5");
    const PIL: f64 = hf!("0x1.8469898cc518p-53");
    const PIS: f64 = hf!("-0x1.fc8f8cbb5bf6cp-102");
    let ph = jt * PIH;
    let pl = jt * PIL;
    let ps = jt * PIS;
    let (pl, ps) = exp_fastsum(fh, fl, pl, ps);
    let (ph, pl) = fasttwosum(ph, pl);
    let (pl, ps) = fasttwosum(pl, ps);
    let (ph, pl) = fasttwosum(ph, pl);
    let (pl, _ps) = fasttwosum(pl, ps);
    let th = ph.to_bits();
    let tl = pl.to_bits() & (!0u64 >> 1);
    let tn = (th & (0x7ffu64 << 52)).wrapping_sub(53u64 << 52);
    let gap = tn.wrapping_sub(tl);
    let hard = gap <= 2 || (gap >> 52) > 47;
    let res = ph + pl;
    if hard {
        return asin_database(x, res);
    }
    res
}

fn asin_database(x: f64, f: f64) -> f64 {
    let ax = x.abs();
    let mut a = 0;
    let mut b = ASIN_DB.len();
    while a + 1 < b {
        let m = (a + b) / 2;
        if ASIN_DB[m][0] <= ax {
            a = m;
        } else {
            b = m;
        }
    }
    if ASIN_DB[a][0] == ax {
        if x > 0.0 {
            ASIN_DB[a][1] + ASIN_DB[a][2]
        } else {
            -ASIN_DB[a][1] - ASIN_DB[a][2]
        }
    } else {
        f
    }
}

/// acos's twosum (Knuth's, branch-free), used where the operands' order of
/// magnitude is unknown.
#[inline(always)]
fn acos_twosum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let a1 = s - b;
    let b1 = s - a1;
    let da = a - a1;
    let db = b - b1;
    (s, da + db)
}

#[inline(always)]
fn acos_sum(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let (sh, sl) = acos_twosum(xh, ch);
    (sh, (xl + cl) + sl)
}

/// Arc cosine, correctly rounded.
pub fn cr_acos(x: f64) -> f64 {
    let ixu = x.to_bits();
    let ax = ixu << 1;
    let (t, z, zl, jd, f0h, f0l, eps);
    if ax > 0x7fc0000000000000 {
        // |x| > 0.5
        const OFF: [[f64; 2]; 2] = [
            [0.0, 0.0],
            [hf!("0x1.921fb54442d18p+1"), hf!("0x1.1a62633145c07p-53")],
        ];
        let k = (ixu >> 63) as usize;
        f0h = OFF[k][0];
        f0l = OFF[k][1];
        if ax >= 0x7fe0000000000000 {
            if ax == 0x7fe0000000000000 {
                return f0h + f0l; // acos(1) = 0, acos(-1) = pi
            }
            if ax > 0xffe0000000000000 {
                return x + x; // NaN
            }
            return f64::NAN; // |x| > 1
        }
        let t0 = 2.0 - 2.0 * x.abs();
        jd = roundeven_finite(t0 * hf!("0x1p5"));
        z = sqrt(t0).copysign(x);
        zl = fma(z, z, -t0) * ((-0.5 / t0) * z);
        t = 0.25 * t0 - jd * hf!("0x1p-7");
        eps = (z * t).abs() * hf!("0x1.8cp-52") + hf!("0x1p-105");
    } else {
        f0h = hf!("0x1.921fb54442d18p+0");
        f0l = hf!("0x1.1a62633145c07p-54");
        if ax <= 0x7e00000000000000 {
            // |x| <= 2^-32
            const C: f64 = hf!("-0x1.5555555555555p-3");
            let v = if ax <= 0x791967670d2e8fe8 { 0.0 } else { (x * x) * (C * x) };
            let (h, w) = fasttwosum(f0h, -x);
            let l = v + (w + f0l);
            const EPS1: f64 = hf!("0x1.34p-79");
            let lb = h + (l - EPS1);
            let ub = h + (l + EPS1);
            if lb != ub {
                return acos_refine(x, lb);
            }
            return lb;
        }
        let t0 = x * x;
        jd = roundeven_finite(t0 * hf!("0x1p7"));
        t = fma(x, x, hf!("-0x1p-7") * jd);
        z = -x;
        zl = 0.0;
        eps = (z * t) * hf!("0x1.81p-52");
    }
    let (lb, ub) = asin_tail(jd as i64, t, z, zl, f0h, f0l, eps);
    if lb != ub {
        return acos_refine(x, lb);
    }
    lb
}

#[cold]
fn acos_refine(x: f64, phi: f64) -> f64 {
    let jf = roundeven_finite((phi - hf!("0x1.921fb54442d18p+0")).abs() * hf!("0x1.45f306dc9c883p+4")) as i32;
    let (v, dv, v2, dv2) = asin_refine_core(x, jf as usize);
    let sgn = 1.0f64.copysign(x);
    let jt = 32.0 - jf as f64 * sgn;
    let (fh, fl) = asin_series(v * -sgn, dv * -sgn, v2, dv2);
    let ph = jt * hf!("0x1.921fb54442dp-5");
    let pl = hf!("0x1.8469898cc518p-53") * jt;
    let ps = hf!("-0x1.fc8f8cbb5bf6cp-102") * jt;
    let (pl, ps) = acos_sum(fh, fl, pl, ps);
    let (ph, pl) = fasttwosum(ph, pl);
    let (pl, ps) = fasttwosum(pl, ps);
    let (ph, pl) = fasttwosum(ph, pl);
    let (mut pl, ps) = fasttwosum(pl, ps);
    let mut tu = pl.to_bits();
    let mut e = ((tu >> 52) & 0x7ff) as i64 - 1023;
    e = 52 - (107 + e);
    e = e.clamp(0, 52);
    let m = (1u64 << 52) - (1u64 << e);
    let e = if e == 0 { 64 } else { e };
    if tu.wrapping_add(1u64 << (e - 1)) & m == 0 {
        if x == hf!("0x1.ffffffffffdc0p-1") {
            return hf!("0x1.8000000000024p-22") + hf!("0x1p-76");
        }
        if x == hf!("0x1.53ea6c7255e88p-4") {
            return hf!("0x1.7cdacb6bbe707p+0") + hf!("0x1p-54");
        }
        if x == hf!("0x1.fd737be914578p-11") {
            return hf!("0x1.91e006d41d8d8p+0") + hf!("0x1.8p-53");
        }
        if x == hf!("0x1.fffffffffff70p-1") {
            return hf!("0x1.8000000000009p-23") + hf!("0x1p-77");
        }
        if x == hf!("0x1.390e6939cd1a6p-5") {
            return hf!("0x1.8856a5d3296a4p+0") - hf!("0x1p-109");
        }
        let w = ps.to_bits();
        if (w ^ tu) >> 63 != 0 {
            tu = tu.wrapping_sub(1);
        } else {
            tu = tu.wrapping_add(1);
        }
        pl = f64::from_bits(tu);
    }
    ph + pl
}

// asin's and acos's tables. ASIN_CC[j] holds a polynomial for asin around
// t = j/2^7; ASIN_S[j] is sin(j*pi/64) as {low, high}; ASIN_C and ASIN_CT the
// series for the refinement; ASIN_DB asin's hardest inputs.
const ASIN_CC: [[f64; 8]; 33] = [
    [1.0, 0.0, hf!("0x1.5555555555555p-3"), hf!("0x1.33333333333e4p-4"), hf!("0x1.6db6db6d31f82p-5"), hf!("0x1.f1c71f6889397p-6"), hf!("0x1.6e874b7045b46p-6"), hf!("0x1.1f753132271e2p-6")],
    [hf!("0x1.0055a27e0d033p+0"), hf!("-0x1.d9ba10494c062p-54"), hf!("0x1.57c00cb5d6c4dp-3"), hf!("0x1.37881f5649a75p-4"), hf!("0x1.759af49d494ddp-5"), hf!("0x1.002e1864dda2ep-5"), hf!("0x1.7c2d5d468cdd9p-6"), hf!("0x1.292834c025357p-6")],
    [hf!("0x1.00abe0c129e1ep+0"), hf!("0x1.7ceb0ee49d42ap-57"), hf!("0x1.5a3385d5c7ba5p-3"), hf!("0x1.3bf51056f6637p-4"), hf!("0x1.7dba76b124b37p-5"), hf!("0x1.07be4b02e94c4p-5"), hf!("0x1.8a6bb92513f01p-6"), hf!("0x1.36afd4c615aecp-6")],
    [hf!("0x1.0102bcffd6acdp+0"), hf!("-0x1.c2294c65d2e86p-55"), hf!("0x1.5caff17351901p-3"), hf!("0x1.407abbc04feb3p-4"), hf!("0x1.86179b8005949p-5"), hf!("0x1.0f97520bd4e72p-5"), hf!("0x1.9950c5c89f3dfp-6"), hf!("0x1.44f2344e7b664p-6")],
    [hf!("0x1.015a397cf0f1cp+0"), hf!("-0x1.eebd6ccfe3ee3p-55"), hf!("0x1.5f3581be7b08bp-3"), hf!("0x1.4519ddf1ae531p-4"), hf!("0x1.8eb4b6ee35e92p-5"), hf!("0x1.17bc85414cd46p-5"), hf!("0x1.a8e5895e3fcf9p-6"), hf!("0x1.53fafdc629400p-6")],
    [hf!("0x1.01b2588811eebp+0"), hf!("0x1.7193e5d0a915fp-59"), hf!("0x1.61c46a67205d2p-3"), hf!("0x1.49d33a6eeae0bp-4"), hf!("0x1.979438563c014p-5"), hf!("0x1.20316ae977f05p-5"), hf!("0x1.b9339afb53aa4p-6"), hf!("0x1.63d6b02c42d0ap-6")],
    [hf!("0x1.020b1c7df0575p+0"), hf!("-0x1.dd547e329c1e5p-55"), hf!("0x1.645ce0ab901bbp-3"), hf!("0x1.4ea79c34fc7a6p-4"), hf!("0x1.a0b8ac08940ecp-5"), hf!("0x1.28f9babd0629bp-5"), hf!("0x1.ca452cf90a55ep-6"), hf!("0x1.7492b016730efp-6")],
    [hf!("0x1.026487c8c5d71p+0"), hf!("-0x1.5fd9b68dc3b6ep-54"), hf!("0x1.66ff1b67d5d70p-3"), hf!("0x1.5397d613373ebp-4"), hf!("0x1.aa24bce3aeb4ap-5"), hf!("0x1.3219610b150acp-5"), hf!("0x1.dc251825103f1p-6"), hf!("0x1.863d5a3932532p-6")],
    [hf!("0x1.02be9ce0b87cdp+0"), hf!("0x1.e5d09da2e0f04p-56"), hf!("0x1.69ab5325bc359p-3"), hf!("0x1.58a4c3097aab3p-4"), hf!("0x1.b3db3605f46f2p-5"), hf!("0x1.3b94821742cabp-5"), hf!("0x1.eedee7da72a15p-6"), hf!("0x1.98e6179a3e9a0p-6")],
    [hf!("0x1.03195e4c483f1p+0"), hf!("-0x1.5db10ad66eacbp-54"), hf!("0x1.6c61c22d908f0p-3"), hf!("0x1.5dcf46ab9f2cbp-4"), hf!("0x1.bddf049bb1f4dp-5"), hf!("0x1.456f7db6ac768p-5"), hf!("0x1.013f738bd7bb3p-5"), hf!("0x1.ac9d739783d21p-6")],
    [hf!("0x1.0374cea0c0c9fp+0"), hf!("-0x1.917bff5241c76p-54"), hf!("0x1.6f22a497b2ec0p-3"), hf!("0x1.63184d8a79db5p-4"), hf!("0x1.c83339caf946ep-5"), hf!("0x1.4faef331019d4p-5"), hf!("0x1.0b8917547d678p-5"), hf!("0x1.c17533f147e1cp-6")],
    [hf!("0x1.03d0f082afcc8p+0"), hf!("-0x1.018bbcddb49ebp-54"), hf!("0x1.71ee385efdf06p-3"), hf!("0x1.6880cda2d3885p-4"), hf!("0x1.d2db0cbfae54dp-5"), hf!("0x1.5a57c56b50c5ep-5"), hf!("0x1.16535a40098b2p-5"), hf!("0x1.d780730b8ebb8p-6")],
    [hf!("0x1.042dc6a65ffbfp+0"), hf!("-0x1.c7ea28dce95d1p-55"), hf!("0x1.74c4bd7412f9ep-3"), hf!("0x1.6e09c6d2b72bcp-4"), hf!("0x1.ddd9dcda253dep-5"), hf!("0x1.656f1f62b5001p-5"), hf!("0x1.21a5ae2ac77eep-5"), hf!("0x1.eed3bca067f0ep-6")],
    [hf!("0x1.048b53d05907bp+0"), hf!("0x1.634fffed6e2a6p-54"), hf!("0x1.77a675d1978bep-3"), hf!("0x1.73b4435583415p-4"), hf!("0x1.e9333402ebbf3p-5"), hf!("0x1.70fa78fd9f73fp-5"), hf!("0x1.2d8804d934fe1p-5"), hf!("0x1.03c29691a281cp-5")],
    [hf!("0x1.04e99ad5e4bcdp+0"), hf!("-0x1.e97a72fe827e0p-54"), hf!("0x1.7a93a5917200cp-3"), hf!("0x1.7981584731c05p-4"), hf!("0x1.f4eac9268fae2p-5"), hf!("0x1.7cff9c3b19721p-5"), hf!("0x1.3a02d9c1e0145p-5"), hf!("0x1.10d64a0e56953p-5")],
    [hf!("0x1.05489e9d99995p+0"), hf!("0x1.d177637ec6a2bp-55"), hf!("0x1.7d8c930314681p-3"), hf!("0x1.7f72262f532e4p-4"), hf!("0x1.0082416e39013p-4"), hf!("0x1.8984aac80ddf4p-5"), hf!("0x1.471f3caf18eb8p-5"), hf!("0x1.1eb1cce6dd570p-5")],
    [hf!("0x1.05a8621feb16bp+0"), hf!("-0x1.e5b33b1407c5fp-56"), hf!("0x1.809186c2e57ddp-3"), hf!("0x1.8587d99442dc8p-4"), hf!("0x1.06c23d1dfcb7fp-4"), hf!("0x1.969024036dd22p-5"), hf!("0x1.54e6dd4d2af33p-5"), hf!("0x1.2d62f439f2a31p-5")],
    [hf!("0x1.0608e867bff30p+0"), hf!("0x1.cbef5d8580027p-55"), hf!("0x1.83a2cbd2d8ba2p-3"), hf!("0x1.8bc3ab9724c6ep-4"), hf!("0x1.0d377ef1e0c39p-4"), hf!("0x1.a428eb7addf84p-5"), hf!("0x1.636417bc01ff2p-5"), hf!("0x1.3cf8acc7eb2a0p-5")],
    [hf!("0x1.066a34930ec8dp+0"), hf!("-0x1.480f445fedad1p-54"), hf!("0x1.86c0afb447a74p-3"), hf!("0x1.9226e29948d9cp-4"), hf!("0x1.13e44a9b5a3a6p-4"), hf!("0x1.b2564fea8b3fep-5"), hf!("0x1.72a2023d92458p-5"), hf!("0x1.4d8313cec3485p-5")],
    [hf!("0x1.06cc49d38146cp+0"), hf!("-0x1.b55394f4fc07bp-55"), hf!("0x1.89eb82831feedp-3"), hf!("0x1.98b2d2eb9bb23p-4"), hf!("0x1.1acb01e9ab414p-4"), hf!("0x1.c12012cbd00c6p-5"), hf!("0x1.82ac7c1d15c38p-5"), hf!("0x1.5f13925c6edcap-5")],
    [hf!("0x1.072f2b6f1e601p+0"), hf!("-0x1.2dcbb05419970p-54"), hf!("0x1.8d2397127aebbp-3"), hf!("0x1.9f68df88da51dp-4"), hf!("0x1.21ee26a4f62a1p-4"), hf!("0x1.d08e707f7ae6fp-5"), hf!("0x1.93903dee3feb0p-5"), hf!("0x1.71bcfb5c57b59p-5")],
    [hf!("0x1.0792dcc0fbd20p+0"), hf!("-0x1.5bf23ee4f9d54p-56"), hf!("0x1.9069430ab508ap-3"), hf!("0x1.a64a7adb4cd85p-4"), hf!("0x1.29505c8b48349p-4"), hf!("0x1.e0aa2921cfa60p-5"), hf!("0x1.a55aeb46f4322p-5"), hf!("0x1.8593acad3becep-5")],
    [hf!("0x1.07f76139f761dp+0"), hf!("0x1.fa1046481bb82p-54"), hf!("0x1.93bcdf091cca6p-3"), hf!("0x1.ad59278edc42fp-4"), hf!("0x1.30f46b7261652p-4"), hf!("0x1.f17c8a17c843ep-5"), hf!("0x1.b81b2619e15b5p-5"), hf!("0x1.9aadb395f5ae4p-5")],
    [hf!("0x1.085cbc61783c1p+0"), hf!("0x1.0a6e9efa20176p-54"), hf!("0x1.971ec6c1531e4p-3"), hf!("0x1.b496797068912p-4"), hf!("0x1.38dd419140184p-4"), hf!("0x1.0187bc3357bbbp-4"), hf!("0x1.cbe0a3dcafe26p-5"), hf!("0x1.b122f4fa499d0p-5")],
    [hf!("0x1.08c2f1d638e4cp+0"), hf!("0x1.b47c159534a3dp-56"), hf!("0x1.9a8f592078624p-3"), hf!("0x1.bc04165b57ab2p-4"), hf!("0x1.410df5f4bed1dp-4"), hf!("0x1.0ab6bdf478c71p-4"), hf!("0x1.e0bc44a945c64p-5"), hf!("0x1.c90d59bcd5701p-5")],
    [hf!("0x1.092a054f1a2fcp+0"), hf!("-0x1.2f657224e9830p-54"), hf!("0x1.9e0ef87243a2cp-3"), hf!("0x1.c3a3b7366a278p-4"), hf!("0x1.4989cb22e2175p-4"), hf!("0x1.1450e5ba7ad39p-4"), hf!("0x1.f6c02c8f0ef93p-5"), hf!("0x1.e288ffc8d182cp-5")],
    [hf!("0x1.0991fa9bffbf4p+0"), hf!("-0x1.ca1140a1abbf4p-58"), hf!("0x1.a19e0a8823b80p-3"), hf!("0x1.cb772900f9c24p-4"), hf!("0x1.525431f0cbb2ep-4"), hf!("0x1.1e5c2d06804e1p-4"), hf!("0x1.06ffefa7aa6b8p-4"), hf!("0x1.fdb4704dca347p-5")],
    [hf!("0x1.09fad5a6b68f9p+0"), hf!("0x1.aa1f06e92964ep-56"), hf!("0x1.a53cf8e28c50ep-3"), hf!("0x1.d3804df1de350p-4"), hf!("0x1.5b70cc8fa98dcp-4"), hf!("0x1.28def298c979bp-4"), hf!("0x1.13482f6347eebp-4"), hf!("0x1.0d586de48358cp-4")],
    [hf!("0x1.0a649a73e61f2p+0"), hf!("0x1.74ac0d817e9c7p-55"), hf!("0x1.a8ec30dc93891p-3"), hf!("0x1.dbc11ea950625p-4"), hf!("0x1.64e371d5616d3p-4"), hf!("0x1.33e0023936249p-4"), hf!("0x1.204426263066ap-4"), hf!("0x1.1cd12e4629723p-4")],
    [hf!("0x1.0acf4d240ccc4p+0"), hf!("0x1.da890f3b40bd3p-54"), hf!("0x1.acac23da07797p-3"), hf!("0x1.e43bab7741a98p-4"), hf!("0x1.6eb030c631819p-4"), hf!("0x1.3f669d2eb516ep-4"), hf!("0x1.2e0006ae505aep-4"), hf!("0x1.2d58204457c82p-4")],
    [hf!("0x1.0b3af1f4880bbp+0"), hf!("0x1.f450fb78d32bap-56"), hf!("0x1.b07d4778263afp-3"), hf!("0x1.ecf21db7be0efp-4"), hf!("0x1.78db5465013e4p-4"), hf!("0x1.4b7a8376f0996p-4"), hf!("0x1.3c88f9f2ef221p-4"), hf!("0x1.3f02ad9eb9753p-4")],
    [hf!("0x1.0ba78d40a9260p+0"), hf!("-0x1.57b07a441e242p-54"), hf!("0x1.b46015c126262p-3"), hf!("0x1.f5e6b94713f3dp-4"), hf!("0x1.836967d0afecfp-4"), hf!("0x1.5823fdd1707b9p-4"), hf!("0x1.4bed355269dc2p-4"), hf!("0x1.51e83065121cfp-4")],
    [hf!("0x1.0c152382d7366p+0"), hf!("-0x1.ee6913347c2a6p-54"), hf!("0x1.b8550d62bfb6ep-3"), hf!("0x1.ff1bde0fa3cadp-4"), hf!("0x1.8e5f3ab550989p-4"), hf!("0x1.656be8b38ebafp-4"), hf!("0x1.5c3c13008a099p-4"), hf!("0x1.662225a1b4f77p-4")],
];
const ASIN_S: [[f64; 2]; 33] = [
    [hf!("0x0p+0"), hf!("0x0p+0")],
    [hf!("-0x1.912bd0d569a9p-61"), hf!("0x1.91f65f10dd814p-5")],
    [hf!("-0x1.e2718d26ed688p-60"), hf!("0x1.917a6bc29b42cp-4")],
    [hf!("0x1.13000a89a11ep-58"), hf!("0x1.2c8106e8e613ap-3")],
    [hf!("-0x1.26d19b9ff8d82p-57"), hf!("0x1.8f8b83c69a60bp-3")],
    [hf!("-0x1.42deef11da2c4p-57"), hf!("0x1.f19f97b215f1bp-3")],
    [hf!("-0x1.5d28da2c4612dp-56"), hf!("0x1.294062ed59f06p-2")],
    [hf!("-0x1.efdc0d58cf62p-62"), hf!("0x1.58f9a75ab1fddp-2")],
    [hf!("-0x1.72cedd3d5a61p-57"), hf!("0x1.87de2a6aea963p-2")],
    [hf!("0x1.5b362cb974183p-57"), hf!("0x1.b5d1009e15ccp-2")],
    [hf!("0x1.e0d891d3c6841p-58"), hf!("0x1.e2b5d3806f63bp-2")],
    [hf!("-0x1.a5a014347406cp-55"), hf!("0x1.073879922ffeep-1")],
    [hf!("0x1.b25dd267f66p-55"), hf!("0x1.1c73b39ae68c8p-1")],
    [hf!("-0x1.efcc626f74a6fp-57"), hf!("0x1.30ff7fce17035p-1")],
    [hf!("0x1.8076a2cfdc6b3p-57"), hf!("0x1.44cf325091dd6p-1")],
    [hf!("-0x1.75720992bfbb2p-55"), hf!("0x1.57d69348cecap-1")],
    [hf!("-0x1.bdd3413b26456p-55"), hf!("0x1.6a09e667f3bcdp-1")],
    [hf!("-0x1.0f537acdf0ad7p-56"), hf!("0x1.7b5df226aafafp-1")],
    [hf!("-0x1.2c5e12ed1336dp-55"), hf!("0x1.8bc806b151741p-1")],
    [hf!("-0x1.30ee286712474p-55"), hf!("0x1.9b3e047f38741p-1")],
    [hf!("0x1.9f630e8b6dac8p-60"), hf!("0x1.a9b66290ea1a3p-1")],
    [hf!("-0x1.bc69f324e6d61p-55"), hf!("0x1.b728345196e3ep-1")],
    [hf!("-0x1.6e0b1757c8d07p-56"), hf!("0x1.c38b2f180bdb1p-1")],
    [hf!("-0x1.e7b6bb5ab58aep-58"), hf!("0x1.ced7af43cc773p-1")],
    [hf!("0x1.457e610231ac2p-56"), hf!("0x1.d906bcf328d46p-1")],
    [hf!("-0x1.014c76c126527p-55"), hf!("0x1.e212104f686e5p-1")],
    [hf!("0x1.760b1e2e3f81ep-55"), hf!("0x1.e9f4156c62ddap-1")],
    [hf!("0x1.52c7adc6b4989p-56"), hf!("0x1.f0a7efb9230d7p-1")],
    [hf!("0x1.562172a361fd3p-56"), hf!("0x1.f6297cff75cbp-1")],
    [hf!("-0x1.7a0a8ca13571fp-55"), hf!("0x1.fa7557f08a517p-1")],
    [hf!("-0x1.87df6378811c7p-55"), hf!("0x1.fd88da3d12526p-1")],
    [hf!("-0x1.c57bc2e24aa15p-57"), hf!("0x1.ff621e3796d7ep-1")],
    [hf!("0x0p+0"), hf!("0x1p+0")],
];
const ASIN_C: [[f64; 2]; 5] = [
    [hf!("0x1p+0"), hf!("-0x1.fc2c76456515bp-108")],
    [hf!("0x1.5555555555555p-3"), hf!("0x1.5555555623513p-57")],
    [hf!("0x1.3333333333333p-4"), hf!("0x1.9997e3427441bp-59")],
    [hf!("0x1.6db6db6db6db7p-5"), hf!("-0x1.cb95ff08658e6p-62")],
    [hf!("0x1.f1c71c71c6d5bp-6"), hf!("0x1.b125bccdcc89ep-60")],
];
const ASIN_CT: [f64; 3] = [
    hf!("0x1.6e8ba2ec8cb69p-6"),
    hf!("0x1.1c4ea7a15c997p-6"),
    hf!("0x1.ca8355d39bb67p-7"),
];
const ASIN_OFF: [[f64; 2]; 2] = [
    [hf!("0x1.921fb54442d18p+0"), hf!("0x1.1a62633145c07p-54")],
    [hf!("-0x1.921fb54442d18p+0"), hf!("-0x1.1a62633145c07p-54")],
];
const ASIN_DB: [[f64; 3]; 29] = [
    [hf!("0x1.7137449123ef6p-26"), hf!("0x1.7137449123ef7p-26"), hf!("-0x1.fffffffffffffp-80")],
    [hf!("0x1.d12ed0af1a27ep-26"), hf!("0x1.d12ed0af1a27fp-26"), hf!("-0x1.63676aa7969aap-134")],
    [hf!("0x1.51c4b960778f5p-23"), hf!("0x1.51c4b9607790dp-23"), hf!("0x1.fffffffffffffp-77")],
    [hf!("0x1.3cfc2a006a414p-22"), hf!("0x1.3cfc2a006a465p-22"), hf!("-0x1.1e68bc303367cp-131")],
    [hf!("0x1.cbaa95dadb559p-22"), hf!("0x1.cbaa95dadb65p-22"), hf!("0x1.742593ef4c3d3p-128")],
    [hf!("0x1.acd69f89ad8f1p-20"), hf!("0x1.acd69f89ae57ap-20"), hf!("0x1.b0ddfe3e29b3cp-126")],
    [hf!("0x1.2bffffffc233bp-16"), hf!("0x1.2c00000006dddp-16"), hf!("-0x1.1c26f2054c23p-122")],
    [hf!("0x1.ff0f3022b2e9dp-16"), hf!("0x1.ff0f3024065e7p-16"), hf!("-0x1.ffffffffffffep-70")],
    [hf!("0x1.3217783d70d1dp-14"), hf!("0x1.32177841ffbefp-14"), hf!("-0x1.fffffffffffffp-68")],
    [hf!("0x1.c373ff4aad79bp-14"), hf!("0x1.c373ff594d65bp-14"), hf!("-0x1.fffffffffffffp-68")],
    [hf!("0x1.b3f28593cad2fp-9"), hf!("0x1.b3f2ba40dbc66p-9"), hf!("-0x1.27ca20c684481p-116")],
    [hf!("0x1.e17b3f6bb5e6ep-7"), hf!("0x1.e17faefac7797p-7"), hf!("-0x1.15a1c95184d1bp-112")],
    [hf!("0x1.41d60a76a82edp-6"), hf!("0x1.41db571d96126p-6"), hf!("-0x1.df34bcdacf353p-114")],
    [hf!("0x1.921c0a0486537p-6"), hf!("0x1.9226605233224p-6"), hf!("-0x1.38e672f1696d5p-108")],
    [hf!("0x1.9c360a8dd681ap-6"), hf!("0x1.9c412d62c144p-6"), hf!("0x1.1edd261167bafp-110")],
    [hf!("0x1.d6315f7ee7e01p-6"), hf!("0x1.d641e6d5e769ap-6"), hf!("-0x1.af7dec023f5b9p-109")],
    [hf!("0x1.ea6fdc56fc61ap-6"), hf!("0x1.ea829e3e988e5p-6"), hf!("-0x1.f358e90326f9ap-109")],
    [hf!("0x1.2749dc4d19c6dp-5"), hf!("0x1.275a3d78c01ecp-5"), hf!("0x1.49ab71c17bd11p-110")],
    [hf!("0x1.69768dc89bbp-5"), hf!("0x1.69949b3d51fb1p-5"), hf!("-0x1.14b91318650e8p-113")],
    [hf!("0x1.a4816b2066707p-5"), hf!("0x1.a4b0bfb0454d5p-5"), hf!("0x1.fffffffffffffp-59")],
    [hf!("0x1.d77b117f230d6p-5"), hf!("0x1.d7bdcd778049fp-5"), hf!("0x1.aafc31a59e093p-114")],
    [hf!("0x1.fc7a07b2549aap-5"), hf!("0x1.fccdc252cad1fp-5"), hf!("-0x1.dc02fdac5159ap-109")],
    [hf!("0x1.2df0542154f1bp-4"), hf!("0x1.2e36813a9874p-4"), hf!("-0x1.63abaa885a4dap-108")],
    [hf!("0x1.51cf5db1b1956p-4"), hf!("0x1.5231b416ba885p-4"), hf!("-0x1.e1e3f45d0bec3p-108")],
    [hf!("0x1.d0ef799001ba9p-3"), hf!("0x1.d5064e6fe82c5p-3"), hf!("-0x1.84b9ecb11e241p-109")],
    [hf!("0x1.4a8e1a96e38e3p-2"), hf!("0x1.50954b7bbf87bp-2"), hf!("-0x1.b9f88cfb1ef42p-108")],
    [hf!("0x1.ceee68154d1c9p-2"), hf!("0x1.e05b0e0a809bcp-2"), hf!("0x1.117d6aecd2594p-107")],
    [hf!("0x1.da4e0e6c717a5p-2"), hf!("0x1.ed25c5eb8c916p-2"), hf!("-0x1.89e120e5744a5p-109")],
    [hf!("0x1.e9950730c4696p-2"), hf!("0x1.fe767739d0f6dp-2"), hf!("0x1.16376667a73f3p-120")],
];

// ---------------------------------------------------------------------------
// log10
//
// From src/binary64/log10/log10.c (and its dint.h):
//   Correctly rounded base-10 logarithm of binary64 values.
//   Copyright (c) 2022-2025 INRIA and CERN.
//   Authors: Paul Zimmermann and Tom Hubrecht.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// The accurate path (accurate_log, dint_fromd, dint_tod and the dint.h
// tables) is identical to log's, so log_2 and its helpers serve both. The
// fast path has its own tables.
// ---------------------------------------------------------------------------

/// 1/log(10), absolute error < 2^-131.72.
const DINT_ONE_OVER_LOG10: Dint =
    Dint { hi: 0xde5bd8a937287195, lo: 0x355baaafad33dc32, ex: -2, sgn: 0 };

/// h + l approximating log10(2^e * x) for x's bits in v (1 <= x < 2).
fn log10_fast(mut e: i32, v: u64) -> (f64, f64) {
    let m = v & 0xfffffffffffff;
    let c = (m >= 0x6a09e667f3bcd) as u64;
    let y = f64::from_bits(((0x3ff - c) << 52) + m);
    e += c as i32;
    let em = 0x10000000000000 + m;
    let i = (em >> (43 + c)) as usize;
    const OFFSET: usize = 362;
    let r = LOG10_INVERSE[i - OFFSET];
    let l1 = LOG10_LOG_INV[i - OFFSET][0];
    let l2 = LOG10_LOG_INV[i - OFFSET][1];
    let z = fma(r, y, -1.0); // exact
    let z2 = z * z;
    let p45 = fma(LOG_P[5], z, LOG_P[4]);
    let p23 = fma(LOG_P[3], z, LOG_P[2]);
    let mut ph = fma(p45, z2, p23);
    ph = fma(ph, z, LOG_P[1]);
    ph *= z2;
    const LOG2_H: f64 = hf!("0x1.62e42fefa38p-1");
    const LOG2_L: f64 = hf!("0x1.ef35793c7673p-45");
    let ee = e as f64;
    let (h, mut l) = fasttwosum(fma(ee, LOG2_H, l1), z);
    l = ph + (l + l2);
    l = fma(ee, LOG2_L, l);
    // times 1/log(10)
    tan_d_mul(h, l, hf!("0x1.bcb7b1526e50ep-2"), hf!("0x1.95355baaafad3p-57"))
}

#[cold]
fn log10_accurate(x: f64) -> f64 {
    let mut xd = dint_fromd(x);
    let y = log_2(&mut xd);
    let y = mul_dint(&DINT_ONE_OVER_LOG10, &y);
    dint_tod(&y)
}

/// Base-10 logarithm, correctly rounded (exact for powers of ten).
pub fn cr_log10(x: f64) -> f64 {
    let mut v = x.to_bits();
    let mut e = (v >> 52) as i32 - 0x3ff;
    if e >= 0x400 || e == -0x3ff {
        const MINF: u64 = 0xfff << 52;
        if e == 0x400 || (e == 0xc00 && v != MINF) {
            return x + x; // +inf or NaN
        }
        if x <= 0.0 {
            return if x < 0.0 { f64::NAN } else { f64::NEG_INFINITY };
        }
        v = (f64::from_bits(v) * hf!("0x1p52")).to_bits();
        e = (v >> 52) as i32 - 0x3ff - 52;
    }
    // exact powers of ten, 10^0 to 10^22
    const POW10: [f64; 32] = [
        hf!("0x1p+0"), hf!("0x1.4p+3"), hf!("0x1.9p+6"), hf!("0x1.f4p+9"), hf!("0x1.388p+13"),
        hf!("0x1.86ap+16"), hf!("0x1.e848p+19"), hf!("0x1.312dp+23"), hf!("0x1.7d784p+26"),
        hf!("0x1.dcd65p+29"), hf!("0x1.2a05f2p+33"), hf!("0x1.74876e8p+36"), hf!("0x1.d1a94a2p+39"),
        hf!("0x1.2309ce54p+43"), hf!("0x1.6bcc41e9p+46"), hf!("0x1.c6bf52634p+49"),
        hf!("0x1.1c37937e08p+53"), hf!("0x1.6345785d8ap+56"), hf!("0x1.bc16d674ec8p+59"),
        hf!("0x1.158e460913dp+63"), hf!("0x1.5af1d78b58c4p+66"), hf!("0x1.b1ae4d6e2ef5p+69"),
        hf!("0x1.0f0cf064dd592p+73"), 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
    ];
    let n = (0x267cfa2u32.wrapping_mul((e as u32).wrapping_add(1)) >> 27) as usize;
    if v == POW10[n].to_bits() {
        return n as f64;
    }
    let (h, l) = log10_fast(e, v);
    const ERR: f64 = hf!("0x1.04p-69");
    let left = h + (l - ERR);
    let right = h + (l + ERR);
    if left == right {
        return left;
    }
    log10_accurate(x)
}

// log10's fast-path tables (as log's LOG_INVERSE and LOG_LOG_INV, for its
// own normalisation of x).
const LOG10_INVERSE: [f64; 363] = [
    hf!("0x1.698p+0"),
    hf!("0x1.688p+0"),
    hf!("0x1.678p+0"),
    hf!("0x1.668p+0"),
    hf!("0x1.658p+0"),
    hf!("0x1.648p+0"),
    hf!("0x1.638p+0"),
    hf!("0x1.63p+0"),
    hf!("0x1.62p+0"),
    hf!("0x1.61p+0"),
    hf!("0x1.6p+0"),
    hf!("0x1.5fp+0"),
    hf!("0x1.5ep+0"),
    hf!("0x1.5dp+0"),
    hf!("0x1.5cp+0"),
    hf!("0x1.5bp+0"),
    hf!("0x1.5a8p+0"),
    hf!("0x1.598p+0"),
    hf!("0x1.588p+0"),
    hf!("0x1.578p+0"),
    hf!("0x1.568p+0"),
    hf!("0x1.56p+0"),
    hf!("0x1.55p+0"),
    hf!("0x1.54p+0"),
    hf!("0x1.53p+0"),
    hf!("0x1.52p+0"),
    hf!("0x1.518p+0"),
    hf!("0x1.508p+0"),
    hf!("0x1.4f8p+0"),
    hf!("0x1.4fp+0"),
    hf!("0x1.4ep+0"),
    hf!("0x1.4dp+0"),
    hf!("0x1.4cp+0"),
    hf!("0x1.4b8p+0"),
    hf!("0x1.4a8p+0"),
    hf!("0x1.4ap+0"),
    hf!("0x1.49p+0"),
    hf!("0x1.48p+0"),
    hf!("0x1.478p+0"),
    hf!("0x1.468p+0"),
    hf!("0x1.458p+0"),
    hf!("0x1.45p+0"),
    hf!("0x1.44p+0"),
    hf!("0x1.43p+0"),
    hf!("0x1.428p+0"),
    hf!("0x1.418p+0"),
    hf!("0x1.41p+0"),
    hf!("0x1.4p+0"),
    hf!("0x1.3f8p+0"),
    hf!("0x1.3e8p+0"),
    hf!("0x1.3ep+0"),
    hf!("0x1.3dp+0"),
    hf!("0x1.3cp+0"),
    hf!("0x1.3b8p+0"),
    hf!("0x1.3a8p+0"),
    hf!("0x1.3ap+0"),
    hf!("0x1.39p+0"),
    hf!("0x1.388p+0"),
    hf!("0x1.378p+0"),
    hf!("0x1.37p+0"),
    hf!("0x1.36p+0"),
    hf!("0x1.358p+0"),
    hf!("0x1.35p+0"),
    hf!("0x1.34p+0"),
    hf!("0x1.338p+0"),
    hf!("0x1.328p+0"),
    hf!("0x1.32p+0"),
    hf!("0x1.31p+0"),
    hf!("0x1.308p+0"),
    hf!("0x1.3p+0"),
    hf!("0x1.2fp+0"),
    hf!("0x1.2e8p+0"),
    hf!("0x1.2d8p+0"),
    hf!("0x1.2dp+0"),
    hf!("0x1.2c8p+0"),
    hf!("0x1.2b8p+0"),
    hf!("0x1.2bp+0"),
    hf!("0x1.2ap+0"),
    hf!("0x1.298p+0"),
    hf!("0x1.29p+0"),
    hf!("0x1.28p+0"),
    hf!("0x1.278p+0"),
    hf!("0x1.27p+0"),
    hf!("0x1.26p+0"),
    hf!("0x1.258p+0"),
    hf!("0x1.25p+0"),
    hf!("0x1.24p+0"),
    hf!("0x1.238p+0"),
    hf!("0x1.23p+0"),
    hf!("0x1.228p+0"),
    hf!("0x1.218p+0"),
    hf!("0x1.21p+0"),
    hf!("0x1.208p+0"),
    hf!("0x1.2p+0"),
    hf!("0x1.1fp+0"),
    hf!("0x1.1e8p+0"),
    hf!("0x1.1ep+0"),
    hf!("0x1.1dp+0"),
    hf!("0x1.1c8p+0"),
    hf!("0x1.1cp+0"),
    hf!("0x1.1b8p+0"),
    hf!("0x1.1bp+0"),
    hf!("0x1.1ap+0"),
    hf!("0x1.198p+0"),
    hf!("0x1.19p+0"),
    hf!("0x1.188p+0"),
    hf!("0x1.18p+0"),
    hf!("0x1.17p+0"),
    hf!("0x1.168p+0"),
    hf!("0x1.16p+0"),
    hf!("0x1.158p+0"),
    hf!("0x1.15p+0"),
    hf!("0x1.14p+0"),
    hf!("0x1.138p+0"),
    hf!("0x1.13p+0"),
    hf!("0x1.128p+0"),
    hf!("0x1.12p+0"),
    hf!("0x1.118p+0"),
    hf!("0x1.11p+0"),
    hf!("0x1.1p+0"),
    hf!("0x1.0f8p+0"),
    hf!("0x1.0fp+0"),
    hf!("0x1.0e8p+0"),
    hf!("0x1.0ep+0"),
    hf!("0x1.0d8p+0"),
    hf!("0x1.0dp+0"),
    hf!("0x1.0c8p+0"),
    hf!("0x1.0cp+0"),
    hf!("0x1.0bp+0"),
    hf!("0x1.0a8p+0"),
    hf!("0x1.0ap+0"),
    hf!("0x1.098p+0"),
    hf!("0x1.09p+0"),
    hf!("0x1.088p+0"),
    hf!("0x1.08p+0"),
    hf!("0x1.078p+0"),
    hf!("0x1.07p+0"),
    hf!("0x1.068p+0"),
    hf!("0x1.06p+0"),
    hf!("0x1.058p+0"),
    hf!("0x1.05p+0"),
    hf!("0x1.048p+0"),
    hf!("0x1.04p+0"),
    hf!("0x1.038p+0"),
    hf!("0x1.03p+0"),
    hf!("0x1.028p+0"),
    hf!("0x1.02p+0"),
    hf!("0x1.018p+0"),
    hf!("0x1.01p+0"),
    hf!("0x1.008p+0"),
    hf!("0x1.ff8p-1"),
    hf!("0x1.fe8p-1"),
    hf!("0x1.fd8p-1"),
    hf!("0x1.fc8p-1"),
    hf!("0x1.fb8p-1"),
    hf!("0x1.fa8p-1"),
    hf!("0x1.f98p-1"),
    hf!("0x1.f88p-1"),
    hf!("0x1.f78p-1"),
    hf!("0x1.f68p-1"),
    hf!("0x1.f58p-1"),
    hf!("0x1.f5p-1"),
    hf!("0x1.f4p-1"),
    hf!("0x1.f3p-1"),
    hf!("0x1.f2p-1"),
    hf!("0x1.f1p-1"),
    hf!("0x1.fp-1"),
    hf!("0x1.efp-1"),
    hf!("0x1.eep-1"),
    hf!("0x1.edp-1"),
    hf!("0x1.ec8p-1"),
    hf!("0x1.eb8p-1"),
    hf!("0x1.ea8p-1"),
    hf!("0x1.e98p-1"),
    hf!("0x1.e88p-1"),
    hf!("0x1.e78p-1"),
    hf!("0x1.e7p-1"),
    hf!("0x1.e6p-1"),
    hf!("0x1.e5p-1"),
    hf!("0x1.e4p-1"),
    hf!("0x1.e3p-1"),
    hf!("0x1.e28p-1"),
    hf!("0x1.e18p-1"),
    hf!("0x1.e08p-1"),
    hf!("0x1.df8p-1"),
    hf!("0x1.dfp-1"),
    hf!("0x1.dep-1"),
    hf!("0x1.ddp-1"),
    hf!("0x1.dcp-1"),
    hf!("0x1.db8p-1"),
    hf!("0x1.da8p-1"),
    hf!("0x1.d98p-1"),
    hf!("0x1.d9p-1"),
    hf!("0x1.d8p-1"),
    hf!("0x1.d7p-1"),
    hf!("0x1.d6p-1"),
    hf!("0x1.d58p-1"),
    hf!("0x1.d48p-1"),
    hf!("0x1.d38p-1"),
    hf!("0x1.d3p-1"),
    hf!("0x1.d2p-1"),
    hf!("0x1.d1p-1"),
    hf!("0x1.d08p-1"),
    hf!("0x1.cf8p-1"),
    hf!("0x1.ce8p-1"),
    hf!("0x1.cep-1"),
    hf!("0x1.cdp-1"),
    hf!("0x1.cc8p-1"),
    hf!("0x1.cb8p-1"),
    hf!("0x1.ca8p-1"),
    hf!("0x1.cap-1"),
    hf!("0x1.c9p-1"),
    hf!("0x1.c88p-1"),
    hf!("0x1.c78p-1"),
    hf!("0x1.c68p-1"),
    hf!("0x1.c6p-1"),
    hf!("0x1.c5p-1"),
    hf!("0x1.c48p-1"),
    hf!("0x1.c38p-1"),
    hf!("0x1.c3p-1"),
    hf!("0x1.c2p-1"),
    hf!("0x1.c18p-1"),
    hf!("0x1.c08p-1"),
    hf!("0x1.bf8p-1"),
    hf!("0x1.bfp-1"),
    hf!("0x1.bep-1"),
    hf!("0x1.bd8p-1"),
    hf!("0x1.bc8p-1"),
    hf!("0x1.bcp-1"),
    hf!("0x1.bbp-1"),
    hf!("0x1.ba8p-1"),
    hf!("0x1.b98p-1"),
    hf!("0x1.b9p-1"),
    hf!("0x1.b8p-1"),
    hf!("0x1.b78p-1"),
    hf!("0x1.b68p-1"),
    hf!("0x1.b6p-1"),
    hf!("0x1.b58p-1"),
    hf!("0x1.b48p-1"),
    hf!("0x1.b4p-1"),
    hf!("0x1.b3p-1"),
    hf!("0x1.b28p-1"),
    hf!("0x1.b18p-1"),
    hf!("0x1.b1p-1"),
    hf!("0x1.bp-1"),
    hf!("0x1.af8p-1"),
    hf!("0x1.afp-1"),
    hf!("0x1.aep-1"),
    hf!("0x1.ad8p-1"),
    hf!("0x1.ac8p-1"),
    hf!("0x1.acp-1"),
    hf!("0x1.ab8p-1"),
    hf!("0x1.aa8p-1"),
    hf!("0x1.aap-1"),
    hf!("0x1.a9p-1"),
    hf!("0x1.a88p-1"),
    hf!("0x1.a8p-1"),
    hf!("0x1.a7p-1"),
    hf!("0x1.a68p-1"),
    hf!("0x1.a6p-1"),
    hf!("0x1.a5p-1"),
    hf!("0x1.a48p-1"),
    hf!("0x1.a4p-1"),
    hf!("0x1.a3p-1"),
    hf!("0x1.a28p-1"),
    hf!("0x1.a2p-1"),
    hf!("0x1.a1p-1"),
    hf!("0x1.a08p-1"),
    hf!("0x1.ap-1"),
    hf!("0x1.9fp-1"),
    hf!("0x1.9e8p-1"),
    hf!("0x1.9ep-1"),
    hf!("0x1.9dp-1"),
    hf!("0x1.9c8p-1"),
    hf!("0x1.9cp-1"),
    hf!("0x1.9bp-1"),
    hf!("0x1.9a8p-1"),
    hf!("0x1.9ap-1"),
    hf!("0x1.998p-1"),
    hf!("0x1.988p-1"),
    hf!("0x1.98p-1"),
    hf!("0x1.978p-1"),
    hf!("0x1.968p-1"),
    hf!("0x1.96p-1"),
    hf!("0x1.958p-1"),
    hf!("0x1.95p-1"),
    hf!("0x1.94p-1"),
    hf!("0x1.938p-1"),
    hf!("0x1.93p-1"),
    hf!("0x1.928p-1"),
    hf!("0x1.92p-1"),
    hf!("0x1.91p-1"),
    hf!("0x1.908p-1"),
    hf!("0x1.9p-1"),
    hf!("0x1.8f8p-1"),
    hf!("0x1.8e8p-1"),
    hf!("0x1.8ep-1"),
    hf!("0x1.8d8p-1"),
    hf!("0x1.8dp-1"),
    hf!("0x1.8c8p-1"),
    hf!("0x1.8b8p-1"),
    hf!("0x1.8bp-1"),
    hf!("0x1.8a8p-1"),
    hf!("0x1.8ap-1"),
    hf!("0x1.898p-1"),
    hf!("0x1.888p-1"),
    hf!("0x1.88p-1"),
    hf!("0x1.878p-1"),
    hf!("0x1.87p-1"),
    hf!("0x1.868p-1"),
    hf!("0x1.86p-1"),
    hf!("0x1.85p-1"),
    hf!("0x1.848p-1"),
    hf!("0x1.84p-1"),
    hf!("0x1.838p-1"),
    hf!("0x1.83p-1"),
    hf!("0x1.828p-1"),
    hf!("0x1.82p-1"),
    hf!("0x1.81p-1"),
    hf!("0x1.808p-1"),
    hf!("0x1.8p-1"),
    hf!("0x1.7f8p-1"),
    hf!("0x1.7fp-1"),
    hf!("0x1.7e8p-1"),
    hf!("0x1.7ep-1"),
    hf!("0x1.7d8p-1"),
    hf!("0x1.7c8p-1"),
    hf!("0x1.7cp-1"),
    hf!("0x1.7b8p-1"),
    hf!("0x1.7bp-1"),
    hf!("0x1.7a8p-1"),
    hf!("0x1.7ap-1"),
    hf!("0x1.798p-1"),
    hf!("0x1.79p-1"),
    hf!("0x1.788p-1"),
    hf!("0x1.78p-1"),
    hf!("0x1.778p-1"),
    hf!("0x1.77p-1"),
    hf!("0x1.76p-1"),
    hf!("0x1.758p-1"),
    hf!("0x1.75p-1"),
    hf!("0x1.748p-1"),
    hf!("0x1.74p-1"),
    hf!("0x1.738p-1"),
    hf!("0x1.73p-1"),
    hf!("0x1.728p-1"),
    hf!("0x1.72p-1"),
    hf!("0x1.718p-1"),
    hf!("0x1.71p-1"),
    hf!("0x1.708p-1"),
    hf!("0x1.7p-1"),
    hf!("0x1.6f8p-1"),
    hf!("0x1.6fp-1"),
    hf!("0x1.6e8p-1"),
    hf!("0x1.6ep-1"),
    hf!("0x1.6d8p-1"),
    hf!("0x1.6dp-1"),
    hf!("0x1.6c8p-1"),
    hf!("0x1.6cp-1"),
    hf!("0x1.6b8p-1"),
    hf!("0x1.6bp-1"),
    hf!("0x1.6a8p-1"),
    hf!("0x1.6ap-1"),
];
const LOG10_LOG_INV: [[f64; 2]; 363] = [
    [hf!("-0x1.615ddb4becp-2"), hf!("-0x1.3c7ca90bc04b2p-46")],
    [hf!("-0x1.5e87b20c29p-2"), hf!("-0x1.527d18f7738fap-44")],
    [hf!("-0x1.5baf846aa2p-2"), hf!("0x1.39ae8f873fa41p-44")],
    [hf!("-0x1.58d54f86ep-2"), hf!("-0x1.791f30a795215p-45")],
    [hf!("-0x1.55f9107a44p-2"), hf!("0x1.1e64778df4a62p-46")],
    [hf!("-0x1.531ac457eep-2"), hf!("-0x1.df83b7d931501p-44")],
    [hf!("-0x1.503a682cb2p-2"), hf!("0x1.a68c8f16f9b5dp-45")],
    [hf!("-0x1.4ec97326p-2"), hf!("-0x1.34d7aaf04d104p-45")],
    [hf!("-0x1.4be5f95778p-2"), hf!("0x1.d7c92cd9ad824p-44")],
    [hf!("-0x1.4900680401p-2"), hf!("0x1.8bccffe1a0f8cp-44")],
    [hf!("-0x1.4618bc21c6p-2"), hf!("0x1.3d82f484c84ccp-46")],
    [hf!("-0x1.432ef2a04fp-2"), hf!("0x1.fb129931715adp-44")],
    [hf!("-0x1.404308686ap-2"), hf!("-0x1.f8ef43049f7d3p-44")],
    [hf!("-0x1.3d54fa5c1fp-2"), hf!("-0x1.c3e1cd9a395e3p-44")],
    [hf!("-0x1.3a64c55694p-2"), hf!("-0x1.7a71cbcd735dp-44")],
    [hf!("-0x1.3772662bfep-2"), hf!("0x1.e9436ac53b023p-44")],
    [hf!("-0x1.35f865c933p-2"), hf!("0x1.b07de4ea1a54ap-44")],
    [hf!("-0x1.3302c16586p-2"), hf!("-0x1.6217dc2a3e08bp-44")],
    [hf!("-0x1.300aead063p-2"), hf!("-0x1.42f568b75fcacp-44")],
    [hf!("-0x1.2d10dec508p-2"), hf!("-0x1.60c61f7088353p-44")],
    [hf!("-0x1.2a1499f763p-2"), hf!("0x1.0dbbf51f3aadcp-44")],
    [hf!("-0x1.2895a13de8p-2"), hf!("-0x1.a8d7ad24c13fp-44")],
    [hf!("-0x1.2596010df7p-2"), hf!("-0x1.8e7bc224ea3e3p-44")],
    [hf!("-0x1.22941fbcf8p-2"), hf!("0x1.a6976f5eb0963p-44")],
    [hf!("-0x1.1f8ff9e48ap-2"), hf!("-0x1.7946c040cbe77p-45")],
    [hf!("-0x1.1c898c169ap-2"), hf!("0x1.81410e5c62affp-44")],
    [hf!("-0x1.1b05791f08p-2"), hf!("0x1.2dd466dc55e2dp-44")],
    [hf!("-0x1.17fb98e151p-2"), hf!("0x1.a8a8ba74a2684p-44")],
    [hf!("-0x1.14ef67f887p-2"), hf!("0x1.e97a65dfc9794p-44")],
    [hf!("-0x1.136870293bp-2"), hf!("0x1.d3e8499d67123p-44")],
    [hf!("-0x1.1058bf9ae5p-2"), hf!("0x1.4ab9d817d52cdp-44")],
    [hf!("-0x1.0d46b579abp-2"), hf!("-0x1.d2c81f640e1e6p-44")],
    [hf!("-0x1.0a324e2739p-2"), hf!("-0x1.c6bee7ef4030ep-47")],
    [hf!("-0x1.08a73667c5p-2"), hf!("-0x1.ebc1d40c5a329p-44")],
    [hf!("-0x1.058f3c703fp-2"), hf!("0x1.0e866bcd236adp-44")],
    [hf!("-0x1.0402594b4dp-2"), hf!("-0x1.036b89ef42d7fp-48")],
    [hf!("-0x1.00e6c45ad5p-2"), hf!("-0x1.cc68d52e01203p-50")],
    [hf!("-0x1.fb9186d5e4p-3"), hf!("0x1.d572aab993c87p-47")],
    [hf!("-0x1.f871b28956p-3"), hf!("0x1.f75fd6a526efep-44")],
    [hf!("-0x1.f22e5e72f2p-3"), hf!("0x1.f454f1417e41fp-44")],
    [hf!("-0x1.ebe61f4dd8p-3"), hf!("0x1.3d45330fdca4dp-45")],
    [hf!("-0x1.e8c0252aa6p-3"), hf!("0x1.6805b80e8e6ffp-45")],
    [hf!("-0x1.e27076e2bp-3"), hf!("0x1.a342c2af0003cp-44")],
    [hf!("-0x1.dc1bca0abep-3"), hf!("-0x1.8fac1a628ccc6p-44")],
    [hf!("-0x1.d8ef91af32p-3"), hf!("0x1.5105fc364c784p-46")],
    [hf!("-0x1.d293581b6cp-3"), hf!("0x1.83270128aaa5fp-44")],
    [hf!("-0x1.cf6354e09cp-3"), hf!("-0x1.771239a07d55bp-45")],
    [hf!("-0x1.c8ff7c79aap-3"), hf!("0x1.7794f689f8434p-45")],
    [hf!("-0x1.c5cba543aep-3"), hf!("-0x1.0929decb454fcp-45")],
    [hf!("-0x1.bf601bb0e4p-3"), hf!("-0x1.386a947c378b5p-45")],
    [hf!("-0x1.bc286742d8p-3"), hf!("-0x1.9ac53f39d121cp-44")],
    [hf!("-0x1.b5b519e8fcp-3"), hf!("0x1.4b722ec011f31p-44")],
    [hf!("-0x1.af3c94e80cp-3"), hf!("0x1.a4e633fcd9066p-52")],
    [hf!("-0x1.abfe5ae462p-3"), hf!("0x1.b68f5395f139dp-44")],
    [hf!("-0x1.a57df28244p-3"), hf!("-0x1.b99c8ca1d9abbp-44")],
    [hf!("-0x1.a23bc1fe2cp-3"), hf!("0x1.539cd91dc9f0bp-44")],
    [hf!("-0x1.9bb362e7ep-3"), hf!("0x1.1f2a8a1ce0ffcp-45")],
    [hf!("-0x1.986d322818p-3"), hf!("-0x1.93b564dd44p-48")],
    [hf!("-0x1.91dcc8c34p-3"), hf!("-0x1.7bc6abddeff46p-44")],
    [hf!("-0x1.8e928de886p-3"), hf!("-0x1.a8154b13d72d5p-44")],
    [hf!("-0x1.87fa06520cp-3"), hf!("-0x1.22120401202fcp-44")],
    [hf!("-0x1.84abb75866p-3"), hf!("0x1.d8daadf4e2bd2p-44")],
    [hf!("-0x1.815c0a1436p-3"), hf!("0x1.02a52f9201ce8p-44")],
    [hf!("-0x1.7ab890210ep-3"), hf!("0x1.bdb9072534a58p-45")],
    [hf!("-0x1.7764c128f2p-3"), hf!("-0x1.274903479e3d1p-47")],
    [hf!("-0x1.70b8f97a1ap-3"), hf!("-0x1.4ea64f6a95befp-44")],
    [hf!("-0x1.6d60fe719ep-3"), hf!("0x1.bc6e557134767p-44")],
    [hf!("-0x1.66acd4272ap-3"), hf!("-0x1.aa1bdbfc6c785p-44")],
    [hf!("-0x1.6350a28aaap-3"), hf!("-0x1.d5ec0ab8163afp-45")],
    [hf!("-0x1.5ff3070a7ap-3"), hf!("0x1.8586f183bebf2p-44")],
    [hf!("-0x1.59338d9982p-3"), hf!("-0x1.0ba68b7555d4ap-48")],
    [hf!("-0x1.55d1ad4232p-3"), hf!("-0x1.add94dda647e8p-44")],
    [hf!("-0x1.4f099f4a24p-3"), hf!("0x1.e9bf2fafeaf27p-44")],
    [hf!("-0x1.4ba36f39a6p-3"), hf!("0x1.4354bb3f219e5p-44")],
    [hf!("-0x1.483bccce6ep-3"), hf!("-0x1.eea52723f6369p-46")],
    [hf!("-0x1.41682bf728p-3"), hf!("0x1.10047081f849dp-45")],
    [hf!("-0x1.3dfc2b0eccp-3"), hf!("-0x1.8a72a62b8c13fp-45")],
    [hf!("-0x1.371fc201e8p-3"), hf!("-0x1.ee8779b2d8abcp-44")],
    [hf!("-0x1.33af57577p-3"), hf!("-0x1.c9ecca2fe72a5p-44")],
    [hf!("-0x1.303d718e48p-3"), hf!("0x1.680b5ce3ecb05p-50")],
    [hf!("-0x1.29552f82p-3"), hf!("0x1.5b967f4471dfcp-44")],
    [hf!("-0x1.25ded0abc6p-3"), hf!("-0x1.5a3854f176449p-44")],
    [hf!("-0x1.2266f190a6p-3"), hf!("0x1.4d20ab840e7f6p-45")],
    [hf!("-0x1.1b72ad52f6p-3"), hf!("-0x1.e80a41811a396p-45")],
    [hf!("-0x1.17f6458fcap-3"), hf!("-0x1.843fad093c8dcp-45")],
    [hf!("-0x1.1478584674p-3"), hf!("-0x1.563451027c75p-46")],
    [hf!("-0x1.0d77e7cd08p-3"), hf!("-0x1.cb2cd2ee2f482p-44")],
    [hf!("-0x1.09f561ee72p-3"), hf!("0x1.8f3057157d1a8p-45")],
    [hf!("-0x1.0671512ca6p-3"), hf!("0x1.a47579cdc0a3dp-45")],
    [hf!("-0x1.02ebb42bf4p-3"), hf!("0x1.5a8fa5ce00e5dp-46")],
    [hf!("-0x1.f7b79fec38p-4"), hf!("0x1.10987e897ed01p-47")],
    [hf!("-0x1.f0a30c0118p-4"), hf!("0x1.d599e83368e91p-44")],
    [hf!("-0x1.e98b54967p-4"), hf!("-0x1.4677489c50e97p-44")],
    [hf!("-0x1.e27076e2bp-4"), hf!("0x1.a342c2af0003cp-45")],
    [hf!("-0x1.d4313d66ccp-4"), hf!("0x1.9454379135713p-45")],
    [hf!("-0x1.cd0cdbf8cp-4"), hf!("-0x1.3e14db50dd743p-44")],
    [hf!("-0x1.c5e548f5bcp-4"), hf!("-0x1.d0c57585fbe06p-46")],
    [hf!("-0x1.b78c82bb1p-4"), hf!("0x1.25ef7bc3987e7p-44")],
    [hf!("-0x1.b05b49bee4p-4"), hf!("-0x1.ff22c18f84a5ep-47")],
    [hf!("-0x1.a926d3a4acp-4"), hf!("-0x1.563650bd22a9cp-44")],
    [hf!("-0x1.a1ef1d806p-4"), hf!("-0x1.cd4176df97bcbp-44")],
    [hf!("-0x1.9ab4246204p-4"), hf!("0x1.8a64826787061p-45")],
    [hf!("-0x1.8c345d6318p-4"), hf!("-0x1.b20f5acb42a66p-44")],
    [hf!("-0x1.84ef898e84p-4"), hf!("0x1.7d5cd246977c9p-44")],
    [hf!("-0x1.7da766d7bp-4"), hf!("-0x1.2cc844480c89bp-44")],
    [hf!("-0x1.765bf23a6cp-4"), hf!("0x1.ecbc035c4256ap-48")],
    [hf!("-0x1.6f0d28ae58p-4"), hf!("0x1.4b4641b664613p-44")],
    [hf!("-0x1.60658a9374p-4"), hf!("-0x1.0c3b1dee9c4f8p-44")],
    [hf!("-0x1.590cafdfp-4"), hf!("-0x1.c284f5722abaap-44")],
    [hf!("-0x1.51b073f06p-4"), hf!("-0x1.83f69278e686ap-44")],
    [hf!("-0x1.4a50d3aa1cp-4"), hf!("0x1.f7fe1308973e2p-45")],
    [hf!("-0x1.42edcbea64p-4"), hf!("-0x1.bc0eeea7c9acdp-46")],
    [hf!("-0x1.341d7961bcp-4"), hf!("-0x1.1d0929983761p-44")],
    [hf!("-0x1.2cb0283f5cp-4"), hf!("-0x1.e1ee2ca657021p-44")],
    [hf!("-0x1.253f62f0ap-4"), hf!("-0x1.416f8fb69a701p-44")],
    [hf!("-0x1.1dcb263dbp-4"), hf!("-0x1.9444f5e9e8981p-44")],
    [hf!("-0x1.16536eea38p-4"), hf!("0x1.47c5e768fa309p-46")],
    [hf!("-0x1.0ed839b554p-4"), hf!("0x1.901f46d48abb4p-44")],
    [hf!("-0x1.075983599p-4"), hf!("0x1.b8ecfe4b59987p-44")],
    [hf!("-0x1.f0a30c0118p-5"), hf!("0x1.d599e83368e91p-45")],
    [hf!("-0x1.e19070c278p-5"), hf!("0x1.fea4664629e86p-45")],
    [hf!("-0x1.d276b8adbp-5"), hf!("-0x1.6a423c78a64bp-46")],
    [hf!("-0x1.c355dd092p-5"), hf!("-0x1.f2ccc9abf8388p-45")],
    [hf!("-0x1.b42dd71198p-5"), hf!("0x1.c827ae5d6704cp-46")],
    [hf!("-0x1.a4fe9ffa4p-5"), hf!("0x1.6e584a0402925p-44")],
    [hf!("-0x1.95c830ec9p-5"), hf!("0x1.c148297c5feb8p-45")],
    [hf!("-0x1.868a83084p-5"), hf!("0x1.2623a134ac693p-46")],
    [hf!("-0x1.77458f633p-5"), hf!("0x1.181dce586af09p-44")],
    [hf!("-0x1.58a5bafc9p-5"), hf!("0x1.b2b739570ad39p-45")],
    [hf!("-0x1.494acc34d8p-5"), hf!("-0x1.11c78a56fd247p-45")],
    [hf!("-0x1.39e87b9fe8p-5"), hf!("-0x1.eafd480ad9015p-44")],
    [hf!("-0x1.2a7ec2215p-5"), hf!("0x1.78ce77a9163fep-45")],
    [hf!("-0x1.1b0d98924p-5"), hf!("0x1.3401e9ae889bbp-44")],
    [hf!("-0x1.0b94f7c198p-5"), hf!("0x1.e89896f022783p-45")],
    [hf!("-0x1.f829b0e78p-6"), hf!("-0x1.980267c7e09e4p-45")],
    [hf!("-0x1.d91a66c54p-6"), hf!("-0x1.e61f1658cfb9ap-45")],
    [hf!("-0x1.b9fc027bp-6"), hf!("0x1.b9a010ae6922ap-44")],
    [hf!("-0x1.9ace7551dp-6"), hf!("0x1.d75d97ec7c41p-45")],
    [hf!("-0x1.7b91b07d6p-6"), hf!("0x1.3b955b602ace4p-44")],
    [hf!("-0x1.5c45a51b9p-6"), hf!("0x1.63bb6216d87d8p-45")],
    [hf!("-0x1.3cea44347p-6"), hf!("0x1.6a2c432d6a40bp-44")],
    [hf!("-0x1.1d7f7eb9fp-6"), hf!("0x1.4193a83fcc7a6p-46")],
    [hf!("-0x1.fc0a8b0fcp-7"), hf!("-0x1.f1e7cf6d3a69cp-50")],
    [hf!("-0x1.bcf712c74p-7"), hf!("-0x1.c25e097bd9771p-46")],
    [hf!("-0x1.7dc475f82p-7"), hf!("0x1.eb1245b5da1f5p-44")],
    [hf!("-0x1.3e7295d26p-7"), hf!("0x1.609c1ff29a114p-45")],
    [hf!("-0x1.fe02a6b1p-8"), hf!("-0x1.9e23f0dda40e4p-46")],
    [hf!("-0x1.7ee11ebd8p-8"), hf!("-0x1.749d3c2d23a07p-47")],
    [hf!("-0x1.ff00aa2bp-9"), hf!("-0x1.0bc04a086b56ap-45")],
    [hf!("-0x1.ff802a9bp-10"), hf!("0x1.3bc661d61c5ebp-44")],
    [hf!("0x1.00200556p-10"), hf!("0x1.56224cd5f35f8p-44")],
    [hf!("0x1.809048288p-9"), hf!("0x1.85c0696a70c0cp-45")],
    [hf!("0x1.40c8a7478p-8"), hf!("0x1.e3871df070002p-46")],
    [hf!("0x1.c189cbb1p-8"), hf!("-0x1.d80551258856p-44")],
    [hf!("0x1.2145e939ep-7"), hf!("0x1.e3d1238c4eap-44")],
    [hf!("0x1.61e77e8b6p-7"), hf!("-0x1.8073eeaf8eaf3p-44")],
    [hf!("0x1.a2a9c6c18p-7"), hf!("-0x1.f73bc4d6d3472p-44")],
    [hf!("0x1.e38ce3034p-7"), hf!("-0x1.9de88a3da281ap-44")],
    [hf!("0x1.12487a55p-6"), hf!("0x1.fdbe5fed4b393p-44")],
    [hf!("0x1.32db0ea13p-6"), hf!("0x1.710cb130895fcp-45")],
    [hf!("0x1.537e3f45fp-6"), hf!("0x1.ab259d2d7f253p-45")],
    [hf!("0x1.63d617869p-6"), hf!("0x1.7abf389596542p-47")],
    [hf!("0x1.8492528c9p-6"), hf!("-0x1.aa0ba325a0c34p-45")],
    [hf!("0x1.a55f548c6p-6"), hf!("-0x1.de0709f2d03c9p-45")],
    [hf!("0x1.c63d2ec15p-6"), hf!("-0x1.5439ce030a687p-44")],
    [hf!("0x1.e72bf2814p-6"), hf!("-0x1.8d75149774d47p-45")],
    [hf!("0x1.0415d89e78p-5"), hf!("-0x1.dddc7f461c516p-44")],
    [hf!("0x1.149e3e4008p-5"), hf!("-0x1.2b98a9a4168fdp-44")],
    [hf!("0x1.252f32f8dp-5"), hf!("0x1.83e9ae021b67bp-45")],
    [hf!("0x1.35c8bfaa1p-5"), hf!("0x1.8357d5ef9eb35p-44")],
    [hf!("0x1.3e18c1ca08p-5"), hf!("0x1.748ed3f6e378ep-44")],
    [hf!("0x1.4ebf4334ap-5"), hf!("-0x1.d9150f73be773p-45")],
    [hf!("0x1.5f6e73079p-5"), hf!("-0x1.0485a8012494cp-45")],
    [hf!("0x1.70265a551p-5"), hf!("-0x1.888df11fd5ce7p-45")],
    [hf!("0x1.80e7023d9p-5"), hf!("-0x1.99dc16f28bf45p-44")],
    [hf!("0x1.91b073efd8p-5"), hf!("-0x1.9d7c53f76ca96p-46")],
    [hf!("0x1.9a187b574p-5"), hf!("-0x1.0c22e4ec4d90dp-44")],
    [hf!("0x1.aaef2d0fbp-5"), hf!("0x1.0fc1a353bb42ep-45")],
    [hf!("0x1.bbcebfc69p-5"), hf!("-0x1.7bf868c317c2ap-46")],
    [hf!("0x1.ccb73cddd8p-5"), hf!("0x1.965c36e09f5fep-44")],
    [hf!("0x1.dda8adc68p-5"), hf!("-0x1.1b1ac64d9e42fp-45")],
    [hf!("0x1.e624c4a0b8p-5"), hf!("-0x1.0f25c74676689p-44")],
    [hf!("0x1.f723b518p-5"), hf!("-0x1.d6eb0dd5610d3p-44")],
    [hf!("0x1.0415d89e74p-4"), hf!("0x1.111c05cf1d753p-46")],
    [hf!("0x1.0c9e615ac4p-4"), hf!("0x1.c2da80974d976p-45")],
    [hf!("0x1.10e45b3cbp-4"), hf!("-0x1.7cf69284a3465p-44")],
    [hf!("0x1.1973bd1464p-4"), hf!("0x1.566d154f930b3p-44")],
    [hf!("0x1.2207b5c784p-4"), hf!("0x1.49d8cfc10c7bfp-44")],
    [hf!("0x1.2aa04a447p-4"), hf!("0x1.7a48ba8b1cb41p-44")],
    [hf!("0x1.2eee507b4p-4"), hf!("0x1.8081edd77c86p-47")],
    [hf!("0x1.378dd7f748p-4"), hf!("0x1.7141128f1facap-44")],
    [hf!("0x1.403207b414p-4"), hf!("0x1.6fd84aa8157cp-45")],
    [hf!("0x1.4485e03dbcp-4"), hf!("0x1.fad46e8d26ab7p-44")],
    [hf!("0x1.4d3115d208p-4"), hf!("-0x1.53a2582f4e1efp-48")],
    [hf!("0x1.55e10050ep-4"), hf!("0x1.c1d740c53c72ep-47")],
    [hf!("0x1.5e95a4d978p-4"), hf!("0x1.1cb7ce1d17171p-44")],
    [hf!("0x1.62f1be7d78p-4"), hf!("-0x1.179957ed63c4ep-45")],
    [hf!("0x1.6bad83c188p-4"), hf!("0x1.daf3cc08926aep-47")],
    [hf!("0x1.746e100228p-4"), hf!("-0x1.126d16e1e21d2p-44")],
    [hf!("0x1.78d02263d8p-4"), hf!("0x1.69b5794b69fb7p-47")],
    [hf!("0x1.8197e2f41p-4"), hf!("-0x1.c0fe460d20041p-44")],
    [hf!("0x1.8a6477a91cp-4"), hf!("0x1.c28c0af9bd6dfp-44")],
    [hf!("0x1.8ecc933aecp-4"), hf!("-0x1.22f39be67f7aap-45")],
    [hf!("0x1.97a07024ccp-4"), hf!("-0x1.8bcc1732093cep-48")],
    [hf!("0x1.a0792e9278p-4"), hf!("-0x1.a9ce6c9ad51bfp-47")],
    [hf!("0x1.a4e7640b1cp-4"), hf!("-0x1.e42b6b94407c8p-47")],
    [hf!("0x1.adc77ee5bp-4"), hf!("-0x1.573b209c31904p-44")],
    [hf!("0x1.b23965a53p-4"), hf!("-0x1.ff64eea137079p-49")],
    [hf!("0x1.bb20e936d8p-4"), hf!("-0x1.68ba835459b8ep-44")],
    [hf!("0x1.c40d6425a4p-4"), hf!("0x1.cb1121d1930ddp-44")],
    [hf!("0x1.c885801bc4p-4"), hf!("0x1.646d1c65aacd3p-45")],
    [hf!("0x1.d179788218p-4"), hf!("0x1.36433b5efbeedp-44")],
    [hf!("0x1.d5f556592p-4"), hf!("0x1.0e239cc185469p-44")],
    [hf!("0x1.def0d8d468p-4"), hf!("-0x1.24750412e9a74p-44")],
    [hf!("0x1.e7f1691a34p-4"), hf!("-0x1.2c1c59bc77bfap-44")],
    [hf!("0x1.ec739830ap-4"), hf!("0x1.11fcba80cdd1p-44")],
    [hf!("0x1.f57bc7d9p-4"), hf!("0x1.76a6c9ea8b04ep-46")],
    [hf!("0x1.fa01c9db58p-4"), hf!("-0x1.8f351fa48a73p-47")],
    [hf!("0x1.0188d2ecf6p-3"), hf!("0x1.3f9651cff9dfep-47")],
    [hf!("0x1.03cdc0a51ep-3"), hf!("0x1.81a9cf169fc5cp-44")],
    [hf!("0x1.08598b59e4p-3"), hf!("-0x1.7e5dd7009902cp-45")],
    [hf!("0x1.0aa0691268p-3"), hf!("-0x1.45519d7032129p-44")],
    [hf!("0x1.0f301717dp-3"), hf!("-0x1.e09b441ae86c5p-44")],
    [hf!("0x1.13c2605c3ap-3"), hf!("-0x1.cf5fdd94f6509p-45")],
    [hf!("0x1.160c8024b2p-3"), hf!("0x1.ec2d2a9009e3dp-45")],
    [hf!("0x1.1aa2b7e24p-3"), hf!("-0x1.1ac38dde3b366p-44")],
    [hf!("0x1.1ceed09854p-3"), hf!("-0x1.15c1c39192af9p-44")],
    [hf!("0x1.2188fd9808p-3"), hf!("-0x1.b3a1e7f50c701p-44")],
    [hf!("0x1.23d712a49cp-3"), hf!("0x1.00d238fd3df5cp-46")],
    [hf!("0x1.28753bc11ap-3"), hf!("0x1.7494e359302e6p-44")],
    [hf!("0x1.2ac55095f6p-3"), hf!("-0x1.d3466d0c6c8a8p-46")],
    [hf!("0x1.2f677cbbcp-3"), hf!("0x1.52b302160f40dp-44")],
    [hf!("0x1.31b994d3a4p-3"), hf!("0x1.f098ee3a5081p-44")],
    [hf!("0x1.365fcb015ap-3"), hf!("-0x1.fd3a0afb9691bp-44")],
    [hf!("0x1.38b3e9e028p-3"), hf!("-0x1.70ef0545c17f9p-44")],
    [hf!("0x1.3d5e3126bcp-3"), hf!("0x1.3fb2f85096c4bp-46")],
    [hf!("0x1.3fb45a5992p-3"), hf!("0x1.19713c0cae559p-44")],
    [hf!("0x1.420b32741p-3"), hf!("-0x1.16282c85a0884p-46")],
    [hf!("0x1.46baf0f9f6p-3"), hf!("-0x1.249cd0790841ap-46")],
    [hf!("0x1.4913d8333cp-3"), hf!("-0x1.53e43558124c4p-44")],
    [hf!("0x1.4dc7b897bcp-3"), hf!("0x1.c79b60ae1ff0fp-47")],
    [hf!("0x1.5022b292f6p-3"), hf!("0x1.48a05ff36a25bp-44")],
    [hf!("0x1.54dabc261p-3"), hf!("0x1.746fee5c8d0d8p-45")],
    [hf!("0x1.5737cc9018p-3"), hf!("0x1.9baa7a6b887f6p-44")],
    [hf!("0x1.5bf406b544p-3"), hf!("-0x1.27023eb68981cp-46")],
    [hf!("0x1.5e533144c2p-3"), hf!("-0x1.1ce0bf3b290eap-44")],
    [hf!("0x1.60b3100b0ap-3"), hf!("-0x1.71456c988f814p-44")],
    [hf!("0x1.6574ebe8c2p-3"), hf!("-0x1.98c1d34f0f462p-44")],
    [hf!("0x1.67d6e9d786p-3"), hf!("-0x1.11e8830a706d3p-44")],
    [hf!("0x1.6c9d07d204p-3"), hf!("-0x1.c73fafd9b2dcap-50")],
    [hf!("0x1.6f0128b756p-3"), hf!("0x1.577390d31ef0fp-44")],
    [hf!("0x1.716600c914p-3"), hf!("0x1.51b157cec3838p-49")],
    [hf!("0x1.7631d82936p-3"), hf!("-0x1.5e77dc7c5f3e1p-45")],
    [hf!("0x1.7898d85444p-3"), hf!("0x1.8e67be3dbaf3fp-44")],
    [hf!("0x1.7d6903caf6p-3"), hf!("-0x1.4c06b17c301d7p-45")],
    [hf!("0x1.7fd22ff59ap-3"), hf!("-0x1.58bebf457b7d2p-46")],
    [hf!("0x1.823c16551ap-3"), hf!("0x1.e0ddb9a631e83p-46")],
    [hf!("0x1.871213750ep-3"), hf!("0x1.328eb42f9af75p-44")],
    [hf!("0x1.897e2b17b2p-3"), hf!("-0x1.96b37380cbe9ep-45")],
    [hf!("0x1.8beafeb39p-3"), hf!("-0x1.73d54aae92cd1p-47")],
    [hf!("0x1.90c6db9fccp-3"), hf!("-0x1.935f57718d7cap-46")],
    [hf!("0x1.9335e5d594p-3"), hf!("0x1.3115c3abd47dap-44")],
    [hf!("0x1.95a5adcf7p-3"), hf!("0x1.7f22858a0ff6fp-47")],
    [hf!("0x1.9a8778debap-3"), hf!("0x1.470fa3efec39p-44")],
    [hf!("0x1.9cf97cdcep-3"), hf!("0x1.d862f10c414e3p-44")],
    [hf!("0x1.9f6c40708ap-3"), hf!("-0x1.337d94bcd3f43p-44")],
    [hf!("0x1.a454082e6ap-3"), hf!("0x1.60a77c81f7171p-44")],
    [hf!("0x1.a6c90d44b8p-3"), hf!("-0x1.f63b7f037b0c6p-44")],
    [hf!("0x1.a93ed3c8aep-3"), hf!("-0x1.8724350562169p-45")],
    [hf!("0x1.ae2ca6f672p-3"), hf!("0x1.7a8d5ae54f55p-44")],
    [hf!("0x1.b0a4b48fc2p-3"), hf!("-0x1.2e72d5c3998edp-45")],
    [hf!("0x1.b31d8575bcp-3"), hf!("0x1.c794e562a63cbp-44")],
    [hf!("0x1.b811730b82p-3"), hf!("0x1.e90683b9cd768p-46")],
    [hf!("0x1.ba8c90ae4ap-3"), hf!("0x1.a32e7f44432dap-44")],
    [hf!("0x1.bd087383bep-3"), hf!("-0x1.d4bc4595412b6p-45")],
    [hf!("0x1.c2028ab18p-3"), hf!("-0x1.92e0ee55c7ac6p-45")],
    [hf!("0x1.c480c0005cp-3"), hf!("0x1.9a294d5e44e76p-44")],
    [hf!("0x1.c6ffbc6fp-3"), hf!("0x1.ee138d3a69d43p-44")],
    [hf!("0x1.c97f8079d4p-3"), hf!("0x1.3b161a8c6e6c5p-45")],
    [hf!("0x1.ce816157f2p-3"), hf!("-0x1.9e0aba2099515p-45")],
    [hf!("0x1.d1037f2656p-3"), hf!("-0x1.84a7e75b6f6e4p-47")],
    [hf!("0x1.d38666872p-3"), hf!("-0x1.73650b38932bcp-44")],
    [hf!("0x1.d88e93fb3p-3"), hf!("-0x1.75f280234bf51p-44")],
    [hf!("0x1.db13db0d48p-3"), hf!("0x1.2806a847527e6p-44")],
    [hf!("0x1.dd99edaf6ep-3"), hf!("-0x1.02ec669c756ebp-44")],
    [hf!("0x1.e020cc6236p-3"), hf!("-0x1.52b00adb91424p-45")],
    [hf!("0x1.e530effe72p-3"), hf!("-0x1.fdbdbb13f7c18p-44")],
    [hf!("0x1.e7ba35eb78p-3"), hf!("-0x1.d5eee23793649p-47")],
    [hf!("0x1.ea4449f04ap-3"), hf!("0x1.5e91663732a36p-44")],
    [hf!("0x1.eccf2c8feap-3"), hf!("-0x1.bec63a3e7564p-44")],
    [hf!("0x1.ef5ade4ddp-3"), hf!("-0x1.a211565bb8e11p-51")],
    [hf!("0x1.f474b134ep-3"), hf!("-0x1.bae49f1df7b5ep-44")],
    [hf!("0x1.f702d36778p-3"), hf!("-0x1.0819516673e23p-46")],
    [hf!("0x1.f991c6cb3cp-3"), hf!("-0x1.90d04cd7cc834p-44")],
    [hf!("0x1.fc218be62p-3"), hf!("0x1.4bba46f1cf6ap-44")],
    [hf!("0x1.00a1c6addap-2"), hf!("0x1.1cd8d688b9e18p-44")],
    [hf!("0x1.01eae5626cp-2"), hf!("0x1.a43dcfade85aep-44")],
    [hf!("0x1.03346e0106p-2"), hf!("0x1.89ff8a966395cp-48")],
    [hf!("0x1.047e60cde8p-2"), hf!("0x1.dbdf10d397f3cp-45")],
    [hf!("0x1.05c8be0d96p-2"), hf!("0x1.ad0f1c77ccb58p-45")],
    [hf!("0x1.085eb8f8aep-2"), hf!("0x1.e5d513f45fe7bp-44")],
    [hf!("0x1.09aa572e6cp-2"), hf!("0x1.b50a1e1734342p-44")],
    [hf!("0x1.0af660eb9ep-2"), hf!("0x1.3c7c3f528d80ap-45")],
    [hf!("0x1.0c42d67616p-2"), hf!("0x1.7188b163ceae9p-45")],
    [hf!("0x1.0d8fb813ebp-2"), hf!("0x1.ee8c88753fa35p-46")],
    [hf!("0x1.102ac0a35dp-2"), hf!("-0x1.f1fbddfdfd686p-45")],
    [hf!("0x1.1178e8227ep-2"), hf!("0x1.1ef78ce2d07f2p-44")],
    [hf!("0x1.12c77cd007p-2"), hf!("0x1.3b2948a11f797p-46")],
    [hf!("0x1.14167ef367p-2"), hf!("0x1.e0c07824daaf5p-44")],
    [hf!("0x1.1565eed456p-2"), hf!("-0x1.e75adfb6aba25p-49")],
    [hf!("0x1.16b5ccbadp-2"), hf!("-0x1.23299042d74bfp-44")],
    [hf!("0x1.1956d3b9bcp-2"), hf!("0x1.7d2f73ad1aa14p-45")],
    [hf!("0x1.1aa7fd638dp-2"), hf!("0x1.9f60a9616f7ap-45")],
    [hf!("0x1.1bf99635a7p-2"), hf!("-0x1.1ac89575c2125p-44")],
    [hf!("0x1.1d4b9e796cp-2"), hf!("0x1.22a667c42e56dp-45")],
    [hf!("0x1.1e9e16788ap-2"), hf!("-0x1.82eaed3c8b65ep-44")],
    [hf!("0x1.1ff0fe7cf4p-2"), hf!("0x1.e9d5b513ff0c1p-44")],
    [hf!("0x1.214456d0ecp-2"), hf!("-0x1.caf0428b728a3p-44")],
    [hf!("0x1.23ec5991ecp-2"), hf!("-0x1.6dbe448a2e522p-44")],
    [hf!("0x1.25410494e5p-2"), hf!("0x1.b1d7ac0ef77f2p-44")],
    [hf!("0x1.269621134ep-2"), hf!("-0x1.1b61f10522625p-44")],
    [hf!("0x1.27ebaf58d9p-2"), hf!("-0x1.b198800b4bda7p-45")],
    [hf!("0x1.2941afb187p-2"), hf!("-0x1.210c2b730e28bp-44")],
    [hf!("0x1.2a982269a4p-2"), hf!("-0x1.2058e557285cfp-45")],
    [hf!("0x1.2bef07cdc9p-2"), hf!("0x1.a9cfa4a5004f4p-45")],
    [hf!("0x1.2d46602addp-2"), hf!("-0x1.88d0ddcd54196p-45")],
    [hf!("0x1.2ff66b04ebp-2"), hf!("-0x1.8aed2541e6e2ep-44")],
    [hf!("0x1.314f1e1d36p-2"), hf!("-0x1.8e27ad3213cb8p-45")],
    [hf!("0x1.32a8456512p-2"), hf!("0x1.4f928139af5d6p-47")],
    [hf!("0x1.3401e12aedp-2"), hf!("-0x1.17c73556e291dp-44")],
    [hf!("0x1.355bf1bd83p-2"), hf!("-0x1.ba99b8964f0e8p-45")],
    [hf!("0x1.36b6776be1p-2"), hf!("0x1.16ecdb0f177c8p-46")],
    [hf!("0x1.3811728565p-2"), hf!("-0x1.a71e493a0702bp-45")],
    [hf!("0x1.396ce359bcp-2"), hf!("-0x1.5839c5663663dp-47")],
    [hf!("0x1.3ac8ca38e6p-2"), hf!("-0x1.d0befbc02be4ap-45")],
    [hf!("0x1.3c25277333p-2"), hf!("0x1.83b54b606bd5cp-46")],
    [hf!("0x1.3d81fb5947p-2"), hf!("-0x1.22c7c2a9d37a4p-45")],
    [hf!("0x1.3edf463c17p-2"), hf!("-0x1.f067c297f2c3fp-44")],
    [hf!("0x1.419b423d5fp-2"), hf!("-0x1.ce379226de3ecp-44")],
    [hf!("0x1.42f9f3ff62p-2"), hf!("0x1.906440f7d3354p-44")],
    [hf!("0x1.44591e053ap-2"), hf!("-0x1.6e95892923d88p-47")],
    [hf!("0x1.45b8c0a17ep-2"), hf!("-0x1.d9120e7d0a853p-47")],
    [hf!("0x1.4718dc271cp-2"), hf!("0x1.06c18fb4c14c5p-44")],
    [hf!("0x1.487970e958p-2"), hf!("0x1.dc1b8465cf25fp-44")],
    [hf!("0x1.49da7f3bccp-2"), hf!("0x1.07b334daf4b9ap-44")],
    [hf!("0x1.4b3c077268p-2"), hf!("-0x1.65b4681052b9fp-46")],
    [hf!("0x1.4c9e09e173p-2"), hf!("-0x1.e20891b0ad8a4p-45")],
    [hf!("0x1.4e0086dd8cp-2"), hf!("-0x1.4d692a1e44788p-44")],
    [hf!("0x1.4f637ebbaap-2"), hf!("-0x1.fc158cb3124b9p-44")],
    [hf!("0x1.50c6f1d11cp-2"), hf!("-0x1.a0e6b7e827c2cp-44")],
    [hf!("0x1.522ae0738ap-2"), hf!("0x1.ebe708164c759p-45")],
    [hf!("0x1.538f4af8f7p-2"), hf!("0x1.7ec02e45547cep-45")],
    [hf!("0x1.54f431b7bep-2"), hf!("0x1.a8954c0910952p-46")],
    [hf!("0x1.5659950695p-2"), hf!("0x1.4c5fd2badc774p-46")],
    [hf!("0x1.57bf753c8dp-2"), hf!("0x1.fadedee5d40efp-46")],
    [hf!("0x1.5925d2b113p-2"), hf!("-0x1.69bf5a7a56f34p-44")],
    [hf!("0x1.5a8cadbbeep-2"), hf!("-0x1.7c79b0af7ecf8p-48")],
    [hf!("0x1.5bf406b544p-2"), hf!("-0x1.27023eb68981cp-45")],
    [hf!("0x1.5d5bddf596p-2"), hf!("-0x1.a0b2a08a465dcp-47")],
    [hf!("0x1.5ec433d5c3p-2"), hf!("0x1.6b71a1229d17fp-44")],
    [hf!("0x1.602d08af09p-2"), hf!("0x1.ebe9176df3f65p-46")],
    [hf!("0x1.61965cdb03p-2"), hf!("-0x1.f08ad603c488ep-45")],
    [hf!("0x1.630030b3abp-2"), hf!("-0x1.db623e731aep-45")],
];

// ---------------------------------------------------------------------------
// pow
//
// From src/binary64/pow/pow.c and pow.h:
//   Copyright (c) 2022-2025 CERN and Inria
//   Authors: Tom Hubrecht and Paul Zimmermann
// and src/binary64/pow/dint.h and qint.h:
//   Copyright (c) 2022, 2023 CERN and Inria
//   Authors: Tom Hubrecht and Paul Zimmermann
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
//
// The algorithm is pow.c's reference [5]: T. Hubrecht, C.-P. Jeannerod,
// P. Zimmermann, "Towards a correctly-rounded and fast power function in
// binary64 arithmetic", ARITH 2023 (https://inria.hal.science/hal-04159652).
// Exact and midpoint results are detected with C. Lauter and V. Lefevre's
// rounding boundary test ("An efficient rounding boundary test for pow(x,y)
// in double precision", IEEE Trans. Computers 58(2), 2009).
//
// Three phases, each only when the one before cannot decide the rounding:
// double-double (about 64 bits), PowDint (128 bits), PowQint (256 bits).
// pow has its own dint.h, different from log's, so its types are separate.
// ---------------------------------------------------------------------------

/// (-1)^sgn * (hi + lo/2^64) * 2^(ex-63), as pow's dint.h defines it.
#[derive(Clone, Copy)]
struct PowDint {
    hi: u64,
    lo: u64,
    ex: i64,
    sgn: u64,
}

impl PowDint {
    #[inline(always)]
    fn r(&self) -> u128 {
        ((self.hi as u128) << 64) | self.lo as u128
    }
    #[inline(always)]
    fn with_r(r: u128, ex: i64, sgn: u64) -> PowDint {
        PowDint { hi: (r >> 64) as u64, lo: r as u64, ex, sgn }
    }
}

/// (-1)^sgn * (hh + hl/2^64 + lh/2^128 + ll/2^192) * 2^(ex-63).
#[derive(Clone, Copy)]
struct PowQint {
    hh: u64,
    hl: u64,
    lh: u64,
    ll: u64,
    ex: i64,
    sgn: u64,
}

impl PowQint {
    #[inline(always)]
    fn rh(&self) -> u128 {
        ((self.hh as u128) << 64) | self.hl as u128
    }
    #[inline(always)]
    fn rl(&self) -> u128 {
        ((self.lh as u128) << 64) | self.ll as u128
    }
    #[inline(always)]
    fn with_r(rh: u128, rl: u128, ex: i64, sgn: u64) -> PowQint {
        PowQint {
            hh: (rh >> 64) as u64,
            hl: rh as u64,
            lh: (rl >> 64) as u64,
            ll: rl as u64,
            ex,
            sgn,
        }
    }
}

const POW_D_M_ONE: PowDint = PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x1 };
/// log(2), absolute error below 2^-129.97.
const POW_D_LOG2: PowDint = PowDint { hi: 0xb17217f7d1cf79ab, lo: 0xc9e3b39803f2f6af, ex: -1, sgn: 0x0 };
/// 2^12/log(2), absolute error below 2^-52.96.
const POW_D_LOG2_INV: PowDint = PowDint { hi: 0xb8aa3b295c17f0bc, lo: 0x0, ex: 12, sgn: 0x0 };
/// Zero, with an exponent that makes dint_tod return 0.
const POW_D_ZERO: PowDint = PowDint { hi: 0x0, lo: 0x0, ex: -1076, sgn: 0x0 };

const POW_Q_M_ONE: PowQint = PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x1 };
/// log(2), absolute error below 2^-256.14.
const POW_Q_LOG2: PowQint = PowQint {
    hh: 0xb17217f7d1cf79ab,
    hl: 0xc9e3b39803f2f6af,
    lh: 0x40f343267298b62d,
    ll: 0x8a0d175b8baafa2b,
    ex: -1,
    sgn: 0x0,
};
/// 2^12/log(2), absolute error below 2^-52.96.
const POW_Q_LOG2_INV: PowQint = PowQint { hh: 0xb8aa3b295c17f0bc, hl: 0x0, lh: 0x0, ll: 0x0, ex: 12, sgn: 0x0 };
const POW_Q_ZERO: PowQint = PowQint { hh: 0x0, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 };

const POW_MASK64: u128 = 0xffffffffffffffff;

/// x << s for any s (the C only shifts by less than 128).
#[inline(always)]
fn pow_shl128(x: u128, s: u64) -> u128 {
    if s >= 128 { 0 } else { x << s }
}

/// x >> s for any s (the C only shifts by less than 128).
#[inline(always)]
fn pow_shr128(x: u128, s: u64) -> u128 {
    if s >= 128 { 0 } else { x >> s }
}

#[inline(always)]
fn pow_cmp<T: PartialOrd>(a: T, b: T) -> i32 {
    (a > b) as i32 - (a < b) as i32
}

// --- dint.h ----------------------------------------------------------------

/// Compare |a| and |b|: -1, 0 or +1.
fn pow_cmp_dint_abs(a: &PowDint, b: &PowDint) -> i32 {
    if a.hi == 0 {
        return if b.hi == 0 { 0 } else { -1 };
    }
    if b.hi == 0 {
        return 1;
    }
    let c1 = pow_cmp(a.ex, b.ex);
    if c1 != 0 { c1 } else { pow_cmp(a.r(), b.r()) }
}

fn pow_cmp_dint_11(a: &PowDint, b: &PowDint) -> i32 {
    let c1 = pow_cmp(a.ex, b.ex);
    if c1 != 0 { c1 } else { pow_cmp(a.hi, b.hi) }
}

/// a + b, error at most 2 ulps (exact when Sterbenz's lemma applies).
fn pow_add_dint(a0: &PowDint, b0: &PowDint) -> PowDint {
    if (a0.hi | a0.lo) == 0 {
        return *b0;
    }
    let (a, b) = match pow_cmp_dint_abs(a0, b0) {
        0 => {
            if a0.sgn ^ b0.sgn != 0 {
                return POW_D_ZERO;
            }
            let mut r = *a0;
            r.ex += 1;
            return r;
        }
        -1 => (b0, a0),
        _ => (a0, b0),
    };
    // From now on |a| > |b|, so a.ex >= b.ex.
    let aa = a.r();
    let mut bb = b.r();
    let k = (a.ex - b.ex) as u64;
    if k > 0 {
        bb = pow_shr128(bb, k);
    }
    let sgn = a.sgn;
    let mut ex_r = a.ex;
    let mut c: u128;
    if a.sgn ^ b.sgn != 0 {
        c = aa.wrapping_sub(bb);
        let ch = (c >> 64) as u64;
        let mut ex = if ch != 0 { ch.leading_zeros() as u64 } else { 64 + (c as u64).leading_zeros() as u64 };
        if ex > 0 {
            if k == 1 {
                // Sterbenz case
                c = pow_shl128(aa, ex).wrapping_sub(pow_shl128(b.r(), ex - 1));
            } else {
                c = pow_shl128(aa, ex).wrapping_sub(pow_shl128(bb, ex));
            }
            ex_r -= ex as i64;
            ex = ((c >> 64) as u64).leading_zeros() as u64;
        }
        c = pow_shl128(c, ex);
        ex_r -= ex as i64;
    } else {
        c = aa.wrapping_add(bb);
        if c < aa {
            c = (1u128 << 127) | (c >> 1);
            ex_r += 1;
        }
    }
    PowDint::with_r(c, ex_r, sgn)
}

/// pow_add_dint using only the high limbs of a and b, error at most 2 ulps
/// (ulp_64). Like the C, which writes only hi, ex and sgn here, the result
/// keeps the low limb of the variable it overwrites: `r_lo`.
fn pow_add_dint_11(r_lo: u64, a0: &PowDint, b0: &PowDint) -> PowDint {
    if a0.hi == 0 {
        return *b0;
    }
    if b0.hi == 0 {
        return *a0;
    }
    let (a, b) = match pow_cmp_dint_11(a0, b0) {
        0 => {
            if a0.sgn ^ b0.sgn != 0 {
                return POW_D_ZERO;
            }
            let mut r = *a0;
            r.ex += 1;
            return r;
        }
        -1 => (b0, a0),
        _ => (a0, b0),
    };
    let aa = a.hi;
    let mut bb = b.hi;
    if a.ex > b.ex {
        let k = (a.ex - b.ex) as u64;
        bb = if k < 64 { bb >> k } else { 0 };
    }
    let sgn = a.sgn;
    let mut ex_r = a.ex;
    let mut c: u64;
    if a.sgn ^ b.sgn != 0 {
        c = aa.wrapping_sub(bb);
        let mut ex = c.leading_zeros() as u64;
        if ex > 0 {
            c = (aa << ex).wrapping_sub(bb << ex);
            ex_r -= ex as i64;
            ex = c.leading_zeros() as u64;
        }
        c = if ex >= 64 { 0 } else { c << ex };
        ex_r -= ex as i64;
    } else {
        c = aa.wrapping_add(bb);
        if c < aa {
            c = (1u64 << 63) | (c >> 1);
            ex_r += 1;
        }
    }
    PowDint { hi: c, lo: r_lo, ex: ex_r, sgn }
}

/// a * b, error at most 6 ulps.
fn pow_mul_dint(a: &PowDint, b: &PowDint) -> PowDint {
    let bh = b.hi as u128;
    let bl = b.lo as u128;
    let m1 = (a.hi as u128) * bl;
    let m2 = (a.lo as u128) * bh;
    let mut r = (a.hi as u128) * bh;
    r = r.wrapping_add((m1 >> 64) + (m2 >> 64));
    let ex = (r >> 127) as u64;
    r <<= 1 - ex;
    PowDint::with_r(r, a.ex + b.ex + ex as i64, a.sgn ^ b.sgn)
}

/// a * b ignoring the low limb of b, error at most 2 ulps.
fn pow_mul_dint_21(a: &PowDint, b: &PowDint) -> PowDint {
    let bh = b.hi as u128;
    let hi = (a.hi as u128) * bh;
    let lo = (a.lo as u128) * bh;
    let mut r = hi.wrapping_add(lo >> 64);
    let ex = (r >> 127) as u64;
    r <<= 1 - ex;
    PowDint::with_r(r, a.ex + b.ex + ex as i64, a.sgn ^ b.sgn)
}

/// a * b using only the high limbs: exact.
fn pow_mul_dint_11(a: &PowDint, b: &PowDint) -> PowDint {
    let mut r = (a.hi as u128) * (b.hi as u128);
    let ex = (r >> 127) as u64;
    r <<= 1 - ex;
    PowDint::with_r(r, a.ex + b.ex + ex as i64, a.sgn ^ b.sgn)
}

/// a * b for an integer b, error below 1 ulp.
fn pow_mul_dint_int64(a: &PowDint, b: i64) -> PowDint {
    if b == 0 {
        return POW_D_ZERO;
    }
    let c: u64 = if b < 0 { (b as u64).wrapping_neg() } else { b as u64 };
    let sgn = if b < 0 { (a.sgn == 0) as u64 } else { a.sgn };
    let mut ex = a.ex + 64;
    let mut r = (a.hi as u128) * (c as u128);
    let hi = (r >> 64) as u64;
    let m = if hi != 0 { hi.leading_zeros() as u64 } else { 64 };
    r = pow_shl128(r, m);
    ex -= m as i64;
    let mut l = (a.lo as u128) * (c as u128);
    l = pow_shl128(l, m.wrapping_sub(1)) >> 63;
    r = r.wrapping_add(l);
    if r < l {
        r = (1u128 << 127) | (r >> 1);
        ex += 1;
    }
    PowDint::with_r(r, ex, sgn)
}

// --- pow.h -----------------------------------------------------------------

/// x = 2^e * m / 2^52 with the implicit bit in m (e unbiased).
#[inline(always)]
fn pow_fast_extract(x: f64) -> (i64, u64) {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7ff) as i64;
    let m = (u & (!0u64 >> 12)) + if e != 0 { 1u64 << 52 } else { 0 };
    (e - 0x3ff, m)
}

/// The non-zero double b, exactly.
fn pow_dint_fromd(b: f64) -> PowDint {
    let (e, m) = pow_fast_extract(b);
    let t = m.leading_zeros() as i64;
    PowDint { hi: m << t, lo: 0, ex: e - if t > 11 { t - 12 } else { 0 }, sgn: (b < 0.0) as u64 }
}

/// The non-zero double b, exactly.
fn pow_qint_fromd(b: f64) -> PowQint {
    let (e, m) = pow_fast_extract(b);
    let t = m.leading_zeros() as i64;
    PowQint { hh: m << t, hl: 0, lh: 0, ll: 0, ex: e - if t > 11 { t - 12 } else { 0 }, sgn: (b < 0.0) as u64 }
}

/// Round to the nearest integer, ties to even, for every finite x. (The
/// shared `roundeven_finite` is for |x| < 2^51 only; pow also tests huge
/// exponents for being integers.)
#[inline(always)]
fn pow_roundeven(x: f64) -> f64 {
    const TWO52: f64 = hf!("0x1p+52");
    let sign = x.to_bits() & (1u64 << 63);
    let ax = f64::from_bits(x.to_bits() & !(1u64 << 63));
    if ax >= TWO52 {
        return x; // already an integer
    }
    let r = (ax + TWO52) - TWO52;
    f64::from_bits(r.to_bits() | sign)
}

#[inline(always)]
fn pow_is_int(x: f64) -> bool {
    x == pow_roundeven(x)
}

/// For a NaN x: is it a signaling NaN?
#[inline(always)]
fn pow_is_signaling(x: f64) -> bool {
    x.to_bits() & (1u64 << 51) == 0
}

/// x + (bh + bl), assuming |x| >= |bh|.
#[inline(always)]
fn pow_fast_sum(a: f64, bh: f64, bl: f64) -> (f64, f64) {
    let (hi, lo) = fasttwosum(a, bh);
    (hi, lo + bl)
}

/// a * b exactly, as hi + lo.
#[inline(always)]
fn pow_a_mul(a: f64, b: f64) -> (f64, f64) {
    let hi = a * b;
    (hi, fma(a, b, -hi))
}

/// a * (bh + bl).
#[inline(always)]
fn pow_s_mul(a: f64, bh: f64, bl: f64) -> (f64, f64) {
    let (hi, s) = pow_a_mul(a, bh);
    (hi, fma(a, bl, s))
}

/// (ah + al) * (bh + bl), ignoring al * bl.
#[inline(always)]
fn pow_d_mul(ah: f64, al: f64, bh: f64, bl: f64) -> (f64, f64) {
    let (hi, s) = pow_a_mul(ah, bh);
    let t = fma(al, bh, s);
    (hi, fma(ah, bl, t))
}

/// x = 2^e * m with m odd.
#[inline(always)]
fn pow_extract(x: f64) -> (i64, u64) {
    let u = x.to_bits();
    let e = ((u >> 52) & 0x7ff) as i64;
    let mut m = (u & (!0u64 >> 12)) + if e != 0 { 1u64 << 52 } else { 0 };
    let t = m.trailing_zeros() as i64;
    m >>= t;
    (e + t - (0x433 - (e == 0) as i64), m)
}

/// x rounded to 54 bits as k * 2^G, the shortcut exact_pow takes.
#[inline(always)]
fn pow_round_54(x: &PowDint) -> (i64, i64) {
    (x.ex - 53, ((x.hi >> 10) + ((x.hi >> 9) & 0x1)) as i64)
}

/// x * 2^e.
#[inline(always)]
fn pow_pow2(mut x: f64, e: i64) -> f64 {
    if e & 0x1 != 0 {
        x *= 2.0;
    }
    let e2 = f64::from_bits(((((e >> 1) + 0x3ff) as u64) & 0x7ff) << 52);
    (x * e2) * e2
}

/// a rounded toward zero to an integer.
fn pow_dint_toi(a: &PowDint) -> i64 {
    if a.ex < 0 {
        return 0;
    }
    let r = (a.hi >> (63 - a.ex)) as i64;
    if a.sgn != 0 { -r } else { r }
}

fn pow_qint_toi(a: &PowQint) -> i64 {
    if a.ex < 0 {
        return 0;
    }
    let r = (a.hh >> (63 - a.ex)) as i64;
    if a.sgn != 0 { -r } else { r }
}

/// a rounded to a double, for a in the subnormal range.
fn pow_dint_tod_subnormal(a: &PowDint) -> f64 {
    let ex = (-(1011 + a.ex)) as u64; // ex >= 12
    if ex >= 64 {
        // all bits disappear: |a| < 2^-1074
        let rb = a.hi >> 63; // only used when ex = 64
        let sb = (a.hi << 1) | a.lo;
        let ret = if ex > 64 || rb == 0 || sb == 0 { 0.0 } else { hf!("0x1p-1074") };
        return if a.sgn != 0 { -ret } else { ret };
    }
    let mut hi = a.hi >> ex;
    let rb = (a.hi >> (ex - 1)) & 0x1; // round bit
    let sb = ((a.hi << (65 - ex)) != 0 || a.lo != 0) as u64; // sticky bit
    hi += if sb != 0 { rb } else { hi & rb };
    // hi <= 2^52: the low bits of the result (if it reached 2^52, that is
    // exactly the smallest normal)
    f64::from_bits(hi | (a.sgn << 63))
}

/// a rounded to a double.
fn pow_dint_tod(a: &PowDint) -> f64 {
    if a.ex < -1022 {
        return pow_dint_tod_subnormal(a);
    }
    // the significand in [1, 2)
    let mut r = f64::from_bits((a.hi >> 11) | (0x3ffu64 << 52));
    let mut rd = 0.0;
    if (a.hi >> 10) & 0x1 != 0 {
        rd += hf!("0x1p-53");
    }
    if a.hi & 0x3ff != 0 || a.lo != 0 {
        rd += hf!("0x1p-54");
    }
    if a.sgn != 0 {
        rd = -rd;
    }
    r = f64::from_bits(r.to_bits() | (a.sgn << 63));
    r += rd;
    let e: f64;
    if a.ex > -1023 {
        if a.ex > 1023 {
            if a.ex == 1024 {
                r *= hf!("0x1p+1");
                e = hf!("0x1p+1023");
            } else {
                r = hf!("0x1.fffffffffffffp+1023");
                e = hf!("0x1.fffffffffffffp+1023");
            }
        } else {
            e = f64::from_bits((((a.ex + 1023) & 0x7ff) as u64) << 52);
        }
    } else if a.ex < -1074 {
        if a.ex == -1075 {
            r *= hf!("0x1p-1");
            e = hf!("0x1p-1074");
        } else {
            r = hf!("0x1p-1074");
            e = hf!("0x1p-1074");
        }
    } else {
        e = f64::from_bits(1u64 << (a.ex + 1074));
    }
    r * e
}

/// Round a to the subnormal precision, assuming a.ex > -1075.
fn pow_subnormalize_qint(a: &mut PowQint) {
    if a.ex > -1023 {
        return;
    }
    let ex = (-(1011 + a.ex)) as u32; // 12 <= ex < 64
    let mut hi = a.hh.wrapping_shr(ex);
    let md = a.hh.wrapping_shr(ex - 1) & 0x1;
    let lo = ((a.hh & (!0u64).wrapping_shr(ex)) != 0 || a.hl != 0 || a.lh != 0 || a.ll != 0) as u64;
    hi += if lo != 0 { md } else { hi & md };
    a.hh = hi.wrapping_shl(ex);
    a.hl = 0;
    a.lh = 0;
    a.ll = 0;
    if a.hh == 0 {
        a.ex += 1;
        a.hh = 1u64 << 63;
    }
}

/// a rounded to a double.
fn pow_qint_tod(a: &mut PowQint) -> f64 {
    if a.ex == -1075 {
        let ex = (-(1011 + a.ex)) as u64;
        let rb = a.hh >> 63; // only used when ex = 64
        let sb = ((a.hh << 1) != 0 || a.hl != 0 || a.lh != 0 || a.ll != 0) as u64;
        let ret = if ex > 64 || rb == 0 || sb == 0 { 0.0 } else { hf!("0x1p-1074") };
        return if a.sgn != 0 { -ret } else { ret };
    }
    // now a.ex > -1075
    pow_subnormalize_qint(a);
    let mut r = f64::from_bits((a.hh >> 11) | (0x3ffu64 << 52));
    let mut rd = 0.0;
    if a.hh & 0x400 != 0 {
        rd += hf!("0x1p-53");
    }
    if a.hh & 0x3ff != 0 || a.hl != 0 || a.lh != 0 || a.ll != 0 {
        rd += hf!("0x1p-54");
    }
    if a.sgn != 0 {
        rd = -rd;
    }
    r = f64::from_bits(r.to_bits() | (a.sgn << 63));
    r += rd;
    let e: f64;
    if a.ex > -1023 {
        if a.ex > 1023 {
            if a.ex == 1024 {
                r *= hf!("0x1p+1");
                e = hf!("0x1p+1023");
            } else {
                r = hf!("0x1.fffffffffffffp+1023");
                e = hf!("0x1.fffffffffffffp+1023");
            }
        } else {
            e = f64::from_bits((((a.ex + 1023) & 0x7ff) as u64) << 52);
        }
    } else if a.ex < -1074 {
        if a.ex == -1075 {
            r *= hf!("0x1p-1");
            e = hf!("0x1p-1074");
        } else {
            r = hf!("0x1p-1074");
            e = hf!("0x1p-1074");
        }
    } else {
        e = f64::from_bits(1u64 << (a.ex + 1074));
    }
    r * e
}

// --- qint.h ----------------------------------------------------------------

/// Compare |a| and |b|: -1, 0 or +1.
fn pow_cmp_qint(a: &PowQint, b: &PowQint) -> i32 {
    let c = pow_cmp(a.ex, b.ex);
    if c != 0 {
        return c;
    }
    let c = pow_cmp(a.rh(), b.rh());
    if c != 0 { c } else { pow_cmp(a.rl(), b.rl()) }
}

/// Compare |a| and |b| on the upper two limbs.
fn pow_cmp_qint_22(a: &PowQint, b: &PowQint) -> i32 {
    let c = pow_cmp(a.ex, b.ex);
    if c != 0 { c } else { pow_cmp(a.rh(), b.rh()) }
}

/// Leading zeros of the 256-bit value (ch, cl).
#[inline(always)]
fn pow_clz256(ch: u128, cl: u128) -> u64 {
    if ch != 0 { ch.leading_zeros() as u64 } else { 128 + cl.leading_zeros() as u64 }
}

/// (ch, cl) << s, as a 256-bit value.
#[inline(always)]
fn pow_shl256(ch: u128, cl: u128, s: u64) -> (u128, u128) {
    if s == 0 {
        (ch, cl)
    } else if s >= 128 {
        (pow_shl128(cl, s - 128), 0)
    } else {
        ((ch << s) | (cl >> (128 - s)), cl << s)
    }
}

/// (ch, cl) >> s, as a 256-bit value.
#[inline(always)]
fn pow_shr256(ch: u128, cl: u128, s: u64) -> (u128, u128) {
    if s == 0 {
        (ch, cl)
    } else if s >= 128 {
        (0, pow_shr128(ch, s - 128))
    } else {
        (ch >> s, (ch << (128 - s)) | (cl >> s))
    }
}

/// a + b, error at most 2 ulps (ulp_256); exact under Sterbenz's lemma.
fn pow_add_qint(a: &PowQint, b: &PowQint) -> PowQint {
    if a.rh() == 0 && a.rl() == 0 {
        return *b;
    }
    if b.rh() == 0 && b.rl() == 0 {
        return *a;
    }
    match pow_cmp_qint(a, b) {
        0 => {
            if a.sgn ^ b.sgn != 0 {
                return POW_Q_ZERO;
            }
            let mut r = *a;
            r.ex += 1;
            return r;
        }
        -1 => return pow_add_qint(b, a),
        _ => {}
    }
    // From now on |a| > |b|.
    let (mut ah, mut al) = (a.rh(), a.rl());
    let (mut bh, mut bl) = (b.rh(), b.rl());
    let k = a.ex - b.ex;
    if k > 0 {
        (bh, bl) = pow_shr256(bh, bl, k as u64);
    }
    let sgn = a.sgn;
    let mut ex_r = a.ex;
    let (ch, cl);
    if a.sgn ^ b.sgn != 0 {
        // subtraction
        let (mut c_l, borrow) = al.overflowing_sub(bl);
        let mut c_h = ah.wrapping_sub(bh).wrapping_sub(borrow as u128);
        let mut ex = pow_clz256(c_h, c_l); // < 256 since |a| > |b|
        if ex > 0 {
            // shift a left by ex bits, and b by ex - k bits
            (ah, al) = pow_shl256(ah, al, ex);
            let sh = ex as i64 - k;
            if sh >= 0 {
                (bh, bl) = pow_shl256(b.rh(), b.rl(), sh as u64);
            } else {
                (bh, bl) = pow_shr256(b.rh(), b.rl(), (-sh) as u64);
            }
            ex_r -= ex as i64;
            let (l, borrow) = al.overflowing_sub(bl);
            c_l = l;
            c_h = ah.wrapping_sub(bh).wrapping_sub(borrow as u128);
            ex = pow_clz256(c_h, c_l);
        }
        (c_h, c_l) = pow_shl256(c_h, c_l, ex);
        ex_r -= ex as i64;
        ch = c_h;
        cl = c_l;
    } else {
        // addition
        let (mut c_h, cy1) = ah.overflowing_add(bh);
        let mut cy = cy1 as u32;
        let (mut c_l, cy2) = al.overflowing_add(bl);
        if cy2 {
            c_h = c_h.wrapping_add(1);
            cy += (c_h == 0) as u32;
        }
        if cy != 0 {
            c_l = (c_h << 127) | (c_l >> 1);
            c_h = (1u128 << 127) | (c_h >> 1);
            ex_r += 1;
        }
        ch = c_h;
        cl = c_l;
    }
    PowQint::with_r(ch, cl, ex_r, sgn)
}

/// pow_add_qint on the upper two limbs only, error below 2 ulps (ulp_128).
fn pow_add_qint_22(a: &PowQint, b: &PowQint) -> PowQint {
    if a.rh() == 0 {
        return *b;
    }
    if b.rh() == 0 {
        return *a;
    }
    match pow_cmp_qint_22(a, b) {
        0 => {
            if a.sgn ^ b.sgn != 0 {
                return POW_Q_ZERO;
            }
            let mut r = *a;
            r.ex += 1;
            return r;
        }
        -1 => return pow_add_qint_22(b, a),
        _ => {}
    }
    let mut ah = a.rh();
    let mut bh = b.rh();
    let k = (a.ex - b.ex) as u64;
    if k > 0 {
        bh = pow_shr128(bh, k);
    }
    let sgn = a.sgn;
    let mut ex_r = a.ex;
    let mut ch: u128;
    if a.sgn ^ b.sgn != 0 {
        ch = ah.wrapping_sub(bh);
        let mut ex = ch.leading_zeros() as u64; // < 128 since |a| > |b|
        if ex > 0 {
            ah <<= ex;
            bh = if ex >= k { pow_shl128(b.rh(), ex - k) } else { pow_shr128(b.rh(), k - ex) };
            ex_r -= ex as i64;
            ch = ah.wrapping_sub(bh);
            ex = ch.leading_zeros() as u64;
        }
        ch = pow_shl128(ch, ex);
        ex_r -= ex as i64;
    } else {
        let (c, cy) = ah.overflowing_add(bh);
        ch = c;
        if cy {
            ch = (1u128 << 127) | (ch >> 1);
            ex_r += 1;
        }
    }
    PowQint::with_r(ch, 0, ex_r, sgn)
}

/// The common last step of the qint products: normalise (t6, t5) so the
/// top bit is set.
#[inline(always)]
fn pow_qint_finish(t6: u128, t5: u128, ex_ab: i64, sgn: u64) -> PowQint {
    // r.ex = a.ex + b.ex + 1 - ex, with ex = 1 when t6's top bit is clear
    if (t6 >> 127) == 0 {
        PowQint::with_r((t6 << 1) | (t5 >> 127), t5 << 1, ex_ab, sgn)
    } else {
        PowQint::with_r(t6, t5, ex_ab + 1, sgn)
    }
}

/// a * b, error below 14 ulps.
fn pow_mul_qint(a: &PowQint, b: &PowQint) -> PowQint {
    let p = |x: u64, y: u64| (x as u128) * (y as u128);
    let r33 = p(a.hh, b.hh);
    let r32 = p(a.hh, b.hl);
    let r23 = p(a.hl, b.hh);
    let r31 = p(a.hh, b.lh);
    let r13 = p(a.lh, b.hh);
    let r22 = p(a.hl, b.hl);
    let r30 = p(a.hh, b.ll);
    let r03 = p(a.ll, b.hh);
    let r21 = p(a.hl, b.lh);
    let r12 = p(a.lh, b.hl);
    let t3 = (r12 >> 64) + (r21 >> 64) + (r03 >> 64) + (r30 >> 64);
    let (t4, c1) = r22.overflowing_add(t3);
    let (t4, c2) = r13.overflowing_add(t4);
    let (t4, c3) = r31.overflowing_add(t4);
    let c4 = c1 as u128 + c2 as u128 + c3 as u128;
    let (t5, d1) = r23.overflowing_add(t4 >> 64);
    let (t5, d2) = r32.overflowing_add(t5);
    let c5 = d1 as u128 + d2 as u128;
    let t6 = r33.wrapping_add((c5 << 64) | (t5 >> 64)).wrapping_add(c4);
    let t5 = (t5 << 64) | (t4 & POW_MASK64);
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b on the upper three limbs of each, error below 6 ulps.
fn pow_mul_qint_33(a: &PowQint, b: &PowQint) -> PowQint {
    let p = |x: u64, y: u64| (x as u128) * (y as u128);
    let r33 = p(a.hh, b.hh);
    let r32 = p(a.hh, b.hl);
    let r23 = p(a.hl, b.hh);
    let r31 = p(a.hh, b.lh);
    let r13 = p(a.lh, b.hh);
    let r22 = p(a.hl, b.hl);
    let r21 = p(a.hl, b.lh);
    let r12 = p(a.lh, b.hl);
    let t3 = (r12 >> 64) + (r21 >> 64);
    let (t4, c1) = r22.overflowing_add(t3);
    let (t4, c2) = r13.overflowing_add(t4);
    let (t4, c3) = r31.overflowing_add(t4);
    let c4 = c1 as u128 + c2 as u128 + c3 as u128;
    let (t5, d1) = r23.overflowing_add(t4 >> 64);
    let (t5, d2) = r32.overflowing_add(t5);
    let c5 = d1 as u128 + d2 as u128;
    let t6 = r33.wrapping_add((c5 << 64) | (t5 >> 64)).wrapping_add(c4);
    let t5 = (t5 << 64) | (t4 & POW_MASK64);
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b using only the upper limb of b, error below 2 ulps.
fn pow_mul_qint_41(a: &PowQint, b: &PowQint) -> PowQint {
    let p = |x: u64, y: u64| (x as u128) * (y as u128);
    let r33 = p(a.hh, b.hh);
    let r23 = p(a.hl, b.hh);
    let r13 = p(a.lh, b.hh);
    let r03 = p(a.ll, b.hh);
    let t3 = r03 >> 64;
    let (t4, c4) = r13.overflowing_add(t3);
    let (t5, c5) = r23.overflowing_add(t4 >> 64);
    let t6 = r33.wrapping_add(((c5 as u128) << 64) | (t5 >> 64)).wrapping_add(c4 as u128);
    let t5 = (t5 << 64) | (t4 & POW_MASK64);
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b using the upper three limbs of a and the upper limb of b: exact.
fn pow_mul_qint_31(a: &PowQint, b: &PowQint) -> PowQint {
    let p = |x: u64, y: u64| (x as u128) * (y as u128);
    let r33 = p(a.hh, b.hh);
    let r23 = p(a.hl, b.hh);
    let r13 = p(a.lh, b.hh);
    let t4 = r13;
    let (t5, c5) = r23.overflowing_add(t4 >> 64);
    let t6 = r33.wrapping_add(((c5 as u128) << 64) | (t5 >> 64));
    let t5 = (t5 << 64) | (t4 & POW_MASK64);
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b using the upper two limbs of each: exact.
fn pow_mul_qint_22(a: &PowQint, b: &PowQint) -> PowQint {
    let p = |x: u64, y: u64| (x as u128) * (y as u128);
    let r33 = p(a.hh, b.hh);
    let r32 = p(a.hh, b.hl);
    let r23 = p(a.hl, b.hh);
    let r22 = p(a.hl, b.hl);
    let t4 = r22;
    let (t5, d1) = r23.overflowing_add(t4 >> 64);
    let (t5, d2) = r32.overflowing_add(t5);
    let c5 = d1 as u128 + d2 as u128;
    let t6 = r33.wrapping_add((c5 << 64) | (t5 >> 64));
    let t5 = (t5 << 64) | (t4 & POW_MASK64);
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b using the upper two limbs of a and the upper limb of b: exact.
fn pow_mul_qint_21(a: &PowQint, b: &PowQint) -> PowQint {
    let r33 = (a.hh as u128) * (b.hh as u128);
    let r23 = (a.hl as u128) * (b.hh as u128);
    let t6 = r33.wrapping_add(r23 >> 64);
    let t5 = r23 << 64;
    pow_qint_finish(t6, t5, a.ex + b.ex, a.sgn ^ b.sgn)
}

/// a * b using the upper limb of each: exact.
fn pow_mul_qint_11(a: &PowQint, b: &PowQint) -> PowQint {
    let t6 = (a.hh as u128) * (b.hh as u128);
    let ex = ((t6 >> 127) == 0) as u64;
    PowQint::with_r(t6 << ex, 0, a.ex + b.ex + 1 - ex as i64, a.sgn ^ b.sgn)
}

/// b * a for an integer b, error below 2 ulps.
fn pow_mul_qint_2(b: i64, a: &PowQint) -> PowQint {
    if b == 0 {
        return POW_Q_ZERO;
    }
    let mut c: u64 = if b < 0 { (b as u64).wrapping_neg() } else { b as u64 };
    let sgn = ((b < 0) as u64) ^ a.sgn;
    if c == 1 {
        let mut r = *a;
        r.sgn = sgn;
        return r;
    }
    let mut ex_r = a.ex + 64;
    // scale c so that 2^63 <= c < 2^64
    let k = c.leading_zeros();
    c <<= k;
    ex_r -= k as i64;
    let p = |x: u64| (x as u128) * (c as u128);
    let mut t3 = p(a.hh);
    let t2 = p(a.hl);
    let t1 = p(a.lh);
    let t0 = p(a.ll);
    let t = t0 >> 64;
    let (t1, cy) = t.overflowing_add(t1);
    let t = ((cy as u128) << 64) | (t1 >> 64);
    let (t2, cy) = t.overflowing_add(t2);
    t3 = t3.wrapping_add(((cy as u128) << 64) | (t2 >> 64));
    let ex = ((t3 >> 64) as u64).leading_zeros();
    let t2 = (t2 << 64) | (t1 & POW_MASK64);
    if ex != 0 {
        PowQint::with_r((t3 << 1) | (t2 >> 127), t2 << 1, ex_r - 1, sgn)
    } else {
        PowQint::with_r(t3, t2, ex_r, sgn)
    }
}

// --- pow.c -----------------------------------------------------------------

/// exp(z) for |z| < 2^-12.905, relative error below 2^-64.902632.
#[inline(always)]
fn pow_q_1(z: f64) -> (f64, f64) {
    let mut q = fma(POW_Q_1[4], z, POW_Q_1[3]);
    q = fma(q, z, POW_Q_1[2]);
    let h0 = fma(q, z, POW_Q_1[1]);
    let (h1, l1) = pow_a_mul(z, h0);
    pow_fast_sum(POW_Q_1[0], h1, l1)
}

/// exp(y) for |y| < 2^-12.52, relative error below 2^-122.29.
fn pow_q_2(y: &PowDint) -> PowDint {
    let mut r = pow_mul_dint_11(y, &POW_Q_2[0]);
    r = pow_add_dint_11(r.lo, &POW_Q_2[1], &r);
    r = pow_mul_dint_11(y, &r);
    r = pow_add_dint_11(r.lo, &POW_Q_2[2], &r);
    r = pow_mul_dint_11(y, &r);
    r = pow_add_dint(&POW_Q_2[3], &r);
    r = pow_mul_dint(y, &r);
    r = pow_add_dint(&POW_Q_2[4], &r);
    r = pow_mul_dint(y, &r);
    r = pow_add_dint(&POW_Q_2[5], &r);
    r = pow_mul_dint(y, &r);
    r = pow_add_dint(&POW_Q_2[6], &r);
    r = pow_mul_dint(y, &r);
    pow_add_dint(&POW_Q_2[7], &r)
}

/// exp(y) for |y| < 0.00016923, error below 2^-241.11.
fn pow_q_3(y: &PowQint) -> PowQint {
    let mut r = pow_mul_qint_11(y, &POW_Q_3[0]);
    r = pow_add_qint_22(&POW_Q_3[1], &r);
    for c in &POW_Q_3[2..7] {
        r = pow_mul_qint_22(y, &r);
        r = pow_add_qint_22(c, &r);
    }
    for c in &POW_Q_3[7..12] {
        r = pow_mul_qint_33(y, &r);
        r = pow_add_qint(c, &r);
    }
    for c in &POW_Q_3[12..15] {
        r = pow_mul_qint(y, &r);
        r = pow_add_qint(c, &r);
    }
    r
}

/// log(1+z) - z for |z| <= 33*2^-13, as ph + pl.
#[inline(always)]
fn pow_p_1(z: f64) -> (f64, f64) {
    let (wh, wl) = pow_a_mul(z, z);
    let t = fma(POW_P_1[5], z, POW_P_1[4]);
    let mut u = fma(POW_P_1[3], z, POW_P_1[2]);
    let mut v = fma(POW_P_1[1], z, POW_P_1[0]);
    u = fma(t, wh, u);
    v = fma(u, wh, v);
    u = v * wh;
    (-0.5 * wh, fma(u, z, -0.5 * wl))
}

/// log(1+z) for |z| <= 2^-13 with a zero low limb, relative error below
/// 2^-124.82.
fn pow_p_2(z: &PowDint) -> PowDint {
    let mut r = pow_mul_dint_11(z, &POW_P_2[0]);
    r = pow_add_dint_11(r.lo, &POW_P_2[1], &r);
    r = pow_mul_dint_11(z, &r);
    r = pow_add_dint_11(r.lo, &POW_P_2[2], &r);
    r = pow_mul_dint_11(z, &r);
    r = pow_add_dint_11(r.lo, &POW_P_2[3], &r);
    r = pow_mul_dint_11(z, &r);
    r = pow_add_dint(&POW_P_2[4], &r);
    r = pow_mul_dint_21(&r, z);
    r = pow_add_dint(&POW_P_2[5], &r);
    r = pow_mul_dint_21(&r, z);
    r = pow_add_dint(&POW_P_2[6], &r);
    r = pow_mul_dint_21(&r, z);
    r = pow_add_dint(&POW_P_2[7], &r);
    r = pow_mul_dint_21(&r, z);
    r = pow_add_dint(&POW_P_2[8], &r);
    pow_mul_dint_21(&r, z)
}

/// log(1+z) for |z| <= 2^-13 with only the upper limb non-zero, relative
/// error below 2^-252.66.
fn pow_p_3(z: &PowQint) -> PowQint {
    let mut r = pow_mul_qint_11(&POW_P_3[0], z);
    r = pow_add_qint_22(&POW_P_3[1], &r);
    for c in &POW_P_3[2..4] {
        r = pow_mul_qint_11(&r, z);
        r = pow_add_qint_22(c, &r);
    }
    for c in &POW_P_3[4..8] {
        r = pow_mul_qint_21(&r, z);
        r = pow_add_qint_22(c, &r);
    }
    for c in &POW_P_3[8..14] {
        r = pow_mul_qint_31(&r, z);
        r = pow_add_qint(c, &r);
    }
    for c in &POW_P_3[14..18] {
        r = pow_mul_qint_41(&r, z);
        r = pow_add_qint(c, &r);
    }
    pow_mul_qint_41(&r, z)
}

/// log(x) as h + l for 2^-1074 <= x < 2^1024, and whether 1/sqrt(2) < x <
/// sqrt(2) cancelled enough to need the larger error bound (the C's
/// return value, used as an index).
fn pow_log_1(x: f64) -> (f64, f64, usize) {
    let xu = x.to_bits();
    let mut m = xu & (!0u64 >> 12);
    let mut e = ((xu >> 52) & 0x7ff) as i64;
    let tu: u64;
    if e != 0 {
        tu = m | (0x3ffu64 << 52);
        m += 1u64 << 52;
        e -= 0x3ff;
    } else {
        // subnormal x
        let k = m.leading_zeros() - 11;
        e = -0x3fe - k as i64;
        m <<= k;
        tu = m | (0x3ffu64 << 52);
    }
    // now x = 2^e * t = 2^(e-52) * m with 1 <= t < 2, 2^52 <= m < 2^53
    let mut t = f64::from_bits(tu);
    // if m > sqrt(2), halve it so that 1/sqrt(2) < t < sqrt(2)
    let c = (m >= 0x16a09e667f3bcd) as usize;
    const CY: [f64; 2] = [1.0, 0.5];
    const CM: [u32; 2] = [44, 45];
    e += c as i64;
    let ee = e as f64;
    let i = (m >> CM[c]) as usize; // 181 <= i <= 362
    t *= CY[c];
    let r = POW_INVERSE[i - 181];
    let l1 = POW_LOG_INV[i - 181][0];
    let l2 = POW_LOG_INV[i - 181][1];
    let z = fma(r, t, -1.0);
    const LOG2_H: f64 = hf!("0x1.62e42fefa38p-1");
    const LOG2_L: f64 = hf!("0x1.ef35793c7673p-45");
    let th = fma(ee, LOG2_H, l1);
    let tl = fma(ee, LOG2_L, l2);
    let (h, l) = pow_fast_sum(th, z, tl);
    let (ph, pl) = pow_p_1(z);
    let (h, l) = pow_fast_sum(h, ph, l + pl);
    if e == 0 && l.abs() > h.abs() * hf!("0x1p-24") {
        let (h, l) = fasttwosum(h, l);
        return (h, l, 1);
    }
    (h, l, 0)
}

/// log(x), relative error below 2^-122.88.
fn pow_log_2(x0: &PowDint) -> PowDint {
    let mut x = *x0;
    let mut e = x.ex;
    // first lookup index i = floor(x * 2^7)
    let i: usize = if x.hi > 0xb504f333f9de6484 {
        // hi/2^63 > sqrt(2)
        e += 1;
        (x.hi >> (63 + 1 - 7)) as usize
    } else {
        (x.hi >> (63 - 7)) as usize
    };
    // now 90 <= i <= 181
    x.ex -= e;
    let mut z = pow_mul_dint_11(&x, &POW_INVERSE_2_1[i - 90]); // exact
    // second lookup index j = floor(x * 2^13)
    let j = (z.hi >> (63 - 13 - z.ex)) as usize;
    z = pow_mul_dint_11(&z, &POW_INVERSE_2_2[j - 8128]); // exact
    z = pow_add_dint(&POW_D_M_ONE, &z); // z - 1, exact
    let mut r = pow_mul_dint_int64(&POW_D_LOG2, e);
    let mut p = pow_p_2(&z);
    p = pow_add_dint(&POW_LOG_INV_2_2[j - 8128], &p);
    p = pow_add_dint(&POW_LOG_INV_2_1[i - 90], &p);
    r = pow_add_dint(&p, &r);
    r
}

/// log(x), relative error below 2^-250.74.
fn pow_log_3(x0: &PowQint) -> PowQint {
    let mut x = *x0;
    let mut e = x.ex;
    let i: usize = if x.hh > 0xb504f333f9de6484 {
        e += 1;
        (x.hh >> (63 + 1 - 7)) as usize
    } else {
        (x.hh >> (63 - 7)) as usize
    };
    x.ex -= e;
    let mut z = pow_mul_qint(&x, &POW_INVERSE_3_1[i - 90]); // exact
    let j = (z.hh >> (63 - 13 - z.ex)) as usize;
    z = pow_mul_qint(&z, &POW_INVERSE_3_2[j - 8128]); // exact
    z = pow_add_qint(&POW_Q_M_ONE, &z);
    let mut r = pow_mul_qint_2(e, &POW_Q_LOG2);
    let mut p = pow_p_3(&z);
    p = pow_add_qint(&POW_LOG_INV_3_2[j - 8128], &p);
    p = pow_add_qint(&POW_LOG_INV_3_1[i - 90], &p);
    r = pow_add_qint(&p, &r);
    r
}

/// exp(rh + rl) * s as eh + el, for RHO1 <= rh <= RHO2; NaN outside that
/// range where the first phase cannot decide.
fn pow_exp_1(rh: f64, rl: f64, s: f64) -> (f64, f64) {
    const RHO0: f64 = hf!("-0x1.74910ee4e8a27p+9");
    // RHO1 raised from -0x1.577453f1799a6p+9 to avoid a spurious underflow
    // in el (set experimentally in the C).
    const RHO1: f64 = hf!("-0x1.483b8cca421afp+9");
    const RHO2: f64 = hf!("0x1.62e42e709a95bp+9");
    const RHO3: f64 = hf!("0x1.62e4316ea5df9p+9");
    if rh.is_nan() || rh > RHO2 {
        if !rh.is_nan() && rh > RHO3 {
            // certain overflow
            let v = hf!("0x1.fffffffffffffp+1023") * s;
            return (v, v);
        }
        // overflow or not: defer to the second phase
        return (f64::NAN, f64::NAN);
    }
    if rh < RHO1 {
        if rh < RHO0 {
            return (0.0 * s, hf!("0x1p-1074") * (0.5 * s));
        }
        return (f64::NAN, f64::NAN);
    }
    const INVLOG2: f64 = hf!("0x1.71547652b82fep+12");
    let k = pow_roundeven(rh * INVLOG2);
    const LOG2H: f64 = hf!("0x1.62e42fefa39efp-13");
    const LOG2L: f64 = hf!("0x1.abc9e3b39803fp-68");
    let zh = fma(LOG2H, -k, rh);
    let zl = fma(LOG2L, -k, rl);
    let kk = k as i64;
    let mm = (kk >> 12) + 0x3ff;
    let i2 = ((kk >> 6) & 0x3f) as usize;
    let i1 = (kk & 0x3f) as usize;
    let (t1h, t1l) = (POW_T1[i2][0], POW_T1[i2][1]);
    let (t2h, t2l) = (POW_T2[i1][0], POW_T2[i1][1]);
    let (eh, el) = pow_d_mul(t2h, t2l, t1h, t1l);
    let (qh, ql) = pow_q_1(zh + zl);
    let (eh, el) = pow_d_mul(eh, el, qh, ql);
    // 1 < mm < 2047 here
    let d = f64::from_bits((mm as u64) << 52) * s;
    (eh * d, el * d)
}

/// exp(x) for |x| < 744.45, relative error below 2^-121.70.
fn pow_exp_2(x: &PowDint) -> PowDint {
    if x.ex >= 10 {
        // underflow or overflow
        let mut r = *x;
        r.ex = if x.sgn == 0x1 { -1076 } else { 1025 };
        r.sgn = 0;
        return r;
    }
    let kd = pow_mul_dint_11(x, &POW_D_LOG2_INV);
    let k = pow_dint_toi(&kd); // trunc(x * 2^12 / log(2))
    let mut kl = pow_mul_dint_int64(&POW_D_LOG2, k);
    kl.ex -= 12;
    kl.sgn = (kl.sgn == 0) as u64;
    let y = pow_add_dint(x, &kl); // exact (Sterbenz)
    let mm = k >> 12;
    let i2 = ((k >> 6) & 0x3f) as usize;
    let i1 = (k & 0x3f) as usize;
    let mut r = pow_q_2(&y);
    r = pow_mul_dint(&POW_T1_2[i2], &r);
    r = pow_mul_dint(&POW_T2_2[i1], &r);
    r.ex += mm;
    r
}

/// exp(x) for |x| < 1024, relative error below 2^-241.10.
fn pow_exp_3(x: &PowQint) -> PowQint {
    let kq = pow_mul_qint_11(x, &POW_Q_LOG2_INV);
    let k = pow_qint_toi(&kq);
    let mut kl = pow_mul_qint_2(k, &POW_Q_LOG2);
    kl.ex -= 12;
    kl.sgn = (kl.sgn == 0) as u64;
    let y = pow_add_qint(x, &kl); // exact (Sterbenz)
    let mm = k >> 12;
    let i2 = ((k >> 6) & 0x3f) as usize;
    let i1 = (k & 0x3f) as usize;
    let mut r = pow_q_3(&y);
    r = pow_mul_qint(&POW_T1_3[i2], &r);
    r = pow_mul_qint(&POW_T2_3[i1], &r);
    r.ex += mm;
    r
}

/// x^y when it is exact or a midpoint (fits in 54 bits), given z, an
/// approximation of x^y with relative error below 2^-117. Algorithm
/// detectRoundingBoundaryCase from Lauter and Lefevre. `exact`: whether
/// x^y is exactly representable.
fn pow_exact_pow(x: f64, y: f64, z: &PowDint, exact: bool) -> Option<f64> {
    let s: i64 = if z.sgn != 0 { -1 } else { 1 };
    let (ex, mut m) = pow_extract(x); // x = 2^ex * m, m odd
    if m == 1 {
        // x is a power of 2
        let g = ex as f64 * y;
        if pow_is_int(g) {
            let r = if g <= -1075.0 {
                s as f64 * hf!("0x1p-1074") * 0.5 // underflow
            } else if 1024.0 <= g {
                s as f64 * (hf!("0x1p+1023") + hf!("0x1p+1023")) // overflow
            } else {
                pow_pow2(if z.sgn != 0 { -1.0 } else { 1.0 }, g as i64)
            };
            return Some(r);
        }
        return None;
    }
    if !(0.0..=34.0).contains(&y) {
        return None;
    }
    let (f, n) = pow_extract(y); // y = 2^f * n, n odd
    if n > 34 || f < -5 {
        return None;
    }
    if f < 0 {
        // case (b): ex must be divisible by 2^-f
        if (ex as u64) & (!0u64 >> (64 + f)) != 0 {
            return None;
        }
        let g = ((ex >> -f) as u64).wrapping_mul(n) as i64; // ex * y
        let (gg, k) = pow_round_54(z); // z rounds to k * 2^gg
        if !exact {
            // return None if |2^gg * k - z| >= 2^-116 * z
            let cnt = (k as u64).leading_zeros();
            let mut d = PowDint { hi: (k as u64) << cnt, lo: 0, ex: gg + 63 - cnt as i64, sgn: 1 - z.sgn };
            d = pow_add_dint(z, &d); // exact (Sterbenz)
            d.ex += 116;
            if pow_cmp_dint_abs(&d, z) >= 0 {
                return None;
            }
        }
        if gg > g {
            return None;
        }
        // is k an odd number times 2^(g - gg)?
        let sh = (g - gg) as u32;
        if (k as u64) & !((!1u64).wrapping_shl(sh)) == 1u64.wrapping_shl(sh) {
            return Some(pow_pow2((k.wrapping_shr(sh) * s) as f64, g));
        }
        return None;
    }
    // case (a): y is an integer, 2 <= y <= 34; k = m^t must fit in 54 bits
    let mut t: u64 = n << f;
    let mut k: i64 = 1;
    while t != 0 {
        if t & 0x1 != 0 {
            let p = m as i128 * k as i128;
            if p > i64::MAX as i128 || p < i64::MIN as i128 {
                return None;
            }
            k = p as i64;
        }
        t >>= 1;
        if t != 0 {
            m = m.checked_mul(m)?;
        }
    }
    if k >> 54 != 0 {
        return None;
    }
    let g = (ex as u64).wrapping_mul(n << f) as i64;
    Some(pow_pow2((k * s) as f64, g))
}

/// Whether x^y is exact (exactly representable), for x > 0 and finite y.
fn pow_is_exact(x: f64, y: f64) -> bool {
    // x^y can only be exact when (a) |x| = 1, (b) y is an integer with
    // 0 <= y <= 33, (c) y < 0 and x = 2^e with |y| = n * 2^-k, 2^k | e, or
    // (d) y > 0 with y = n * 2^f, -5 <= f <= -1, 1 <= n <= 33. In (b)-(d)
    // the low 42 bits of y's encoding are zero: an early exit.
    let vu = x.to_bits();
    let wu = y.to_bits();
    if (vu << 1) != 0x7fe0000000000000 && (wu << 22) != 0 {
        return false;
    }
    if (vu << 1) == 0x7fe0000000000000 {
        return true; // |x| = 1
    }
    // XMAX[y] for 1 <= y <= 33: the largest odd m with m^y below 2^53
    const XMAX: [u64; 34] = [
        0, 0xffffffffffffffff, 94906265, 208063, 9741, 1551, 455, 189, 97, 59, 39, 27, 21, 15, 13,
        11, 9, 7, 7, 5, 5, 5, 5, 4, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3,
    ];
    if y >= 0.0 && pow_is_int(y) {
        let mut m = vu & 0xfffffffffffff;
        let mut e = ((vu << 1) >> 53) as i64 - 0x433;
        if e >= -1074 {
            m |= 0x10000000000000;
        } else {
            e += 1; // subnormal
        }
        let t = m.trailing_zeros();
        m >>= t;
        e += t as i64;
        if y == 0.0 || y == 1.0 {
            return true;
        }
        if m == 1 {
            let ye = y * e as f64;
            return (-1074.0..1024.0).contains(&ye);
        }
        if !(0.0..=33.0).contains(&y) {
            return false;
        }
        let y_int = y as i64;
        if m > XMAX[y_int as usize] {
            return false;
        }
        // The C computes m^y here, then takes the bit length of m (not of
        // m^y); the same is done here.
        let t = 64 - m.leading_zeros() as i64;
        let ez = e * y_int + t;
        if ez <= -1074 || 1024 < ez {
            return false;
        }
        return e * y_int >= -1074;
    }
    let mut n = wu & 0xfffffffffffff;
    let mut f = ((wu << 1) >> 53) as i64 - 0x433;
    if f >= -1074 {
        n |= 0x10000000000000;
    } else {
        f += 1;
    }
    let t = n.trailing_zeros();
    n >>= t;
    f += t as i64;
    // |y| = n * 2^f with n odd
    let mut m = vu & 0xfffffffffffff;
    let mut e = ((vu << 1) >> 53) as i64 - 0x433;
    if e >= -1074 {
        m |= 0x10000000000000;
    } else {
        e += 1;
    }
    let t = m.trailing_zeros();
    m >>= t;
    e += t as i64;
    // |x| = m * 2^e with m odd
    if y < 0.0 {
        // only x = 2^e with n*e*2^f an integer can be exact
        if m != 1 {
            return false;
        }
        let ez: i64 = if f >= 0 {
            if f < 12 { (n.wrapping_neg().wrapping_mul(e as u64) << f) as i64 } else { 1024 }
        } else {
            let t = (e as u64).trailing_zeros() as i64;
            if -f > t {
                return false; // 2^-f does not divide e
            }
            (((-e) >> (-f)) as u64).wrapping_mul(n) as i64
        };
        return (-1074..1024).contains(&ez);
    }
    // y > 0 is not an integer: y = n * 2^f with n odd and f < 0, so x must
    // be an exact (2^-f)th power
    while f != 0 {
        f += 1;
        if e & 1 != 0 {
            return false;
        }
        e /= 2;
        let dm = m as f64;
        let r = sqrt(dm);
        // round(r), halves away from zero (r > 0)
        let mut s = pow_roundeven(r);
        if s - r == -0.5 {
            s += 1.0;
        }
        if s * s != dm {
            return false;
        }
        m = s as u64;
    }
    // |x^y| = (m * 2^e)^n with m and n odd
    if m > 1 {
        if 33 < n {
            return false;
        }
        if m > XMAX[n as usize] {
            return false;
        }
    }
    let mut my = m;
    let mut n0 = n;
    while n0 > 1 {
        n0 -= 1;
        my = my.wrapping_mul(m);
    }
    let t = 64 - my.leading_zeros() as i64; // bits of m^n
    let en = e * (n as i32) as i64;
    -1074 <= en && en + t <= 1024
}

/// x^y, correctly rounded.
pub fn cr_pow(x: f64, y: f64) -> f64 {
    let mut s = 1.0; // sign of the result
    let x0 = x;
    let mut x = x;
    let xu = x.to_bits();
    let yu = y.to_bits();

    if xu >= 0x7ff0000000000000 || yu >= 0x7ff0000000000000 {
        // (negative x lands here too, as in the C)
        if x.is_nan() {
            // IEEE 754-2019: pow(x, +-0) = 1 unless x is a signaling NaN
            if y == 0.0 && !pow_is_signaling(x) {
                return 1.0;
            }
            return x + x;
        }
        if y.is_nan() {
            // pow(1, y) = 1 for any y, even a quiet NaN
            if x == 1.0 && !pow_is_signaling(y) {
                return 1.0;
            }
            return y + y;
        }
        match xu {
            0x7ff0000000000000 => {
                // x = +inf
                if y == 0.0 {
                    return 1.0;
                }
                if y < 0.0 {
                    return 0.0;
                }
                if y > 0.0 {
                    return f64::INFINITY;
                }
            }
            0xfff0000000000000 => {
                // x = -inf
                if yu == 0x7ff0000000000000 {
                    return y; // -inf^inf = inf
                }
                if yu == 0xfff0000000000000 {
                    return 0.0; // -inf^-inf = +0
                }
                if pow_is_int(y) && !pow_is_int(y * 0.5) {
                    // y an odd integer
                    return if y < 0.0 { -0.0 } else { f64::NEG_INFINITY };
                }
                if y < 0.0 {
                    return 0.0;
                }
                if y > 0.0 {
                    return f64::INFINITY;
                }
            }
            _ => {}
        }
        match yu {
            0x7ff0000000000000 => {
                // y = +inf
                if x == 0.0 {
                    return 0.0;
                }
                if x == -1.0 || x == 1.0 {
                    return 1.0;
                }
                if -1.0 < x && x < 1.0 {
                    return 0.0;
                }
                if !(-1.0..=1.0).contains(&x) {
                    return f64::INFINITY;
                }
            }
            0xfff0000000000000 => {
                // y = -inf
                if x == 0.0 {
                    return f64::INFINITY;
                }
                if x == -1.0 || x == 1.0 {
                    return 1.0;
                }
                if -1.0 < x && x < 1.0 {
                    return f64::INFINITY;
                }
                if !(-1.0..=1.0).contains(&x) {
                    return 0.0;
                }
            }
            _ => {}
        }
    } // from now on x and y are finite

    if x <= 0.0 {
        if y == 0.0 {
            return 1.0;
        }
        match xu {
            0x0 => {
                // x = +0
                if pow_is_int(y) && !pow_is_int(y * 0.5) {
                    return if y < 0.0 { f64::INFINITY } else { 0.0 };
                }
                if y > 0.0 {
                    return 0.0;
                }
                return f64::INFINITY;
            }
            0x8000000000000000 => {
                // x = -0
                if pow_is_int(y) && !pow_is_int(y * 0.5) {
                    return if y < 0.0 { f64::NEG_INFINITY } else { -0.0 };
                }
                if y > 0.0 {
                    return 0.0;
                }
                return f64::INFINITY;
            }
            _ => {}
        }
        if !pow_is_int(y) {
            return f64::NAN;
        }
        // the sign: -1 for y odd
        let y_parity = if y.abs() >= hf!("0x1p+53") { 0 } else { (y as i64) & 0x1 };
        s = if y_parity != 0 { -1.0 } else { 1.0 };
        x = -x;
    }

    // First phase: double-double (reference [5], Algorithm phase_1).
    let (mut lh, mut ll, cancel) = pow_log_1(x);
    // avoid a spurious underflow or overflow in y * log(x)
    let ey = ((yu >> 52) & 0x7ff) as i32;
    if !(0x36..0x7f5).contains(&ey) {
        lh = f64::NAN;
        ll = f64::NAN;
    }
    let (rh, rl) = pow_s_mul(y, lh, ll);
    let (res_h, res_l) = pow_exp_1(rh, rl, s);
    // error bounds 2^-63.797 and 2^-57.579
    const ERR: [f64; 2] = [hf!("0x1.27p-64"), hf!("0x1.57p-58")];
    let res_min = res_h + fma(ERR[cancel], -res_h, res_l);
    let res_max = res_h + fma(ERR[cancel], res_h, res_l);
    let exact = pow_is_exact(x, y);
    if res_min == res_max {
        return res_max;
    }
    if y == 1.0 {
        return s * x;
    }
    if y == 2.0 {
        return x * x;
    }
    if y == 0.5 {
        return sqrt(x);
    }
    if y == 0.0 {
        return 1.0;
    }

    // Second phase: 128 bits.
    let mut xd = pow_dint_fromd(x);
    let yd = pow_dint_fromd(y);
    xd.sgn = 0x0;
    let mut r = pow_log_2(&xd);
    r = pow_mul_dint_21(&r, &yd);
    r = pow_exp_2(&r); // x^y with relative error below 2^-113.17
    if r.ex < -1075 {
        return 0.5 * (s * hf!("0x1p-1074")); // underflow
    }
    let rd = if r.ex < -1022 {
        // subnormal: 1 <= ex <= 53
        let ex = (-(1022 + r.ex)) as u64;
        let m = (r.lo >> (10 + ex)) | (r.hi << (54 - ex));
        m.wrapping_add(14) > 2 * 14
    } else {
        const ERR_BND_2: u64 = 28;
        // the 64 bits after the round bit
        let lo = (r.lo >> 10) | (r.hi << 54);
        lo.wrapping_add(ERR_BND_2) > 2 * ERR_BND_2
    };
    r.sgn = (s == -1.0) as u64;
    if rd {
        return pow_dint_tod(&r);
    }
    // exact and midpoint results
    if let Some(e) = pow_exact_pow(x0, y, &r, exact) {
        return e;
    }

    // Third phase: 256 bits, for the hard-to-round cases.
    let mut qx = pow_qint_fromd(x);
    let qy = pow_qint_fromd(y);
    qx.sgn = 0x0;
    let mut qr = pow_log_3(&qx);
    qr = pow_mul_qint_41(&qr, &qy);
    if qr.ex >= 10 {
        // |y log x| >= 1024: underflow or overflow
        return if qr.sgn == 0 { hf!("0x1p+1023") + hf!("0x1p+1023") } else { hf!("0x1p-1074") * 0.5 };
    }
    let mut qz = pow_exp_3(&qr); // relative error below 2^-240.07
    const ERR_BND_3: u64 = 60;
    let r1 = (qz.hh << 54) | (qz.hl >> 10);
    let r2 = (qz.hl << 54) | (qz.lh >> 10);
    let r3 = (qz.lh << 54) | (qz.ll >> 10);
    let rd = !((r1 == 0 && r2 == 0 && r3 <= ERR_BND_3)
        || (!r1 == 0 && !r2 == 0 && r3.wrapping_add(2 * ERR_BND_3) <= ERR_BND_3));
    if !rd && qr.ex < -56 {
        // x^y very close to 1: exp(qr) rounds to nextbelow(1), 1 or
        // nextabove(1)
        return if qr.sgn == 0x0 { 1.0 + hf!("0x1p-100") } else { 1.0 - hf!("0x1p-100") };
    }
    // DEVIATION FROM THE C (commit e2e6db2d): when !rd here, the C prints
    // "Unexpected worst-case found" and exits. No input is known to reach
    // that point; the port rounds the 256-bit value as in the rd case.
    qz.sgn = (s == -1.0) as u64;
    qz.ll &= !0u64 << 10;
    pow_qint_tod(&mut qz)
}

// pow's tables, generated from pow.h, dint.h and qint.h.

const POW_INVERSE: [f64; 182] = [
    hf!("0x1.69p+0"),
    hf!("0x1.67p+0"),
    hf!("0x1.65p+0"),
    hf!("0x1.63p+0"),
    hf!("0x1.61p+0"),
    hf!("0x1.5fp+0"),
    hf!("0x1.5ep+0"),
    hf!("0x1.5cp+0"),
    hf!("0x1.5ap+0"),
    hf!("0x1.58p+0"),
    hf!("0x1.56p+0"),
    hf!("0x1.54p+0"),
    hf!("0x1.53p+0"),
    hf!("0x1.51p+0"),
    hf!("0x1.4fp+0"),
    hf!("0x1.4ep+0"),
    hf!("0x1.4cp+0"),
    hf!("0x1.4ap+0"),
    hf!("0x1.48p+0"),
    hf!("0x1.47p+0"),
    hf!("0x1.45p+0"),
    hf!("0x1.44p+0"),
    hf!("0x1.42p+0"),
    hf!("0x1.4p+0"),
    hf!("0x1.3fp+0"),
    hf!("0x1.3dp+0"),
    hf!("0x1.3cp+0"),
    hf!("0x1.3ap+0"),
    hf!("0x1.39p+0"),
    hf!("0x1.37p+0"),
    hf!("0x1.36p+0"),
    hf!("0x1.34p+0"),
    hf!("0x1.33p+0"),
    hf!("0x1.32p+0"),
    hf!("0x1.3p+0"),
    hf!("0x1.2fp+0"),
    hf!("0x1.2dp+0"),
    hf!("0x1.2cp+0"),
    hf!("0x1.2bp+0"),
    hf!("0x1.29p+0"),
    hf!("0x1.28p+0"),
    hf!("0x1.27p+0"),
    hf!("0x1.25p+0"),
    hf!("0x1.24p+0"),
    hf!("0x1.23p+0"),
    hf!("0x1.21p+0"),
    hf!("0x1.2p+0"),
    hf!("0x1.1fp+0"),
    hf!("0x1.1ep+0"),
    hf!("0x1.1cp+0"),
    hf!("0x1.1bp+0"),
    hf!("0x1.1ap+0"),
    hf!("0x1.19p+0"),
    hf!("0x1.17p+0"),
    hf!("0x1.16p+0"),
    hf!("0x1.15p+0"),
    hf!("0x1.14p+0"),
    hf!("0x1.13p+0"),
    hf!("0x1.12p+0"),
    hf!("0x1.1p+0"),
    hf!("0x1.0fp+0"),
    hf!("0x1.0ep+0"),
    hf!("0x1.0dp+0"),
    hf!("0x1.0cp+0"),
    hf!("0x1.0bp+0"),
    hf!("0x1.0ap+0"),
    hf!("0x1.09p+0"),
    hf!("0x1.08p+0"),
    hf!("0x1.07p+0"),
    hf!("0x1.06p+0"),
    hf!("0x1.05p+0"),
    hf!("0x1.04p+0"),
    hf!("0x1.03p+0"),
    hf!("0x1.02p+0"),
    hf!("0x1.00p+0"),
    hf!("0x1.00p+0"),
    hf!("0x1.fdp-1"),
    hf!("0x1.fbp-1"),
    hf!("0x1.f9p-1"),
    hf!("0x1.f7p-1"),
    hf!("0x1.f5p-1"),
    hf!("0x1.f3p-1"),
    hf!("0x1.f1p-1"),
    hf!("0x1.fp-1"),
    hf!("0x1.eep-1"),
    hf!("0x1.ecp-1"),
    hf!("0x1.eap-1"),
    hf!("0x1.e8p-1"),
    hf!("0x1.e6p-1"),
    hf!("0x1.e5p-1"),
    hf!("0x1.e3p-1"),
    hf!("0x1.e1p-1"),
    hf!("0x1.dfp-1"),
    hf!("0x1.ddp-1"),
    hf!("0x1.dcp-1"),
    hf!("0x1.dap-1"),
    hf!("0x1.d8p-1"),
    hf!("0x1.d7p-1"),
    hf!("0x1.d5p-1"),
    hf!("0x1.d3p-1"),
    hf!("0x1.d2p-1"),
    hf!("0x1.dp-1"),
    hf!("0x1.cep-1"),
    hf!("0x1.cdp-1"),
    hf!("0x1.cbp-1"),
    hf!("0x1.c9p-1"),
    hf!("0x1.c8p-1"),
    hf!("0x1.c6p-1"),
    hf!("0x1.c5p-1"),
    hf!("0x1.c3p-1"),
    hf!("0x1.c2p-1"),
    hf!("0x1.cp-1"),
    hf!("0x1.bfp-1"),
    hf!("0x1.bdp-1"),
    hf!("0x1.bcp-1"),
    hf!("0x1.bap-1"),
    hf!("0x1.b9p-1"),
    hf!("0x1.b7p-1"),
    hf!("0x1.b6p-1"),
    hf!("0x1.b4p-1"),
    hf!("0x1.b3p-1"),
    hf!("0x1.b1p-1"),
    hf!("0x1.bp-1"),
    hf!("0x1.aep-1"),
    hf!("0x1.adp-1"),
    hf!("0x1.acp-1"),
    hf!("0x1.aap-1"),
    hf!("0x1.a9p-1"),
    hf!("0x1.a7p-1"),
    hf!("0x1.a6p-1"),
    hf!("0x1.a5p-1"),
    hf!("0x1.a3p-1"),
    hf!("0x1.a2p-1"),
    hf!("0x1.a1p-1"),
    hf!("0x1.9fp-1"),
    hf!("0x1.9ep-1"),
    hf!("0x1.9dp-1"),
    hf!("0x1.9cp-1"),
    hf!("0x1.9ap-1"),
    hf!("0x1.99p-1"),
    hf!("0x1.98p-1"),
    hf!("0x1.96p-1"),
    hf!("0x1.95p-1"),
    hf!("0x1.94p-1"),
    hf!("0x1.93p-1"),
    hf!("0x1.91p-1"),
    hf!("0x1.9p-1"),
    hf!("0x1.8fp-1"),
    hf!("0x1.8ep-1"),
    hf!("0x1.8dp-1"),
    hf!("0x1.8bp-1"),
    hf!("0x1.8ap-1"),
    hf!("0x1.89p-1"),
    hf!("0x1.88p-1"),
    hf!("0x1.87p-1"),
    hf!("0x1.86p-1"),
    hf!("0x1.84p-1"),
    hf!("0x1.83p-1"),
    hf!("0x1.82p-1"),
    hf!("0x1.81p-1"),
    hf!("0x1.8p-1"),
    hf!("0x1.7fp-1"),
    hf!("0x1.7ep-1"),
    hf!("0x1.7cp-1"),
    hf!("0x1.7bp-1"),
    hf!("0x1.7ap-1"),
    hf!("0x1.79p-1"),
    hf!("0x1.78p-1"),
    hf!("0x1.77p-1"),
    hf!("0x1.76p-1"),
    hf!("0x1.75p-1"),
    hf!("0x1.74p-1"),
    hf!("0x1.73p-1"),
    hf!("0x1.72p-1"),
    hf!("0x1.71p-1"),
    hf!("0x1.7p-1"),
    hf!("0x1.6fp-1"),
    hf!("0x1.6ep-1"),
    hf!("0x1.6dp-1"),
    hf!("0x1.6cp-1"),
    hf!("0x1.6bp-1"),
    hf!("0x1.6ap-1"),
];

const POW_LOG_INV: [[f64; 2]; 182] = [
    [hf!("-0x1.5ff3070a79p-2"), hf!("-0x1.e9e439f105039p-45")],
    [hf!("-0x1.5a42ab0f4dp-2"), hf!("0x1.e63af2df7ba69p-50")],
    [hf!("-0x1.548a2c3addp-2"), hf!("-0x1.3167e63081cf7p-45")],
    [hf!("-0x1.4ec97326p-2"), hf!("-0x1.34d7aaf04d104p-45")],
    [hf!("-0x1.4900680401p-2"), hf!("0x1.8bccffe1a0f8cp-44")],
    [hf!("-0x1.432ef2a04fp-2"), hf!("0x1.fb129931715adp-44")],
    [hf!("-0x1.404308686ap-2"), hf!("-0x1.f8ef43049f7d3p-44")],
    [hf!("-0x1.3a64c55694p-2"), hf!("-0x1.7a71cbcd735dp-44")],
    [hf!("-0x1.347dd9a988p-2"), hf!("0x1.5594dd4c58092p-45")],
    [hf!("-0x1.2e8e2bae12p-2"), hf!("0x1.67b1e99b72bd8p-45")],
    [hf!("-0x1.2895a13de8p-2"), hf!("-0x1.a8d7ad24c13fp-44")],
    [hf!("-0x1.22941fbcf8p-2"), hf!("0x1.a6976f5eb0963p-44")],
    [hf!("-0x1.1f8ff9e48ap-2"), hf!("-0x1.7946c040cbe77p-45")],
    [hf!("-0x1.1980d2dd42p-2"), hf!("-0x1.b7b3a7a361c9ap-45")],
    [hf!("-0x1.136870293bp-2"), hf!("0x1.d3e8499d67123p-44")],
    [hf!("-0x1.1058bf9ae5p-2"), hf!("0x1.4ab9d817d52cdp-44")],
    [hf!("-0x1.0a324e2739p-2"), hf!("-0x1.c6bee7ef4030ep-47")],
    [hf!("-0x1.0402594b4dp-2"), hf!("-0x1.036b89ef42d7fp-48")],
    [hf!("-0x1.fb9186d5e4p-3"), hf!("0x1.d572aab993c87p-47")],
    [hf!("-0x1.f550a564b8p-3"), hf!("0x1.323e3a09202fep-45")],
    [hf!("-0x1.e8c0252aa6p-3"), hf!("0x1.6805b80e8e6ffp-45")],
    [hf!("-0x1.e27076e2bp-3"), hf!("0x1.a342c2af0003cp-44")],
    [hf!("-0x1.d5c216b4fcp-3"), hf!("0x1.1ba91bbca681bp-45")],
    [hf!("-0x1.c8ff7c79aap-3"), hf!("0x1.7794f689f8434p-45")],
    [hf!("-0x1.c2968558c2p-3"), hf!("0x1.cfd73dee38a4p-45")],
    [hf!("-0x1.b5b519e8fcp-3"), hf!("0x1.4b722ec011f31p-44")],
    [hf!("-0x1.af3c94e80cp-3"), hf!("0x1.a4e633fcd9066p-52")],
    [hf!("-0x1.a23bc1fe2cp-3"), hf!("0x1.539cd91dc9f0bp-44")],
    [hf!("-0x1.9bb362e7ep-3"), hf!("0x1.1f2a8a1ce0ffcp-45")],
    [hf!("-0x1.8e928de886p-3"), hf!("-0x1.a8154b13d72d5p-44")],
    [hf!("-0x1.87fa06520cp-3"), hf!("-0x1.22120401202fcp-44")],
    [hf!("-0x1.7ab890210ep-3"), hf!("0x1.bdb9072534a58p-45")],
    [hf!("-0x1.740f8f5404p-3"), hf!("0x1.0b66c99018aa1p-44")],
    [hf!("-0x1.6d60fe719ep-3"), hf!("0x1.bc6e557134767p-44")],
    [hf!("-0x1.5ff3070a7ap-3"), hf!("0x1.8586f183bebf2p-44")],
    [hf!("-0x1.59338d9982p-3"), hf!("-0x1.0ba68b7555d4ap-48")],
    [hf!("-0x1.4ba36f39a6p-3"), hf!("0x1.4354bb3f219e5p-44")],
    [hf!("-0x1.44d2b6ccb8p-3"), hf!("0x1.70cc16135783cp-46")],
    [hf!("-0x1.3dfc2b0eccp-3"), hf!("-0x1.8a72a62b8c13fp-45")],
    [hf!("-0x1.303d718e48p-3"), hf!("0x1.680b5ce3ecb05p-50")],
    [hf!("-0x1.29552f82p-3"), hf!("0x1.5b967f4471dfcp-44")],
    [hf!("-0x1.2266f190a6p-3"), hf!("0x1.4d20ab840e7f6p-45")],
    [hf!("-0x1.1478584674p-3"), hf!("-0x1.563451027c75p-46")],
    [hf!("-0x1.0d77e7cd08p-3"), hf!("-0x1.cb2cd2ee2f482p-44")],
    [hf!("-0x1.0671512ca6p-3"), hf!("0x1.a47579cdc0a3dp-45")],
    [hf!("-0x1.f0a30c0118p-4"), hf!("0x1.d599e83368e91p-44")],
    [hf!("-0x1.e27076e2bp-4"), hf!("0x1.a342c2af0003cp-45")],
    [hf!("-0x1.d4313d66ccp-4"), hf!("0x1.9454379135713p-45")],
    [hf!("-0x1.c5e548f5bcp-4"), hf!("-0x1.d0c57585fbe06p-46")],
    [hf!("-0x1.a926d3a4acp-4"), hf!("-0x1.563650bd22a9cp-44")],
    [hf!("-0x1.9ab4246204p-4"), hf!("0x1.8a64826787061p-45")],
    [hf!("-0x1.8c345d6318p-4"), hf!("-0x1.b20f5acb42a66p-44")],
    [hf!("-0x1.7da766d7bp-4"), hf!("-0x1.2cc844480c89bp-44")],
    [hf!("-0x1.60658a9374p-4"), hf!("-0x1.0c3b1dee9c4f8p-44")],
    [hf!("-0x1.51b073f06p-4"), hf!("-0x1.83f69278e686ap-44")],
    [hf!("-0x1.42edcbea64p-4"), hf!("-0x1.bc0eeea7c9acdp-46")],
    [hf!("-0x1.341d7961bcp-4"), hf!("-0x1.1d0929983761p-44")],
    [hf!("-0x1.253f62f0ap-4"), hf!("-0x1.416f8fb69a701p-44")],
    [hf!("-0x1.16536eea38p-4"), hf!("0x1.47c5e768fa309p-46")],
    [hf!("-0x1.f0a30c0118p-5"), hf!("0x1.d599e83368e91p-45")],
    [hf!("-0x1.d276b8adbp-5"), hf!("-0x1.6a423c78a64bp-46")],
    [hf!("-0x1.b42dd71198p-5"), hf!("0x1.c827ae5d6704cp-46")],
    [hf!("-0x1.95c830ec9p-5"), hf!("0x1.c148297c5feb8p-45")],
    [hf!("-0x1.77458f633p-5"), hf!("0x1.181dce586af09p-44")],
    [hf!("-0x1.58a5bafc9p-5"), hf!("0x1.b2b739570ad39p-45")],
    [hf!("-0x1.39e87b9fe8p-5"), hf!("-0x1.eafd480ad9015p-44")],
    [hf!("-0x1.1b0d98924p-5"), hf!("0x1.3401e9ae889bbp-44")],
    [hf!("-0x1.f829b0e78p-6"), hf!("-0x1.980267c7e09e4p-45")],
    [hf!("-0x1.b9fc027bp-6"), hf!("0x1.b9a010ae6922ap-44")],
    [hf!("-0x1.7b91b07d6p-6"), hf!("0x1.3b955b602ace4p-44")],
    [hf!("-0x1.3cea44347p-6"), hf!("0x1.6a2c432d6a40bp-44")],
    [hf!("-0x1.fc0a8b0fcp-7"), hf!("-0x1.f1e7cf6d3a69cp-50")],
    [hf!("-0x1.7dc475f82p-7"), hf!("0x1.eb1245b5da1f5p-44")],
    [hf!("-0x1.fe02a6b1p-8"), hf!("-0x1.9e23f0dda40e4p-46")],
    [0.0, 0.0],
    [0.0, 0.0],
    [hf!("0x1.812121458p-8"), hf!("0x1.ad50382973f27p-46")],
    [hf!("0x1.41929f968p-7"), hf!("0x1.977c755d01368p-46")],
    [hf!("0x1.c317384c8p-7"), hf!("-0x1.41f33fcefb9fep-44")],
    [hf!("0x1.228fb1feap-6"), hf!("0x1.713e3284991fep-45")],
    [hf!("0x1.63d617869p-6"), hf!("0x1.7abf389596542p-47")],
    [hf!("0x1.a55f548c6p-6"), hf!("-0x1.de0709f2d03c9p-45")],
    [hf!("0x1.e72bf2814p-6"), hf!("-0x1.8d75149774d47p-45")],
    [hf!("0x1.0415d89e78p-5"), hf!("-0x1.dddc7f461c516p-44")],
    [hf!("0x1.252f32f8dp-5"), hf!("0x1.83e9ae021b67bp-45")],
    [hf!("0x1.466aed42ep-5"), hf!("-0x1.c167375bdfd28p-45")],
    [hf!("0x1.67c94f2d48p-5"), hf!("0x1.dac20827cca0cp-44")],
    [hf!("0x1.894aa149f8p-5"), hf!("0x1.9a19a8be97661p-44")],
    [hf!("0x1.aaef2d0fbp-5"), hf!("0x1.0fc1a353bb42ep-45")],
    [hf!("0x1.bbcebfc69p-5"), hf!("-0x1.7bf868c317c2ap-46")],
    [hf!("0x1.dda8adc68p-5"), hf!("-0x1.1b1ac64d9e42fp-45")],
    [hf!("0x1.ffa6911ab8p-5"), hf!("0x1.3008c98381a8fp-45")],
    [hf!("0x1.10e45b3cbp-4"), hf!("-0x1.7cf69284a3465p-44")],
    [hf!("0x1.2207b5c784p-4"), hf!("0x1.49d8cfc10c7bfp-44")],
    [hf!("0x1.2aa04a447p-4"), hf!("0x1.7a48ba8b1cb41p-44")],
    [hf!("0x1.3bdf5a7d2p-4"), hf!("-0x1.19bd0ad125895p-44")],
    [hf!("0x1.4d3115d208p-4"), hf!("-0x1.53a2582f4e1efp-48")],
    [hf!("0x1.55e10050ep-4"), hf!("0x1.c1d740c53c72ep-47")],
    [hf!("0x1.674f089364p-4"), hf!("0x1.a79994c9d3302p-44")],
    [hf!("0x1.78d02263d8p-4"), hf!("0x1.69b5794b69fb7p-47")],
    [hf!("0x1.8197e2f41p-4"), hf!("-0x1.c0fe460d20041p-44")],
    [hf!("0x1.9335e5d594p-4"), hf!("0x1.3115c3abd47dap-45")],
    [hf!("0x1.a4e7640b1cp-4"), hf!("-0x1.e42b6b94407c8p-47")],
    [hf!("0x1.adc77ee5bp-4"), hf!("-0x1.573b209c31904p-44")],
    [hf!("0x1.bf968769fcp-4"), hf!("0x1.4218c8d824283p-45")],
    [hf!("0x1.d179788218p-4"), hf!("0x1.36433b5efbeedp-44")],
    [hf!("0x1.da72763844p-4"), hf!("0x1.a89401fa71733p-46")],
    [hf!("0x1.ec739830ap-4"), hf!("0x1.11fcba80cdd1p-44")],
    [hf!("0x1.f57bc7d9p-4"), hf!("0x1.76a6c9ea8b04ep-46")],
    [hf!("0x1.03cdc0a51ep-3"), hf!("0x1.81a9cf169fc5cp-44")],
    [hf!("0x1.08598b59e4p-3"), hf!("-0x1.7e5dd7009902cp-45")],
    [hf!("0x1.1178e8227ep-3"), hf!("0x1.1ef78ce2d07f2p-45")],
    [hf!("0x1.160c8024b2p-3"), hf!("0x1.ec2d2a9009e3dp-45")],
    [hf!("0x1.1f3b925f26p-3"), hf!("-0x1.5f74e9b083633p-46")],
    [hf!("0x1.23d712a49cp-3"), hf!("0x1.00d238fd3df5cp-46")],
    [hf!("0x1.2d1610c868p-3"), hf!("0x1.39d6ccb81b4a1p-47")],
    [hf!("0x1.31b994d3a4p-3"), hf!("0x1.f098ee3a5081p-44")],
    [hf!("0x1.3b08b6758p-3"), hf!("-0x1.aade8f29320fbp-44")],
    [hf!("0x1.3fb45a5992p-3"), hf!("0x1.19713c0cae559p-44")],
    [hf!("0x1.4913d8333cp-3"), hf!("-0x1.53e43558124c4p-44")],
    [hf!("0x1.4dc7b897bcp-3"), hf!("0x1.c79b60ae1ff0fp-47")],
    [hf!("0x1.5737cc9018p-3"), hf!("0x1.9baa7a6b887f6p-44")],
    [hf!("0x1.5bf406b544p-3"), hf!("-0x1.27023eb68981cp-46")],
    [hf!("0x1.6574ebe8c2p-3"), hf!("-0x1.98c1d34f0f462p-44")],
    [hf!("0x1.6a399dabbep-3"), hf!("-0x1.8f934e66a15a6p-44")],
    [hf!("0x1.6f0128b756p-3"), hf!("0x1.577390d31ef0fp-44")],
    [hf!("0x1.7898d85444p-3"), hf!("0x1.8e67be3dbaf3fp-44")],
    [hf!("0x1.7d6903caf6p-3"), hf!("-0x1.4c06b17c301d7p-45")],
    [hf!("0x1.871213750ep-3"), hf!("0x1.328eb42f9af75p-44")],
    [hf!("0x1.8beafeb39p-3"), hf!("-0x1.73d54aae92cd1p-47")],
    [hf!("0x1.90c6db9fccp-3"), hf!("-0x1.935f57718d7cap-46")],
    [hf!("0x1.9a8778debap-3"), hf!("0x1.470fa3efec39p-44")],
    [hf!("0x1.9f6c40708ap-3"), hf!("-0x1.337d94bcd3f43p-44")],
    [hf!("0x1.a454082e6ap-3"), hf!("0x1.60a77c81f7171p-44")],
    [hf!("0x1.ae2ca6f672p-3"), hf!("0x1.7a8d5ae54f55p-44")],
    [hf!("0x1.b31d8575bcp-3"), hf!("0x1.c794e562a63cbp-44")],
    [hf!("0x1.b811730b82p-3"), hf!("0x1.e90683b9cd768p-46")],
    [hf!("0x1.bd087383bep-3"), hf!("-0x1.d4bc4595412b6p-45")],
    [hf!("0x1.c6ffbc6fp-3"), hf!("0x1.ee138d3a69d43p-44")],
    [hf!("0x1.cc000c9db4p-3"), hf!("-0x1.d6d585d57aff9p-46")],
    [hf!("0x1.d1037f2656p-3"), hf!("-0x1.84a7e75b6f6e4p-47")],
    [hf!("0x1.db13db0d48p-3"), hf!("0x1.2806a847527e6p-44")],
    [hf!("0x1.e020cc6236p-3"), hf!("-0x1.52b00adb91424p-45")],
    [hf!("0x1.e530effe72p-3"), hf!("-0x1.fdbdbb13f7c18p-44")],
    [hf!("0x1.ea4449f04ap-3"), hf!("0x1.5e91663732a36p-44")],
    [hf!("0x1.f474b134ep-3"), hf!("-0x1.bae49f1df7b5ep-44")],
    [hf!("0x1.f991c6cb3cp-3"), hf!("-0x1.90d04cd7cc834p-44")],
    [hf!("0x1.feb2233eap-3"), hf!("0x1.f3418de00938bp-45")],
    [hf!("0x1.01eae5626cp-2"), hf!("0x1.a43dcfade85aep-44")],
    [hf!("0x1.047e60cde8p-2"), hf!("0x1.dbdf10d397f3cp-45")],
    [hf!("0x1.09aa572e6cp-2"), hf!("0x1.b50a1e1734342p-44")],
    [hf!("0x1.0c42d67616p-2"), hf!("0x1.7188b163ceae9p-45")],
    [hf!("0x1.0edd060b78p-2"), hf!("0x1.019b52d8435f5p-47")],
    [hf!("0x1.1178e8227ep-2"), hf!("0x1.1ef78ce2d07f2p-44")],
    [hf!("0x1.14167ef367p-2"), hf!("0x1.e0c07824daaf5p-44")],
    [hf!("0x1.16b5ccbadp-2"), hf!("-0x1.23299042d74bfp-44")],
    [hf!("0x1.1bf99635a7p-2"), hf!("-0x1.1ac89575c2125p-44")],
    [hf!("0x1.1e9e16788ap-2"), hf!("-0x1.82eaed3c8b65ep-44")],
    [hf!("0x1.214456d0ecp-2"), hf!("-0x1.caf0428b728a3p-44")],
    [hf!("0x1.23ec5991ecp-2"), hf!("-0x1.6dbe448a2e522p-44")],
    [hf!("0x1.269621134ep-2"), hf!("-0x1.1b61f10522625p-44")],
    [hf!("0x1.2941afb187p-2"), hf!("-0x1.210c2b730e28bp-44")],
    [hf!("0x1.2bef07cdc9p-2"), hf!("0x1.a9cfa4a5004f4p-45")],
    [hf!("0x1.314f1e1d36p-2"), hf!("-0x1.8e27ad3213cb8p-45")],
    [hf!("0x1.3401e12aedp-2"), hf!("-0x1.17c73556e291dp-44")],
    [hf!("0x1.36b6776be1p-2"), hf!("0x1.16ecdb0f177c8p-46")],
    [hf!("0x1.396ce359bcp-2"), hf!("-0x1.5839c5663663dp-47")],
    [hf!("0x1.3c25277333p-2"), hf!("0x1.83b54b606bd5cp-46")],
    [hf!("0x1.3edf463c17p-2"), hf!("-0x1.f067c297f2c3fp-44")],
    [hf!("0x1.419b423d5fp-2"), hf!("-0x1.ce379226de3ecp-44")],
    [hf!("0x1.44591e053ap-2"), hf!("-0x1.6e95892923d88p-47")],
    [hf!("0x1.4718dc271cp-2"), hf!("0x1.06c18fb4c14c5p-44")],
    [hf!("0x1.49da7f3bccp-2"), hf!("0x1.07b334daf4b9ap-44")],
    [hf!("0x1.4c9e09e173p-2"), hf!("-0x1.e20891b0ad8a4p-45")],
    [hf!("0x1.4f637ebbaap-2"), hf!("-0x1.fc158cb3124b9p-44")],
    [hf!("0x1.522ae0738ap-2"), hf!("0x1.ebe708164c759p-45")],
    [hf!("0x1.54f431b7bep-2"), hf!("0x1.a8954c0910952p-46")],
    [hf!("0x1.57bf753c8dp-2"), hf!("0x1.fadedee5d40efp-46")],
    [hf!("0x1.5a8cadbbeep-2"), hf!("-0x1.7c79b0af7ecf8p-48")],
    [hf!("0x1.5d5bddf596p-2"), hf!("-0x1.a0b2a08a465dcp-47")],
    [hf!("0x1.602d08af09p-2"), hf!("0x1.ebe9176df3f65p-46")],
    [hf!("0x1.630030b3abp-2"), hf!("-0x1.db623e731aep-45")],
];

const POW_T1: [[f64; 2]; 64] = [
    [hf!("0x1p+0"), hf!("0x0p+0")],
    [hf!("0x1.02c9a3e778061p+0"), hf!("-0x1.19083535b085dp-56")],
    [hf!("0x1.059b0d3158574p+0"), hf!("0x1.d73e2a475b465p-55")],
    [hf!("0x1.0874518759bc8p+0"), hf!("0x1.186be4bb284ffp-57")],
    [hf!("0x1.0b5586cf9890fp+0"), hf!("0x1.8a62e4adc610bp-54")],
    [hf!("0x1.0e3ec32d3d1a2p+0"), hf!("0x1.03a1727c57b53p-59")],
    [hf!("0x1.11301d0125b51p+0"), hf!("-0x1.6c51039449b3ap-54")],
    [hf!("0x1.1429aaea92dep+0"), hf!("-0x1.32fbf9af1369ep-54")],
    [hf!("0x1.172b83c7d517bp+0"), hf!("-0x1.19041b9d78a76p-55")],
    [hf!("0x1.1a35beb6fcb75p+0"), hf!("0x1.e5b4c7b4968e4p-55")],
    [hf!("0x1.1d4873168b9aap+0"), hf!("0x1.e016e00a2643cp-54")],
    [hf!("0x1.2063b88628cd6p+0"), hf!("0x1.dc775814a8495p-55")],
    [hf!("0x1.2387a6e756238p+0"), hf!("0x1.9b07eb6c70573p-54")],
    [hf!("0x1.26b4565e27cddp+0"), hf!("0x1.2bd339940e9d9p-55")],
    [hf!("0x1.29e9df51fdee1p+0"), hf!("0x1.612e8afad1255p-55")],
    [hf!("0x1.2d285a6e4030bp+0"), hf!("0x1.0024754db41d5p-54")],
    [hf!("0x1.306fe0a31b715p+0"), hf!("0x1.6f46ad23182e4p-55")],
    [hf!("0x1.33c08b26416ffp+0"), hf!("0x1.32721843659a6p-54")],
    [hf!("0x1.371a7373aa9cbp+0"), hf!("-0x1.63aeabf42eae2p-54")],
    [hf!("0x1.3a7db34e59ff7p+0"), hf!("-0x1.5e436d661f5e3p-56")],
    [hf!("0x1.3dea64c123422p+0"), hf!("0x1.ada0911f09ebcp-55")],
    [hf!("0x1.4160a21f72e2ap+0"), hf!("-0x1.ef3691c309278p-58")],
    [hf!("0x1.44e086061892dp+0"), hf!("0x1.89b7a04ef80dp-59")],
    [hf!("0x1.486a2b5c13cdp+0"), hf!("0x1.3c1a3b69062fp-56")],
    [hf!("0x1.4bfdad5362a27p+0"), hf!("0x1.d4397afec42e2p-56")],
    [hf!("0x1.4f9b2769d2ca7p+0"), hf!("-0x1.4b309d25957e3p-54")],
    [hf!("0x1.5342b569d4f82p+0"), hf!("-0x1.07abe1db13cadp-55")],
    [hf!("0x1.56f4736b527dap+0"), hf!("0x1.9bb2c011d93adp-54")],
    [hf!("0x1.5ab07dd485429p+0"), hf!("0x1.6324c054647adp-54")],
    [hf!("0x1.5e76f15ad2148p+0"), hf!("0x1.ba6f93080e65ep-54")],
    [hf!("0x1.6247eb03a5585p+0"), hf!("-0x1.383c17e40b497p-54")],
    [hf!("0x1.6623882552225p+0"), hf!("-0x1.bb60987591c34p-54")],
    [hf!("0x1.6a09e667f3bcdp+0"), hf!("-0x1.bdd3413b26456p-54")],
    [hf!("0x1.6dfb23c651a2fp+0"), hf!("-0x1.bbe3a683c88abp-57")],
    [hf!("0x1.71f75e8ec5f74p+0"), hf!("-0x1.16e4786887a99p-55")],
    [hf!("0x1.75feb564267c9p+0"), hf!("-0x1.0245957316dd3p-54")],
    [hf!("0x1.7a11473eb0187p+0"), hf!("-0x1.41577ee04992fp-55")],
    [hf!("0x1.7e2f336cf4e62p+0"), hf!("0x1.05d02ba15797ep-56")],
    [hf!("0x1.82589994cce13p+0"), hf!("-0x1.d4c1dd41532d8p-54")],
    [hf!("0x1.868d99b4492edp+0"), hf!("-0x1.fc6f89bd4f6bap-54")],
    [hf!("0x1.8ace5422aa0dbp+0"), hf!("0x1.6e9f156864b27p-54")],
    [hf!("0x1.8f1ae99157736p+0"), hf!("0x1.5cc13a2e3976cp-55")],
    [hf!("0x1.93737b0cdc5e5p+0"), hf!("-0x1.75fc781b57ebcp-57")],
    [hf!("0x1.97d829fde4e5p+0"), hf!("-0x1.d185b7c1b85d1p-54")],
    [hf!("0x1.9c49182a3f09p+0"), hf!("0x1.c7c46b071f2bep-56")],
    [hf!("0x1.a0c667b5de565p+0"), hf!("-0x1.359495d1cd533p-54")],
    [hf!("0x1.a5503b23e255dp+0"), hf!("-0x1.d2f6edb8d41e1p-54")],
    [hf!("0x1.a9e6b5579fdbfp+0"), hf!("0x1.0fac90ef7fd31p-54")],
    [hf!("0x1.ae89f995ad3adp+0"), hf!("0x1.7a1cd345dcc81p-54")],
    [hf!("0x1.b33a2b84f15fbp+0"), hf!("-0x1.2805e3084d708p-57")],
    [hf!("0x1.b7f76f2fb5e47p+0"), hf!("-0x1.5584f7e54ac3bp-56")],
    [hf!("0x1.bcc1e904bc1d2p+0"), hf!("0x1.23dd07a2d9e84p-55")],
    [hf!("0x1.c199bdd85529cp+0"), hf!("0x1.11065895048ddp-55")],
    [hf!("0x1.c67f12e57d14bp+0"), hf!("0x1.2884dff483cadp-54")],
    [hf!("0x1.cb720dcef9069p+0"), hf!("0x1.503cbd1e949dbp-56")],
    [hf!("0x1.d072d4a07897cp+0"), hf!("-0x1.cbc3743797a9cp-54")],
    [hf!("0x1.d5818dcfba487p+0"), hf!("0x1.2ed02d75b3707p-55")],
    [hf!("0x1.da9e603db3285p+0"), hf!("0x1.c2300696db532p-54")],
    [hf!("0x1.dfc97337b9b5fp+0"), hf!("-0x1.1a5cd4f184b5cp-54")],
    [hf!("0x1.e502ee78b3ff6p+0"), hf!("0x1.39e8980a9cc8fp-55")],
    [hf!("0x1.ea4afa2a490dap+0"), hf!("-0x1.e9c23179c2893p-54")],
    [hf!("0x1.efa1bee615a27p+0"), hf!("0x1.dc7f486a4b6bp-54")],
    [hf!("0x1.f50765b6e454p+0"), hf!("0x1.9d3e12dd8a18bp-54")],
    [hf!("0x1.fa7c1819e90d8p+0"), hf!("0x1.74853f3a5931ep-55")],
];

const POW_T2: [[f64; 2]; 64] = [
    [hf!("0x1p+0"), hf!("0x0p+0")],
    [hf!("0x1.000b175effdc7p+0"), hf!("0x1.ae8e38c59c72ap-54")],
    [hf!("0x1.00162f3904052p+0"), hf!("-0x1.7b5d0d58ea8f4p-58")],
    [hf!("0x1.0021478e11ce6p+0"), hf!("0x1.4115cb6b16a8ep-54")],
    [hf!("0x1.002c605e2e8cfp+0"), hf!("-0x1.d7c96f201bb2fp-55")],
    [hf!("0x1.003779a95f959p+0"), hf!("0x1.84711d4c35e9fp-54")],
    [hf!("0x1.0042936faa3d8p+0"), hf!("-0x1.0484245243777p-55")],
    [hf!("0x1.004dadb113dap+0"), hf!("-0x1.4b237da2025f9p-54")],
    [hf!("0x1.0058c86da1c0ap+0"), hf!("-0x1.5e00e62d6b30dp-56")],
    [hf!("0x1.0063e3a559473p+0"), hf!("0x1.a1d6cedbb9481p-54")],
    [hf!("0x1.006eff583fc3dp+0"), hf!("-0x1.4acf197a00142p-54")],
    [hf!("0x1.007a1b865a8cap+0"), hf!("-0x1.eaf2ea42391a5p-57")],
    [hf!("0x1.0085382faef83p+0"), hf!("0x1.da93f90835f75p-56")],
    [hf!("0x1.00905554425d4p+0"), hf!("-0x1.6a79084ab093cp-55")],
    [hf!("0x1.009b72f41a12bp+0"), hf!("0x1.86364f8fbe8f8p-54")],
    [hf!("0x1.00a6910f3b6fdp+0"), hf!("-0x1.82e8e14e3110ep-55")],
    [hf!("0x1.00b1afa5abcbfp+0"), hf!("-0x1.4f6b2a7609f71p-55")],
    [hf!("0x1.00bcceb7707ecp+0"), hf!("-0x1.e1a258ea8f71bp-56")],
    [hf!("0x1.00c7ee448ee02p+0"), hf!("0x1.4362ca5bc26f1p-56")],
    [hf!("0x1.00d30e4d0c483p+0"), hf!("0x1.095a56c919d02p-54")],
    [hf!("0x1.00de2ed0ee0f5p+0"), hf!("-0x1.406ac4e81a645p-57")],
    [hf!("0x1.00e94fd0398ep+0"), hf!("0x1.b5a6902767e09p-54")],
    [hf!("0x1.00f4714af41d3p+0"), hf!("-0x1.91b2060859321p-54")],
    [hf!("0x1.00ff93412315cp+0"), hf!("0x1.427068ab22306p-55")],
    [hf!("0x1.010ab5b2cbd11p+0"), hf!("0x1.c1d0660524e08p-54")],
    [hf!("0x1.0115d89ff3a8bp+0"), hf!("-0x1.e7bdfb3204be8p-54")],
    [hf!("0x1.0120fc089ff63p+0"), hf!("0x1.843aa8b9cbbc6p-55")],
    [hf!("0x1.012c1fecd613bp+0"), hf!("-0x1.34104ee7edae9p-56")],
    [hf!("0x1.0137444c9b5b5p+0"), hf!("-0x1.2b6aeb6176892p-56")],
    [hf!("0x1.01426927f5278p+0"), hf!("0x1.a8cd33b8a1bb3p-56")],
    [hf!("0x1.014d8e7ee8d2fp+0"), hf!("0x1.2edc08e5da99ap-56")],
    [hf!("0x1.0158b4517bb88p+0"), hf!("0x1.57ba2dc7e0c73p-55")],
    [hf!("0x1.0163da9fb3335p+0"), hf!("0x1.b61299ab8cdb7p-54")],
    [hf!("0x1.016f0169949edp+0"), hf!("-0x1.90565902c5f44p-54")],
    [hf!("0x1.017a28af25567p+0"), hf!("0x1.70fc41c5c2d53p-55")],
    [hf!("0x1.018550706ab62p+0"), hf!("0x1.4b9a6e145d76cp-54")],
    [hf!("0x1.019078ad6a19fp+0"), hf!("-0x1.008eff5142bf9p-56")],
    [hf!("0x1.019ba16628de2p+0"), hf!("-0x1.77669f033c7dep-54")],
    [hf!("0x1.01a6ca9aac5f3p+0"), hf!("-0x1.09bb78eeead0ap-54")],
    [hf!("0x1.01b1f44af9f9ep+0"), hf!("0x1.371231477ece5p-54")],
    [hf!("0x1.01bd1e77170b4p+0"), hf!("0x1.5e7626621eb5bp-56")],
    [hf!("0x1.01c8491f08f08p+0"), hf!("-0x1.bc72b100828a5p-54")],
    [hf!("0x1.01d37442d507p+0"), hf!("-0x1.ce39cbbab8bbep-57")],
    [hf!("0x1.01de9fe280ac8p+0"), hf!("0x1.16996709da2e2p-55")],
    [hf!("0x1.01e9cbfe113efp+0"), hf!("-0x1.c11f5239bf535p-55")],
    [hf!("0x1.01f4f8958c1c6p+0"), hf!("0x1.e1d4eb5edc6b3p-55")],
    [hf!("0x1.020025a8f6a35p+0"), hf!("-0x1.afb99946ee3fp-54")],
    [hf!("0x1.020b533856324p+0"), hf!("-0x1.8f06d8a148a32p-54")],
    [hf!("0x1.02168143b0281p+0"), hf!("-0x1.2bf310fc54eb6p-55")],
    [hf!("0x1.0221afcb09e3ep+0"), hf!("-0x1.c95a035eb4175p-54")],
    [hf!("0x1.022cdece68c4fp+0"), hf!("-0x1.491793e46834dp-54")],
    [hf!("0x1.02380e4dd22adp+0"), hf!("-0x1.3e8d0d9c49091p-56")],
    [hf!("0x1.02433e494b755p+0"), hf!("-0x1.314aa16278aa3p-54")],
    [hf!("0x1.024e6ec0da046p+0"), hf!("0x1.48daf888e9651p-55")],
    [hf!("0x1.02599fb483385p+0"), hf!("0x1.56dc8046821f4p-55")],
    [hf!("0x1.0264d1244c719p+0"), hf!("0x1.45b42356b9d47p-54")],
    [hf!("0x1.027003103b10ep+0"), hf!("-0x1.082ef51b61d7ep-56")],
    [hf!("0x1.027b357854772p+0"), hf!("0x1.2106ed0920a34p-56")],
    [hf!("0x1.0286685c9e059p+0"), hf!("-0x1.fd4cf26ea5d0fp-54")],
    [hf!("0x1.02919bbd1d1d8p+0"), hf!("-0x1.09f8775e78084p-54")],
    [hf!("0x1.029ccf99d720ap+0"), hf!("0x1.64cbba902ca27p-58")],
    [hf!("0x1.02a803f2d170dp+0"), hf!("0x1.4383ef231d207p-54")],
    [hf!("0x1.02b338c811703p+0"), hf!("0x1.4a47a505b3a47p-54")],
    [hf!("0x1.02be6e199c811p+0"), hf!("0x1.e47120223467fp-54")],
];

const POW_P_1: [f64; 6] = [
    hf!("0x1.5555555555558p-2"),
    hf!("-0x1.0000000000003p-2"),
    hf!("0x1.999999981f535p-3"),
    hf!("-0x1.55555553d1eb4p-3"),
    hf!("0x1.2494526fd4a06p-3"),
    hf!("-0x1.0001f0c80e8cep-3"),
];

const POW_Q_1: [f64; 5] = [
    hf!("0x1p0"),
    hf!("0x1p0"),
    hf!("0x1p-1"),
    hf!("0x1.5555555997996p-3"),
    hf!("0x1.5555555849d8dp-5"),
];

const POW_INVERSE_2_1: [PowDint; 92] = [
    PowDint { hi: 0xb500000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb300000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb100000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xaf00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xad80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xab80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xaa00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa800000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa680000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa480000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa300000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa180000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9e80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9d00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9b80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9a00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9880000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9700000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9580000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9480000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9300000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9180000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9080000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8f00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8e00000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8c80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8b80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8a80000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8900000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8800000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8700000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8580000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8480000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8380000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8280000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8180000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xfd00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfb00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf900000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf780000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf580000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf380000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf200000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xf000000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xee80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xec80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xeb00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe900000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe780000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe600000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe480000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe300000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xe100000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xdf80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xde00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xdc80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xdb00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd980000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd880000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd700000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd580000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd400000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd280000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd180000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xd000000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xce80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xcd80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xcc00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xcb00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc980000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc880000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc700000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc600000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc500000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc380000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc280000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc180000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xc000000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xbf00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xbe00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xbd00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xbc00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xba80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb980000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb880000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb780000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb680000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb580000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xb480000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
];

const POW_INVERSE_2_2: [PowDint; 129] = [
    PowDint { hi: 0x8100000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80fc000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80f8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80f4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80f0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80ec000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80e8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80e4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80e0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80dc000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80d8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80d4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80d0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80cc000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80c8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80c4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80c0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80bc000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80b8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80b4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80b0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80ac000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80a8000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80a4000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80a0000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x809c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8098000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8094000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8090000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x808c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8088000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8084000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8080000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x807c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8078000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8074000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8070000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x806c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8068000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8064000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8060000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x805c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8058000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8054000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8050000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x804c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8048000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8044000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8040000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x803c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8038000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8034000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8030000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x802c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8028000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8024000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8020000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x801c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8018000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8014000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8010000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x800c000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8008000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xfff4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffec000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffe4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffdc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffd4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffcc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffc4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffbc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffb4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffac000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xffa4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff9c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff94000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff8c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff84000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff7c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff74000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff6c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff64000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff5c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff54000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff4c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff44000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff3c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff34000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff2c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff24000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff1c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff14000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff0c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xff04000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfefc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfef4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfeec000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfee4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfedc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfed4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfecc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfec4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfebc000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfeb4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfeac000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfea4000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe9c000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe98000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe90000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe88000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe80000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe78000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe70000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe68000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe60000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe58000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe50000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe48000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe40000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe38000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe30000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe28000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe20000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe18000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe10000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe08000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
    PowDint { hi: 0xfe00000000000000, lo: 0x0, ex: -1, sgn: 0x0 },
];

const POW_LOG_INV_2_1: [PowDint; 92] = [
    PowDint { hi: 0xb1641795ce3ca97b, lo: 0x7af915300e517391, ex: -2, sgn: 0x1 },
    PowDint { hi: 0xabb3b8ba2ad362a4, lo: 0xd5b6506cc17a01f1, ex: -2, sgn: 0x1 },
    PowDint { hi: 0xa5f2fcabbbc506da, lo: 0x64ca4fb7ec323d73, ex: -2, sgn: 0x1 },
    PowDint { hi: 0xa0218434353f1de8, lo: 0x6093efa632530ac8, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x9bb93315fec2d792, lo: 0xa7589fba0865790e, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x95c981d5c4e924ed, lo: 0x29404f5aa577d6b2, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x914a0fde7bcb2d12, lo: 0x1429ed3aea197a5d, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x8b3ae55d5d30701c, lo: 0xe63eab883717047e, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x86a35abcd5ba5903, lo: 0xec81c3cbd925cccf, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x8073622d6a80e634, lo: 0x6a97009015316071, ex: -2, sgn: 0x1 },
    PowDint { hi: 0xf7856e5ee2c9b290, lo: 0xc6f2a1b84190a7d7, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xee0de5055f63eb06, lo: 0x98a33316df83ba57, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xe47fbe3cd4d10d61, lo: 0x2ec0f797fdcd1257, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xdada8cf47dad2374, lo: 0x4ffb833c3409ee78, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xd11de0ff15ab18c9, lo: 0xb88d83d4cc613f20, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xc74946f4436a0552, lo: 0xc4f5cb531201c0d1, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xbd5c481086c848df, lo: 0x1b596b5030403240, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xb3566a13956a86f6, lo: 0xff1b1e1574d9fd54, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xa9372f1d0da1bd17, lo: 0x200eb71e58cd36de, ex: -3, sgn: 0x1 },
    PowDint { hi: 0x9efe158766314e54, lo: 0xc571827efe892fc4, ex: -3, sgn: 0x1 },
    PowDint { hi: 0x981eb8c723fe97f4, lo: 0xa31c134fb702d432, ex: -3, sgn: 0x1 },
    PowDint { hi: 0x8db956a97b3d0148, lo: 0x3023472cd739f9de, ex: -3, sgn: 0x1 },
    PowDint { hi: 0x8338a89652cb7150, lo: 0xc647eb86498c2ce1, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xf85186008b15330b, lo: 0xe64b8b775997898d, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xe2f2a47ade3a18ae, lo: 0xb0bf7c0b0d8bb4ed, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xd49369d256ab1b28, lo: 0x5e9154e1d5263cd5, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xbed3b36bd8966422, lo: 0x240644d7d9ed08af, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xb032c549ba861d8e, lo: 0xf74e27bc92ce336a, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xa176e5f5323781dd, lo: 0xd4f935996c92e8cc, ex: -4, sgn: 0x1 },
    PowDint { hi: 0x8b29b7751bd70743, lo: 0x12e0b9ee992f236d, ex: -4, sgn: 0x1 },
    PowDint { hi: 0xf85186008b15330b, lo: 0xe64b8b775997898d, ex: -5, sgn: 0x1 },
    PowDint { hi: 0xda16eb88cb8df614, lo: 0x68a63ecfb66e94ac, ex: -5, sgn: 0x1 },
    PowDint { hi: 0xac52dd7e4726a463, lo: 0x547a963a91bb3012, ex: -5, sgn: 0x1 },
    PowDint { hi: 0x8d86cc491ecbfe16, lo: 0x51776453b7e8254d, ex: -5, sgn: 0x1 },
    PowDint { hi: 0xdcfe013d7c8cbfde, lo: 0xa32dbac46f30cfff, ex: -6, sgn: 0x1 },
    PowDint { hi: 0x9e75221a352ba779, lo: 0xa52b7ea62f2198d0, ex: -6, sgn: 0x1 },
    PowDint { hi: 0xbee23afc0853b6e9, lo: 0x289782c20df350a1, ex: -7, sgn: 0x1 },
    PowDint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x1 },
    PowDint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x1 },
    PowDint { hi: 0xc122451c45155104, lo: 0xb16137f09a002b3c, ex: -7, sgn: 0x0 },
    PowDint { hi: 0xa195492cc06604e6, lo: 0x4a18dff7cdb4ae5c, ex: -6, sgn: 0x0 },
    PowDint { hi: 0xe31e9760a5578c63, lo: 0xf9eb2f284f31c35c, ex: -6, sgn: 0x0 },
    PowDint { hi: 0x8a4f1f2002d46756, lo: 0x5be970314148c645, ex: -5, sgn: 0x0 },
    PowDint { hi: 0xab8ae2601e777722, lo: 0x3b89d7f254f8d4d, ex: -5, sgn: 0x0 },
    PowDint { hi: 0xcd0c3dab9ef3dd1b, lo: 0x13b26f298aa357c8, ex: -5, sgn: 0x0 },
    PowDint { hi: 0xe65b9e6eed965c36, lo: 0xe09f5fe2058d6006, ex: -5, sgn: 0x0 },
    PowDint { hi: 0x842cc5acf1d03445, lo: 0x1fecdfa819b96098, ex: -4, sgn: 0x0 },
    PowDint { hi: 0x9103dae3c2a4ec67, lo: 0xe0863df62ab5671a, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xa242f01edefd6a37, lo: 0x469355b78dc796e3, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xaf4ad26cbc8e5be7, lo: 0xe8b8b88a14ff0ce, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xc0cbf17a071f80dc, lo: 0xf96ffdf76a147ccc, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xce06196a692a41fb, lo: 0xbe3ccc15326765f, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xdb56446d6ad8deff, lo: 0xa8112e35a60e6375, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xe8bcbc410c9b219d, lo: 0xaf7df76ad29e5b60, ex: -4, sgn: 0x0 },
    PowDint { hi: 0xf639cc185088fe5d, lo: 0x4066e87f2c0f7340, ex: -4, sgn: 0x0 },
    PowDint { hi: 0x842cc5acf1d03445, lo: 0x1fecdfa819b96098, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x8b064012593d85a5, lo: 0x52013c7a80ad089b, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x91eb89524e100d23, lo: 0x8fd3df5c52d67e7b, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x98dcca69d27c263b, lo: 0x8e94203f336fc8c5, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x9fda2d2cc9465c4f, lo: 0x32b9565f5355182, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xa6e3dc4bde0e3cdb, lo: 0x570ff874170d2a9, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xab9be6480c66ea9e, lo: 0x9ae21fd871b8d27c, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xb2ba75f46099cf8b, lo: 0x2c3c2e77904afa78, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xb9e5c83a7e8a655b, lo: 0xcbffe9661fe72421, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xc11e0b2a8d1e0ddb, lo: 0x9a631e830fd30904, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xc8636dcfe5e6ca0a, lo: 0x88e72835b3292d50, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xcd43bc6f5d51c3e8, lo: 0xfbfb0e3f0fd23074, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xd49f69e456cf1b79, lo: 0x5f53bd2e406e66e7, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xdc08b985c11e9068, lo: 0x3b9cd767c3b1ac53, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xe1014558bfcda3e2, lo: 0x35470a74be1230ec, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xe881bf932af3dac0, lo: 0xc524848e3443e040, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xed89ed86a44a01aa, lo: 0x11d49f96cb88317b, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xf52224f82557a459, lo: 0x8dcca8d7f17fa2a9, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xfa3a589a6f9146d8, lo: 0x388212895529a6fb, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x80f572b1363487b9, lo: 0xf5bd0b5b3479d5f4, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x8389c3026ac3139b, lo: 0x62dda9d2270fa1f4, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x86216b3b0b17188b, lo: 0x163ceae88f720f1e, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x8a0b3f79b3bc180f, lo: 0x49b55ea7d3730d7, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x8cab69dcde17d2f7, lo: 0x3ad1aa142b94f16a, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x8f4f0b3c44cfa2a2, lo: 0x586e9343c9cfdbac, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x934b1089a6dc93c1, lo: 0xdf5bb3b60554e152, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x95f783e6e49a9cfa, lo: 0x4a5004f3ef063313, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x98a78f0e9ae71d85, lo: 0x2cdec34784707839, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x9b5b3bb5f088b766, lo: 0xd878bbe3d392be25, ex: -2, sgn: 0x0 },
    PowDint { hi: 0x9e1293b9998c1daa, lo: 0x5b035eae273a855f, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xa22c8f029cfa45a9, lo: 0xdb5b709e0b69e773, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xa4ed3f9de620f666, lo: 0x9b5e973353638c11, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xa7b1bf5dd4c07d4e, lo: 0x699db68db75e9a7f, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xaa7a18dbdf0d44aa, lo: 0x604884a8dd76d08a, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xad4656ddf6fd070c, lo: 0x9ea10260fe452ba2, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xb0168457848f5f48, lo: 0xbb6f9fb246068d52, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xb2eaac6a67005513, lo: 0xf4b716f6fec8156b, ex: -2, sgn: 0x0 },
];

const POW_LOG_INV_2_2: [PowDint; 129] = [
    PowDint { hi: 0xff015358833c47e1, lo: 0xbb481c8ee141695a, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xfb0933b732572a6d, lo: 0x214cca3dd1d4796a, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xf710f492711d9d26, lo: 0xfbc7b38b17b2019, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xf31895e84b1a6be6, lo: 0xb76782b9e88c84cb, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xef2017b6cba9cf9a, lo: 0x2dc85881664025b5, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xeb2779fbfdf96874, lo: 0xce4ab4e678d0ed03, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xe72ebcb5ed08382b, lo: 0xb60585f4c4bb6062, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xe335dfe2a3a69c2b, lo: 0x59bcffe9d5650564, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xdf3ce3802c7647cd, lo: 0x3602021fa93b1e18, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xdb43c78c91ea3e8c, lo: 0x9944002534d09b3d, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xd74a8c05de46ce3a, lo: 0x87aa95782311a277, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xd35130ea1ba18930, lo: 0xb88be10313a1303d, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xcf57b63753e14083, lo: 0xad54bc31433dddba, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xcb5e1beb90bdfe33, lo: 0xe1b7d813e3f825e1, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xc7646204dbc0ff5e, lo: 0x14f8c1be7370f219, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xc36a88813e44ae6a, lo: 0xac27c5a6139cd30c, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xbf708f5ec1749d3c, lo: 0x2d23a0744e00f594, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xbb76769b6e4d7f5c, lo: 0xd235e25fb9644c31, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xb77c3e354d9d242b, lo: 0x361ee0bcb5db0449, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xb381e62a68027106, lo: 0x18660815da3d7963, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xaf876e78c5ed5b77, lo: 0x39c357b6bfdf81b5, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xab8cd71e6f9ee35d, lo: 0x5076c62c951204f6, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xa79220196d290d15, lo: 0x146244d643f7fa2b, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xa3974967c66edba1, lo: 0x62bb0f3208d9a1bb, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x9f9c530783244ad2, lo: 0x7926e92808bd580d, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x9ba13cf6aace496c, lo: 0x4819e620d5fcc068, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x97a6073344c2b34b, lo: 0xdc494943d427214e, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x93aab1bb58284b8b, lo: 0xdf0805c4161e404c, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x8faf3c8cebf6b6a8, lo: 0x2d615caaa0514c3c, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x8bb3a7a606f674a0, lo: 0x85c60c12eca0aedc, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x87b7f304afc0db1a, lo: 0x4c207a522524f8de, ex: -8, sgn: 0x1 },
    PowDint { hi: 0x83bc1ea6ecc00f81, lo: 0x64243e02c6215a4f, ex: -8, sgn: 0x1 },
    PowDint { hi: 0xff805515885e0250, lo: 0x435ab4da6a5bb48d, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xf7882d5c7832c6cc, lo: 0x9e06fc84b6ea5e24, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xef8fc61eb4b74f6e, lo: 0x91ab122ee427cfb5, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xe7971f584945efae, lo: 0x5f832513e3211643, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xdf9e390540da5fbe, lo: 0x5e7b48cfeeb85aa8, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xd7a51321a611b0c1, lo: 0xb36a9f58eb4ccd08, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xcfabada9832a4101, lo: 0x3360751e43c7af35, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xc7b20898e203b01e, lo: 0x6fab78aca91193cb, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xbfb823ebcc1ed344, lo: 0xeb432409cffdad8d, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xb7bdff9e4a9da959, lo: 0x793b5acf3a336462, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xafc39bac66434f27, lo: 0xc3ea2cd93f316b34, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xa7c8f8122773f38d, lo: 0xfc679a28e9d9f212, ex: -9, sgn: 0x1 },
    PowDint { hi: 0x9fce14cb9634cba6, lo: 0xb20f215bd3b58c61, ex: -9, sgn: 0x1 },
    PowDint { hi: 0x97d2f1d4ba2c06f0, lo: 0xd1aacedcefe9d377, ex: -9, sgn: 0x1 },
    PowDint { hi: 0x8fd78f299aa0c375, lo: 0xcbef6fac33691e95, ex: -9, sgn: 0x1 },
    PowDint { hi: 0x87dbecc63e7b01ed, lo: 0xe2f1775134c8da75, ex: -9, sgn: 0x1 },
    PowDint { hi: 0xffc0154d588733c5, lo: 0x3c742a7c76356396, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xefc7d18dd4485b9e, lo: 0xca47c52b7d7ffce2, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xdfcf0e45fbce3e80, lo: 0x7e4cfbd830393b88, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xcfd5cb6dd9ef05dd, lo: 0x7370ae83f9e72748, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xbfdc08fd78c229b9, lo: 0xe6dbb624f9739782, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xafe1c6ece1a058dd, lo: 0x97fa2fd0c9dc723e, ex: -10, sgn: 0x1 },
    PowDint { hi: 0x9fe705341d236102, lo: 0x7199cd06ae5d39b3, ex: -10, sgn: 0x1 },
    PowDint { hi: 0x8febc3cb332616ff, lo: 0x7b6d1248c3e1fd40, ex: -10, sgn: 0x1 },
    PowDint { hi: 0xffe0055455887de0, lo: 0x26828c92649a3a39, ex: -11, sgn: 0x1 },
    PowDint { hi: 0xdfe7839214b4e8ae, lo: 0xda6959f7f0e01bf0, ex: -11, sgn: 0x1 },
    PowDint { hi: 0xbfee023faf0c2480, lo: 0xb47505bfa5a03b06, ex: -11, sgn: 0x1 },
    PowDint { hi: 0x9ff3814d2e4a36b2, lo: 0xa8740b91c95df537, ex: -11, sgn: 0x1 },
    PowDint { hi: 0xfff0015535588833, lo: 0x3c56c598c659c2a3, ex: -12, sgn: 0x1 },
    PowDint { hi: 0xbff7008ff5e0c257, lo: 0x379eba7e6465ff63, ex: -12, sgn: 0x1 },
    PowDint { hi: 0xfff8005551558885, lo: 0xde026e271ee0549d, ex: -13, sgn: 0x1 },
    PowDint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x1 },
    PowDint { hi: 0x0, lo: 0x0, ex: 127, sgn: 0x1 },
    PowDint { hi: 0xc004802401440c26, lo: 0xdfeb485085f6f454, ex: -13, sgn: 0x0 },
    PowDint { hi: 0xa00640535a37a37a, lo: 0x6bc1e20eac8448b4, ex: -12, sgn: 0x0 },
    PowDint { hi: 0xe00c40e4bd6e4efd, lo: 0xc72446cc1bf728bd, ex: -12, sgn: 0x0 },
    PowDint { hi: 0x900a20f319a3e273, lo: 0x569b26aaa485ea5c, ex: -11, sgn: 0x0 },
    PowDint { hi: 0xb00f21bbe3e388ee, lo: 0x5f69768284463b9b, ex: -11, sgn: 0x0 },
    PowDint { hi: 0xd01522dcc4f87991, lo: 0x14d9d76196d8043a, ex: -11, sgn: 0x0 },
    PowDint { hi: 0xf01c2465c5e61b6f, lo: 0x661e135f49a47c40, ex: -11, sgn: 0x0 },
    PowDint { hi: 0x881213337898871e, lo: 0x9a31ba0cbc030353, ex: -10, sgn: 0x0 },
    PowDint { hi: 0x98169478296fad41, lo: 0x7ad1e9c315328f7e, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xa81b9608fc3c50ec, lo: 0xf105b66ec4703ede, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xb82117edf8832797, lo: 0xd6aef30cd312169a, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xc8271a2f2689e388, lo: 0xe6e2acf8f4d4c24a, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xd82d9cd48f574c00, lo: 0x28bb3cd9f2a65fb5, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xe8349fe63cb35564, lo: 0x224a96f5a7471c46, ex: -10, sgn: 0x0 },
    PowDint { hi: 0xf83c236c39273972, lo: 0xd462b63756c87e80, ex: -10, sgn: 0x0 },
    PowDint { hi: 0x842213b747fec7bb, lo: 0x3ff51287882500ed, ex: -9, sgn: 0x0 },
    PowDint { hi: 0x8c2655faa6a1323f, lo: 0x1ab9679b55f78a6b, ex: -9, sgn: 0x0 },
    PowDint { hi: 0x942ad8843ee1a9cd, lo: 0x17e4b7ac6c600cb4, ex: -9, sgn: 0x0 },
    PowDint { hi: 0x9c2f9b581787cf0d, lo: 0xfd1a09c848e3950e, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xa4349e7a37bc21ed, lo: 0x318b2ddd9d0a33b4, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xac39e1eea7080dbc, lo: 0x9dd91e52c79fd070, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xb43f65b96d55f55a, lo: 0x72de1d99ce252efd, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xbc4529de92f13f58, lo: 0xd7bd1d62ef25480d, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xc44b2e6220866227, lo: 0x7f921124f1ecb59e, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xcc5173481f22f03f, lo: 0x271ee1cd6d5cdf9e, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xd457f8949835a44e, lo: 0xfad0cc8b5faea8cc, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xdc5ebe4b958e6d6b, lo: 0xe57a0acb9d5cd4df, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xe465c471215e7b41, lo: 0xc81bb5a8d789f444, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xec6d0b0946384a46, lo: 0x9b1beb40437575f5, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xf47492180f0fafef, lo: 0x7944509046652d99, ex: -9, sgn: 0x0 },
    PowDint { hi: 0xfc7c59a18739e6e7, lo: 0x94e51ebff53a2f15, ex: -9, sgn: 0x0 },
    PowDint { hi: 0x824230d4dd36cda4, lo: 0x8bbc7f765b13ebbe, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x8646551a5a617b6b, lo: 0xf61305ef7390939c, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x8a4a99a34159d69f, lo: 0x3abc32a78afd4b7b, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x8e4efe71988d8426, lo: 0x17596a598cb29436, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x92538387669afa1b, lo: 0x1c890bee9a9d743c, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x965828e6b25185ec, lo: 0xeaafbd07b543145d, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x9a5cee9182b15280, lo: 0x6517bc4112d64b17, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x9e61d489deeb6e53, lo: 0xdb94a1dfd653d3a5, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xa266dad1ce61d1a3, lo: 0x2ada01ce7ed36080, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xa66c016b58a7648c, lo: 0xd3b36c029ea7bb5d, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xaa71485885800538, lo: 0x94c529f32403828, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xae76af9b5ce08dfb, lo: 0xb6b6676248bba139, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xb27c3735e6eedb86, lo: 0x7bdd0c2a9c7a679a, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xb47f0724b1906935, lo: 0x23deb274e953a259, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xb884bf4697559ffa, lo: 0xdae7e343fa859415, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xbc8a97c544fdd5eb, lo: 0x17759bff5c717993, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xc09090a2c35aa070, lo: 0x52e7e4dde874dace, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xc496a9e11b6eb30c, lo: 0xa88971f8277a4d11, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xc89ce382566de587, lo: 0x269de85f0df92588, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xcca33d887dbd3a1a, lo: 0x180d255422c3377c, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xd0a9b7f59af2e3a2, lo: 0x46da70925ee85c05, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xd4b052cbb7d64bcf, lo: 0x37968ceafaf7b453, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xd8b70e0cde601954, lo: 0x5dfba4cfdd38a059, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xdcbde9bb18ba361b, lo: 0x4ae21abe75d5a19b, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xe0c4e5d8713fd576, lo: 0xd3bd4fd98a1e6fe5, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xe4cc0266f27d7a57, lo: 0x33cf7d5ebfb93ad3, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xe8d33f68a730fd7f, lo: 0x2743c805a4928087, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xecda9cdf9a4993ba, lo: 0x5dbeb9795455a5, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xf0e21acdd6e7d412, lo: 0xb6ed80852ae6fd63, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xf4e9b935685dbe0b, lo: 0xf237cff1acb306b3, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xf8f178185a2ebfd9, lo: 0xd81648249cece4c, ex: -8, sgn: 0x0 },
    PowDint { hi: 0xfcf95778b80fbc98, lo: 0x176cd56887ac7fe9, ex: -8, sgn: 0x0 },
    PowDint { hi: 0x8080abac46f38946, lo: 0x662d417ced007a46, ex: -7, sgn: 0x0 },
];

const POW_T1_2: [PowDint; 64] = [
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8164d1f3bc030773, lo: 0x7be56527bd14def5, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x82cd8698ac2ba1d7, lo: 0x3e2a475b46520bff, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x843a28c3acde4046, lo: 0x1af92eca13fd1582, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x85aac367cc487b14, lo: 0xc5c95b8c2154c1b2, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x871f61969e8d1010, lo: 0x3a1727c57b52a956, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x88980e8092da8527, lo: 0x5df8d76c98c67563, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8a14d575496efd9a, lo: 0x80ca1d92c3680c2, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8b95c1e3ea8bd6e6, lo: 0xfbe4628758a53c90, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8d1adf5b7e5ba9e5, lo: 0xb4c7b4968e41ad36, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8ea4398b45cd53c0, lo: 0x2dc0144c8783d4c6, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9031dc431466b1dc, lo: 0x775814a8494e87e2, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x91c3d373ab11c336, lo: 0xfd6d8e0ae5ac9d8, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x935a2b2f13e6e92b, lo: 0xd339940e9d924ee7, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x94f4efa8fef70961, lo: 0x2e8afad12551de54, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x96942d3720185a00, lo: 0x48ea9b683a9c22c5, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9837f0518db8a96f, lo: 0x46ad23182e42f6f6, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x99e0459320b7fa64, lo: 0xe43086cb34b5fcaf, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9b8d39b9d54e5538, lo: 0xa2a817a2a3cc3f1f, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9d3ed9a72cffb750, lo: 0xde494cf050e99b0b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x9ef5326091a111ad, lo: 0xa0911f09ebb9fdd1, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa0b0510fb9714fc2, lo: 0x192dc79edb0fd9a9, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa27043030c496818, lo: 0x9b7a04ef80cfdea8, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa43515ae09e6809e, lo: 0xd1db4831781e1ef, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa5fed6a9b15138ea, lo: 0x1cbd7f621710701b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa7cd93b4e9653569, lo: 0x9ec5b4d5039f72af, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xa9a15ab4ea7c0ef8, lo: 0x541e24ec3531fa73, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xab7a39b5a93ed337, lo: 0x658023b2759e0079, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xad583eea42a14ac6, lo: 0x4980a8c8f59a2ec4, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xaf3b78ad690a4374, lo: 0xdf26101ccbb35033, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb123f581d2ac258f, lo: 0x87d037e96d215d8e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb311c412a9112489, lo: 0x3ecf14dc798a519c, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb504f333f9de6484, lo: 0x597d89b3754abe9f, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb6fd91e328d17791, lo: 0x7165f0ddd541a5a, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xb8fbaf4762fb9ee9, lo: 0x1b879778566b65a2, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xbaff5ab2133e45fb, lo: 0x74d519d24593838c, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xbd08a39f580c36be, lo: 0xa8811fb66d0faf7a, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xbf1799b67a731082, lo: 0xe815d0abcbf0b851, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xc12c4cca66709456, lo: 0x7c457d59a50087b5, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xc346ccda24976407, lo: 0x20ec856128b83a42, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xc5672a115506dadd, lo: 0x3e2ad0c964dd9f37, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xc78d74c8abb9b15c, lo: 0xc13a2e3976c0277e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xc9b9bd866e2f27a2, lo: 0x80e1f92a0511697e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xcbec14fef2727c5c, lo: 0xf4907c8f45ebf6dd, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xce248c151f8480e3, lo: 0xe235838f95f2c6ed, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xd06333daef2b2594, lo: 0xd6d45c6559a4d502, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xd2a81d91f12ae45a, lo: 0x12248e57c3de4028, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xd4f35aabcfedfa1f, lo: 0x5921deffa6262c5b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xd744fccad69d6af4, lo: 0x39a68bb9902d3fde, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xd99d15c278afd7b5, lo: 0xfe873deca3e12bac, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xdbfbb797daf23755, lo: 0x3d840d5a9e29aa64, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xde60f4825e0e9123, lo: 0xdd07a2d9e8466859, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xe0ccdeec2a94e111, lo: 0x65895048dd333ca, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xe33f8972be8a5a51, lo: 0x9bfe90795980eed, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xe5b906e77c8348a8, lo: 0x1e5e8f4a4edbb0ed, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xe8396a503c4bdc68, lo: 0x791790d0ac70c7de, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xeac0c6e7dd24392e, lo: 0xd02d75b3706e54fb, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xed4f301ed9942b84, lo: 0x600d2db6a64bfb12, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xefe4b99bdcdaf5cb, lo: 0x46561cf6948db913, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xf281773c59ffb139, lo: 0xe8980a9cc8f47a4b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xf5257d152486cc2c, lo: 0x7b9d0c7aed980fc3, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xf7d0df730ad13bb8, lo: 0xfe90d496d60fb6eb, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xfa83b2db722a033a, lo: 0x7c25bb14315d7fcd, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xfd3e0c0cf486c174, lo: 0x853f3a5931e0ee03, ex: 0, sgn: 0x0 },
];

const POW_T2_2: [PowDint; 64] = [
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80058baf7fee3b5d, lo: 0x1c718b38e549cb93, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x800b179c82028fd0, lo: 0x945e54e2ae18f2f0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8010a3c708e73282, lo: 0x2b96d62d51c15a07, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8016302f17467628, lo: 0x3690dfe44d11d008, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x801bbcd4afcacb08, lo: 0xe23a986bd3e626f0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x802149b7d51ebefb, lo: 0x7bdbadbc888aeb29, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8026d6d889ecfd69, lo: 0xb904bbfb40d3a2b7, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x802c6436d0e04f50, lo: 0xff8ce94a6797b3ce, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8031f1d2aca39b43, lo: 0xad9db772901d96b6, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80377fac1fe1e56a, lo: 0x61cd0bffd7cfc683, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x803d0dc32d464f85, lo: 0x43456f71b96affd4, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80429c17d77c18ed, lo: 0x49fc841afba9c3c6, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80482aaa212e9e95, lo: 0x86f7b54f6c45c85e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x804db97a0d095b0c, lo: 0x6c9f1f7d1efcfe68, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x805348879db7e67d, lo: 0x171eb1ceef1d1f28, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8058d7d2d5e5f6b0, lo: 0x94d589f608ee4aa2, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x805e675bb83f5f0f, lo: 0x2ed38ab8472b2144, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8063f722477010a1, lo: 0xb1652de1378af1a1, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8069872686241a12, lo: 0xb4ad9233a0390cad, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x806f17687707a7af, lo: 0xe54ec5f966eb1872, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8074a7e81cc7036b, lo: 0x4d204ecfc11f4aab, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x807a38a57a0e94dc, lo: 0x9bf3ef4d9be2d1e4, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x807fc9a0918ae142, lo: 0x7068ab2230585d13, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80855ad965e88b83, lo: 0xa0cc0a49c10ea66b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x808aec4ff9d45430, lo: 0x84099bf6830f2768, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80907e044ffb1984, lo: 0x3aa8b9cbbc65a8ab, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80960ff66b09d765, lo: 0xf7d88c0928ba3947, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x809ba2264dada76a, lo: 0x4a8a4f44bb703db6, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80a13493fa93c0d4, lo: 0x6699dc50dd96b774, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80a6c73f74697897, lo: 0x6e0472ed4ccfa2e0, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80ac5a28bddc4157, lo: 0xba2dc7e0c72e51ba, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80b1ed4fd999ab6c, lo: 0x25335719b6e6fd20, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80b780b4ca4f64df, lo: 0x534dfa7417846aa4, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80bd145792ab3970, lo: 0xfc41c5c2d5336ccc, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80c2a838355b1297, lo: 0x34dc28baed8f3fde, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80c83c56b50cf77f, lo: 0xb880575ea03548c1, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80cdd0b3146f0d11, lo: 0x32c1f98704428c71, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80d3654d562f95ec, lo: 0x890e222a5eb95372, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80d8fa257cfcf26e, lo: 0x24628efd9ca9d59b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80de8f3b8b85a0af, lo: 0x3b13310f5ad57fb1, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80e4248f84783c87, lo: 0x1a9dfefaeb616564, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80e9ba216a837f8c, lo: 0x718d1151d109bf98, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80ef4ff140564116, lo: 0x996709da2e25f04c, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80f4e5ff089f763e, lo: 0xe0adc640acaa6b0b, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x80fa7c4ac60e31e1, lo: 0xd4eb5edc6b341283, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x810012d47b51a4a0, lo: 0x8ccd7223820719e3, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8105a99c2b191ce1, lo: 0xf24ebd6eb9ca4292, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x810b40a1d81406d4, lo: 0xcef03ab14a66550, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8110d7e584f1ec6d, lo: 0x4bf94297d1519822, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x81166f673462756d, lo: 0xd0d8372f966cf15e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x811c0726e9156760, lo: 0xb97931db7b7be2ec, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x81219f24a5baa59d, lo: 0x6abd3b0eab9c7048, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x812737606d023148, lo: 0xdaf888e96508151a, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x812ccfda419c2956, lo: 0xdc8046821f46122e, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x813268922638ca8b, lo: 0x6846ad73a8d9027f, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x813801881d886f7b, lo: 0xe885724f14131287, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x813d9abc2a3b9090, lo: 0x83768490519df895, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8143342e4f02c405, lo: 0x661b22b45e25de18, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x8148cdde8e8ebdec, lo: 0xf11430fef78c6ee, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x814e67cceb90502c, lo: 0x99775205944eadc4, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x815401f968b86a87, lo: 0x7de463a40d18261, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x81599c6408b81a94, lo: 0x8f4a0b6748df7960, ex: 0, sgn: 0x0 },
    PowDint { hi: 0x815f370cce408bc8, lo: 0xe2404468cfe5ab9f, ex: 0, sgn: 0x0 },
];

const POW_P_2: [PowDint; 9] = [
    PowDint { hi: 0xe38e3954a09e560e, lo: 0x0, ex: -4, sgn: 0x0 },
    PowDint { hi: 0x800000399d09d767, lo: 0x0, ex: -3, sgn: 0x1 },
    PowDint { hi: 0x9249249249248676, lo: 0x0, ex: -3, sgn: 0x0 },
    PowDint { hi: 0xaaaaaaaaaaaa9fdd, lo: 0x0, ex: -3, sgn: 0x1 },
    PowDint { hi: 0xcccccccccccccccc, lo: 0xcccdc5fe0ef93b8d, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x600135b960d8, ex: -2, sgn: 0x1 },
    PowDint { hi: 0xaaaaaaaaaaaaaaaa, lo: 0xaaaaaaaaaaa77b5e, ex: -2, sgn: 0x0 },
    PowDint { hi: 0xffffffffffffffff, lo: 0xfffffffffffe33ca, ex: -2, sgn: 0x1 },
    PowDint { hi: 0x8000000000000000, lo: 0x0, ex: 0, sgn: 0x0 },
];

const POW_Q_2: [PowDint; 8] = [
    PowDint { hi: 0xd00d00cd98416862, lo: 0x0, ex: -13, sgn: 0x0 },
    PowDint { hi: 0xb60b60b932146a54, lo: 0x0, ex: -10, sgn: 0x0 },
    PowDint { hi: 0x8888888888888897, lo: 0x0, ex: -7, sgn: 0x0 },
    PowDint { hi: 0xaaaaaaaaaaaaaaa3, lo: 0x0, ex: -5, sgn: 0x0 },
    PowDint { hi: 0xaaaaaaaaaaaaaaaa, lo: 0xaaaaaa6a1e0776ae, ex: -3, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0xc06f3cd29, ex: -1, sgn: 0x0 },
    PowDint { hi: 0x8000000000000000, lo: 0x88, ex: 0, sgn: 0x0 },
    PowDint { hi: 0xffffffffffffffff, lo: 0xffffffffffffffd0, ex: -1, sgn: 0x0 },
];

const POW_INVERSE_3_1: [PowQint; 92] = [
    PowQint { hh: 0xb500000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb300000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb100000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xaf00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xad80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xab80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xaa00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa800000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa680000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa480000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa300000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa180000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9e80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9d00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9b80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9a00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9880000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9700000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9580000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9480000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9300000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9180000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9080000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8f00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8e00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8c80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8b80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8a80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8900000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8800000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8700000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8580000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8480000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8380000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8280000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8180000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xfd00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfb00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf900000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf780000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf580000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf380000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf200000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xf000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xee80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xec80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xeb00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe900000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe780000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe600000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe480000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe300000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xe100000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xdf80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xde00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xdc80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xdb00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd980000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd880000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd700000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd580000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd400000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd280000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd180000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xd000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xce80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xcd80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xcc00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xcb00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc980000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc880000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc700000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc600000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc500000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc380000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc280000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc180000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xc000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xbf00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xbe00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xbd00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xbc00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xba80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb980000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb880000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb780000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb680000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb580000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xb480000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
];

const POW_INVERSE_3_2: [PowQint; 129] = [
    PowQint { hh: 0x8100000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80fc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80f8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80f4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80f0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80ec000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80e8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80e4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80e0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80dc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80d8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80d4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80d0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80cc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80c8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80c4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80c0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80bc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80b8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80b4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80b0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80ac000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80a8000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80a4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80a0000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x809c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8098000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8094000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8090000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x808c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8088000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8084000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8080000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x807c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8078000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8074000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8070000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x806c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8068000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8064000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8060000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x805c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8058000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8054000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8050000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x804c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8048000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8044000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8040000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x803c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8038000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8034000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8030000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x802c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8028000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8024000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8020000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x801c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8018000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8014000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8010000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x800c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8008000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xfff4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffec000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffe4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffdc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffd4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffcc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffc4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffbc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffb4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffac000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xffa4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff9c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff94000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff8c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff84000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff7c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff74000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff6c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff64000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff5c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff54000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff4c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff44000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff3c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff34000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff2c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff24000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff1c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff14000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff0c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xff04000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfefc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfef4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfeec000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfee4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfedc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfed4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfecc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfec4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfebc000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfeb4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfeac000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfea4000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe9c000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe98000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe90000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe88000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe80000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe78000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe70000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe68000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe60000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe58000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe50000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe48000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe40000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe38000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe30000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe28000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe20000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe18000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe10000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe08000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
    PowQint { hh: 0xfe00000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: -1, sgn: 0x0 },
];

const POW_LOG_INV_3_1: [PowQint; 92] = [
    PowQint { hh: 0xb1641795ce3ca97b, hl: 0x7af915300e517391, lh: 0x362aee92bfa25a80, ll: 0x1646679ea2568305, ex: -2, sgn: 0x1 },
    PowQint { hh: 0xabb3b8ba2ad362a4, hl: 0xd5b6506cc17a01f1, lh: 0x706866327ef7c050, ll: 0x628f2d55f109eac9, ex: -2, sgn: 0x1 },
    PowQint { hh: 0xa5f2fcabbbc506da, hl: 0x64ca4fb7ec323d72, lh: 0xa68b0ce7a5e0a7ea, ll: 0xd6cad0f0b6c847ef, ex: -2, sgn: 0x1 },
    PowQint { hh: 0xa0218434353f1de8, hl: 0x6093efa632530ac8, lh: 0x304fb3b2345b41a9, ll: 0xe440d92b32eac488, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x9bb93315fec2d792, hl: 0xa7589fba0865790d, lh: 0x82b75e91fcdfa14e, ll: 0x98d12c3138e33333, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x95c981d5c4e924ed, hl: 0x29404f5aa577d6b1, lh: 0xba0ea3f2ae1e1d07, ll: 0x758e4ab7f718ea9f, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x914a0fde7bcb2d12, hl: 0x1429ed3aea197a5d, lh: 0x355a6f4f0ec5ce8f, ll: 0xc4eca5fff76cbf20, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x8b3ae55d5d30701c, hl: 0xe63eab883717047e, lh: 0xcfa09487833ea69, ll: 0x8791b8732b281e2f, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x86a35abcd5ba5903, hl: 0xec81c3cbd925cccf, lh: 0x6a2f869f2c41ea0a, ll: 0x261913d1bbc49faf, ex: -2, sgn: 0x1 },
    PowQint { hh: 0x8073622d6a80e634, hl: 0x6a97009015316070, lh: 0x9f1d0d49f7cf8122, ll: 0xc0baf08f2dd617cf, ex: -2, sgn: 0x1 },
    PowQint { hh: 0xf7856e5ee2c9b290, hl: 0xc6f2a1b84190a7d6, lh: 0x94261a0e91f0e8f2, ll: 0x960d286867d7da8d, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xee0de5055f63eb06, hl: 0x98a33316df83ba56, lh: 0xa28f0225cea42f20, ll: 0xc8c87785c07b059d, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xe47fbe3cd4d10d61, hl: 0x2ec0f797fdcd1257, lh: 0x1d97a9d046b706c5, ll: 0xc3c4cfd592ff1d1b, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xdada8cf47dad2374, hl: 0x4ffb833c3409ee78, lh: 0x3713df786be7d79f, ll: 0xdfdccbdb9cc5e4fc, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xd11de0ff15ab18c9, hl: 0xb88d83d4cc613f1f, lh: 0x8db36c5996f30e02, ll: 0x67caaac70b1e203f, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xc74946f4436a0552, hl: 0xc4f5cb531201c0d0, lh: 0xe377c62941756dda, ll: 0xbf31ff26e7952aa7, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xbd5c481086c848df, hl: 0x1b596b503040323f, lh: 0xf0a4a6c408595abb, ll: 0x18b2e81de5a7413d, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xb3566a13956a86f6, hl: 0xff1b1e1574d9fd53, lh: 0xd790e4993973cb21, ll: 0xb570c1978023c83, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xa9372f1d0da1bd17, hl: 0x200eb71e58cd36de, lh: 0x631daa222aa1cc5e, ll: 0xc53df36a99bd161e, ex: -3, sgn: 0x1 },
    PowQint { hh: 0x9efe158766314e54, hl: 0xc571827efe892fc4, lh: 0x5fb87ab4717a500, ll: 0x73890974d65b5cfd, ex: -3, sgn: 0x1 },
    PowQint { hh: 0x981eb8c723fe97f4, hl: 0xa31c134fb702d431, lh: 0xa1267633d7a950a6, ll: 0xf1d435478be2e98d, ex: -3, sgn: 0x1 },
    PowQint { hh: 0x8db956a97b3d0148, hl: 0x3023472cd739f9de, lh: 0x3f642654cbb04a9b, ll: 0x501b839196278b37, ex: -3, sgn: 0x1 },
    PowQint { hh: 0x8338a89652cb7150, hl: 0xc647eb86498c2ce1, lh: 0x6fdaaacd24ed99fc, ll: 0x73619b3ac0a2580e, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xf85186008b15330b, hl: 0xe64b8b775997898d, lh: 0x3474d3375b525967, ll: 0x1851f0a96f698496, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xe2f2a47ade3a18ae, hl: 0xb0bf7c0b0d8bb4ec, lh: 0xb357c6e1bb965608, ll: 0xb1f3fb65de3326ac, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xd49369d256ab1b28, hl: 0x5e9154e1d5263cd4, lh: 0xfb3f11769cc680ef, ll: 0x5588fd21488d3117, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xbed3b36bd8966422, hl: 0x240644d7d9ed08ae, lh: 0x8bd331e0f0163a57, ll: 0xad0c8b665d0ba662, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xb032c549ba861d8e, hl: 0xf74e27bc92ce336a, lh: 0x476c441f8cbfb247, ll: 0xb421b4cceddb6dec, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xa176e5f5323781dd, hl: 0xd4f935996c92e8cb, lh: 0xb1ed0cd9e5eb16c4, ll: 0xd070037b7a65dbb6, ex: -4, sgn: 0x1 },
    PowQint { hh: 0x8b29b7751bd70743, hl: 0x12e0b9ee992f236d, lh: 0x21482d3342d35569, ll: 0xbf365c4132567724, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xf85186008b15330b, hl: 0xe64b8b775997898d, lh: 0x3474d3375b525967, ll: 0x1851f0a96f698496, ex: -5, sgn: 0x1 },
    PowQint { hh: 0xda16eb88cb8df614, hl: 0x68a63ecfb66e94ab, lh: 0xce26340fc53dc9e7, ll: 0x7778bea9e4485112, ex: -5, sgn: 0x1 },
    PowQint { hh: 0xac52dd7e4726a463, hl: 0x547a963a91bb3012, lh: 0x6146c24c8704d774, ll: 0x9181c8e24fdd9bf3, ex: -5, sgn: 0x1 },
    PowQint { hh: 0x8d86cc491ecbfe16, hl: 0x51776453b7e8254d, lh: 0x1fe3399d400c4228, ll: 0x939ae69b03a586bc, ex: -5, sgn: 0x1 },
    PowQint { hh: 0xdcfe013d7c8cbfde, hl: 0xa32dbac46f30cffe, lh: 0xda998fa29b9bb98b, ll: 0x121d35ae45b4e2e1, ex: -6, sgn: 0x1 },
    PowQint { hh: 0x9e75221a352ba779, hl: 0xa52b7ea62f2198d0, lh: 0x797189a4ceffb772, ll: 0x67b1205aea8ed5f1, ex: -6, sgn: 0x1 },
    PowQint { hh: 0xbee23afc0853b6e9, hl: 0x289782c20df350a1, lh: 0x4943001d3f0647d1, ll: 0x907db46b91a9be11, ex: -7, sgn: 0x1 },
    PowQint { hh: 0x0, hl: 0x0, lh: 0x0, ll: 0x0, ex: 255, sgn: 0x1 },
    PowQint { hh: 0x0, hl: 0x0, lh: 0x0, ll: 0x0, ex: 255, sgn: 0x1 },
    PowQint { hh: 0xc122451c45155104, hl: 0xb16137f09a002b3c, lh: 0x114425f06f494d45, ll: 0xe2fa6c6fbca3a43a, ex: -7, sgn: 0x0 },
    PowQint { hh: 0xa195492cc06604e6, hl: 0x4a18dff7cdb4ae5c, lh: 0x1b120e15ca3dceb7, ll: 0x62148cc46c40db43, ex: -6, sgn: 0x0 },
    PowQint { hh: 0xe31e9760a5578c63, hl: 0xf9eb2f284f31c35c, lh: 0x739276a47bc0067f, ll: 0x13d3be097b445a02, ex: -6, sgn: 0x0 },
    PowQint { hh: 0x8a4f1f2002d46756, hl: 0x5be970314148c644, lh: 0xd7177b23dafc1e78, ll: 0x62496477de5b9b70, ex: -5, sgn: 0x0 },
    PowQint { hh: 0xab8ae2601e777722, hl: 0x3b89d7f254f8d4d, lh: 0x7fea49aded4406bd, ll: 0xbd68cbc383b2b959, ex: -5, sgn: 0x0 },
    PowQint { hh: 0xcd0c3dab9ef3dd1b, hl: 0x13b26f298aa357c8, lh: 0x307b8ee396d79ef6, ll: 0x801ddc72263552e3, ex: -5, sgn: 0x0 },
    PowQint { hh: 0xe65b9e6eed965c36, hl: 0xe09f5fe2058d6005, lh: 0xb58f9a65c1043b41, ll: 0xe2faca238c300fa9, ex: -5, sgn: 0x0 },
    PowQint { hh: 0x842cc5acf1d03445, hl: 0x1fecdfa819b96097, lh: 0xe362c7f8dd18e5cb, ll: 0x2c885ebb0a67bc24, ex: -4, sgn: 0x0 },
    PowQint { hh: 0x9103dae3c2a4ec67, hl: 0xe0863df62ab56719, lh: 0xe0c7d4d12db021b8, ll: 0x55776e4da79f922a, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xa242f01edefd6a37, hl: 0x469355b78dc796e2, lh: 0xb3c575a2031956ec, ll: 0x395fd54d8695b022, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xaf4ad26cbc8e5be7, hl: 0xe8b8b88a14ff0cd, lh: 0x9ad6b7f2deaa8ae6, ll: 0x47e37e4affafd5a1, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xc0cbf17a071f80dc, hl: 0xf96ffdf76a147ccc, lh: 0x3700761ca4fb5278, ll: 0xf6961709acabf991, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xce06196a692a41fb, hl: 0xbe3ccc15326765f, lh: 0x733187c6d6f39bb8, ll: 0xe3f54edc6e2e0350, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xdb56446d6ad8deff, hl: 0xa8112e35a60e6374, lh: 0xdd62571dda9ce602, ll: 0xe44b58c81d361f18, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xe8bcbc410c9b219d, hl: 0xaf7df76ad29e5b5f, lh: 0xe6a09f8913389334, ll: 0x7de7a2535752b786, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xf639cc185088fe5d, hl: 0x4066e87f2c0f733f, lh: 0x8296a39b87519924, ll: 0x5a18333a98b0adbc, ex: -4, sgn: 0x0 },
    PowQint { hh: 0x842cc5acf1d03445, hl: 0x1fecdfa819b96097, lh: 0xe362c7f8dd18e5cb, ll: 0x2c885ebb0a67bc24, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x8b064012593d85a5, hl: 0x52013c7a80ad089b, lh: 0x42ada32f6b02af2d, ll: 0x88cfab3b8ffc09bc, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x91eb89524e100d23, hl: 0x8fd3df5c52d67e7b, lh: 0x2024f18ebc9b8af6, ll: 0x81f936979eefae26, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x98dcca69d27c263b, hl: 0x8e94203f336fc8c4, lh: 0xcfe4e777e9932f10, ll: 0x9ed7ba1820b6ff5, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x9fda2d2cc9465c4f, hl: 0x32b9565f5355181, lh: 0xdc751798a72b3dc9, ll: 0x56eca518e7d2fe44, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xa6e3dc4bde0e3cdb, hl: 0x570ff874170d2a8, lh: 0xc7be23c834886156, ll: 0xbd706a5a2627f5aa, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xab9be6480c66ea9e, hl: 0x9ae21fd871b8d27c, lh: 0x7851f4e516e5c9bf, ll: 0xc1c5a79f56e96b76, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xb2ba75f46099cf8b, hl: 0x2c3c2e77904afa78, lh: 0x77fa400e7e689a3, ll: 0x30a5f043d61bad59, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xb9e5c83a7e8a655b, hl: 0xcbffe9661fe72421, lh: 0x2096b17331fac5dc, ll: 0x7775b110db2591bd, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xc11e0b2a8d1e0ddb, hl: 0x9a631e830fd30903, lh: 0xd59edb68f6b3f63b, ll: 0x9ede162ed215bb6b, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xc8636dcfe5e6ca0a, hl: 0x88e72835b3292d4f, lh: 0xd07fb98b088395ee, ll: 0x10b2726db3c15971, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xcd43bc6f5d51c3e8, hl: 0xfbfb0e3f0fd23074, lh: 0x435c6598be364fab, ll: 0x938d2827ce902e72, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xd49f69e456cf1b79, hl: 0x5f53bd2e406e66e7, lh: 0x7188af8f4f45b9ee, ll: 0x7ec0d7bfb6b65f0d, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xdc08b985c11e9068, hl: 0x3b9cd767c3b1ac52, lh: 0x81fdd139ee15996c, ll: 0xdf9da9ae69110ecb, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xe1014558bfcda3e2, hl: 0x35470a74be1230ec, lh: 0x7ea4f73313d9cef6, ll: 0x7a6dd1127f07bf9a, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xe881bf932af3dac0, hl: 0xc524848e3443e03f, lh: 0xc22bd8fede6ee351, ll: 0x93f48308bc589a07, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xed89ed86a44a01aa, hl: 0x11d49f96cb88317a, lh: 0xb09cac07eab378a8, ll: 0xe6342851611cc8be, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xf52224f82557a459, hl: 0x8dcca8d7f17fa2a9, lh: 0x330d7e7fe8c1c62a, ll: 0x18d25c613e0e9a6d, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xfa3a589a6f9146d8, hl: 0x388212895529a6fa, lh: 0x937d820ed16d615e, ll: 0x6bf1e0ae92585a10, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x80f572b1363487b9, hl: 0xf5bd0b5b3479d5f4, lh: 0x501b8b4a63fd6f67, ll: 0x6e9f54a7361289b3, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x8389c3026ac3139b, hl: 0x62dda9d2270fa1f4, lh: 0x29aec44c9ebb0731, ll: 0xee2b9479c54b01fb, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x86216b3b0b17188b, hl: 0x163ceae88f720f1d, lh: 0x9a8ffa0ca490b651, ll: 0x815baea454ee87ca, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x8a0b3f79b3bc180f, hl: 0x49b55ea7d3730d7, lh: 0x1f95d048ae9871b6, ll: 0xb7eb0007a2dfe5c0, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x8cab69dcde17d2f7, hl: 0x3ad1aa142b94f169, lh: 0x82d7e38d0ce7657c, ll: 0x800bbe6769b633e0, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x8f4f0b3c44cfa2a2, hl: 0x586e9343c9cfdbac, lh: 0x1fee2e686760d584, ll: 0xc0243088b56a6c0f, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x934b1089a6dc93c1, hl: 0xdf5bb3b60554e151, lh: 0x87a486e65aa1bcd5, ll: 0xad047f998c197d96, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x95f783e6e49a9cfa, hl: 0x4a5004f3ef063312, lh: 0xcac9f0589aff46a5, ll: 0x3b2136f4975a446e, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x98a78f0e9ae71d85, hl: 0x2cdec34784707839, lh: 0x4861cab8c5ee1c94, ll: 0xb0ddc91e9b86138f, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x9b5b3bb5f088b766, hl: 0xd878bbe3d392be25, lh: 0x24f04843d0f8f41, ll: 0xd27746bfed0adcfe, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x9e1293b9998c1daa, hl: 0x5b035eae273a855e, lh: 0xf58182e4db06261c, ll: 0x73db477d896b83f5, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xa22c8f029cfa45a9, hl: 0xdb5b709e0b69e773, lh: 0x5e171935b5381c36, ll: 0x930e7dec83978f45, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xa4ed3f9de620f666, hl: 0x9b5e973353638c10, lh: 0xd81763d28db5c039, ll: 0xaef301c1c91f3649, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xa7b1bf5dd4c07d4e, hl: 0x699db68db75e9a7e, lh: 0x8e98852150ea76b5, ll: 0x2d4a158846053fd7, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xaa7a18dbdf0d44aa, hl: 0x604884a8dd76d08a, lh: 0x6c40e044972eeeb2, ll: 0x8d4e70541a83bec5, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xad4656ddf6fd070c, hl: 0x9ea10260fe452ba2, lh: 0x59b0b64abac9cb07, ll: 0x30a999bf35a66756, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xb0168457848f5f48, hl: 0xbb6f9fb246068d52, lh: 0x3e567a3312c2443d, ll: 0xe963d8ddfd9f7f8b, ex: -2, sgn: 0x0 },
    PowQint { hh: 0xb2eaac6a67005513, hl: 0xf4b716f6fec8156b, lh: 0x2c74b8f4ed61d394, ll: 0x1166335bb2b54fe0, ex: -2, sgn: 0x0 },
];

const POW_LOG_INV_3_2: [PowQint; 129] = [
    PowQint { hh: 0xff015358833c47e1, hl: 0xbb481c8ee1416959, lh: 0xed961f7cd039d43b, ll: 0x3813c435abc461e9, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xfb0933b732572a6d, hl: 0x214cca3dd1d4796a, lh: 0x63275973180916, ll: 0xce33d61e9d12b379, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xf710f492711d9d26, hl: 0xfbc7b38b17b2019, lh: 0x53eb4b80e74f4d9f, ll: 0xec0f1ece69a0881, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xf31895e84b1a6be6, hl: 0xb76782b9e88c84cb, lh: 0x3765e2cb07bc7842, ll: 0x1b2970050550b17b, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xef2017b6cba9cf9a, hl: 0x2dc85881664025b4, lh: 0xce96efdd54fdcc41, ll: 0xc953aa9864a2c806, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xeb2779fbfdf96874, hl: 0xce4ab4e678d0ed03, lh: 0x7c9ecdfd8f89db96, ll: 0xa637f86e778c350c, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xe72ebcb5ed08382b, hl: 0xb60585f4c4bb6062, lh: 0x1caec15031f4dc54, ll: 0x197d0a42fdccbac4, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xe335dfe2a3a69c2b, hl: 0x59bcffe9d5650564, lh: 0x50c342f5fce295a8, ll: 0xac842dc0defcda11, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xdf3ce3802c7647cd, hl: 0x3602021fa93b1e18, lh: 0x4f178f6a8fbb9ca5, ll: 0x4f07c79076670299, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xdb43c78c91ea3e8c, hl: 0x9944002534d09b3d, lh: 0x2354c6de776e85ab, ll: 0x7bfb018bb7288d07, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xd74a8c05de46ce3a, hl: 0x87aa95782311a277, lh: 0x2ba2456733804a75, ll: 0x33512ca3a3f6fe2b, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xd35130ea1ba18930, hl: 0xb88be10313a1303c, lh: 0xc17153c5ab3b0225, ll: 0xe1f11ff3205d196e, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xcf57b63753e14083, hl: 0xad54bc31433dddba, lh: 0x3d675807b776c8c3, ll: 0x50075ac879e03385, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xcb5e1beb90bdfe33, hl: 0xe1b7d813e3f825e0, lh: 0xd24faf76303783f0, ll: 0x55ff6c2398186fbe, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xc7646204dbc0ff5e, hl: 0x14f8c1be7370f218, lh: 0xb165fd239443b62c, ll: 0x237e837cc1f0bdfb, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xc36a88813e44ae6a, hl: 0xac27c5a6139cd30c, lh: 0x3e814a96bc97e05e, ll: 0xa2417a23566b2cd7, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xbf708f5ec1749d3c, hl: 0x2d23a0744e00f594, lh: 0x68f9c68b2e5248, ll: 0x1d701478d6f6c2b6, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xbb76769b6e4d7f5c, hl: 0xd235e25fb9644c30, lh: 0x869c4dd8468b27de, ll: 0x605b72cc1d8025bc, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xb77c3e354d9d242b, hl: 0x361ee0bcb5db0449, lh: 0x567cab7f031b369, ll: 0xd9bec487ee14afeb, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xb381e62a68027106, hl: 0x18660815da3d7962, lh: 0xd14621e31d9f0de1, ll: 0x8fbb93f3b4e5b10e, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xaf876e78c5ed5b77, hl: 0x39c357b6bfdf81b4, lh: 0xf2591df10cea40d0, ll: 0x730872806a501e6e, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xab8cd71e6f9ee35d, hl: 0x5076c62c951204f5, lh: 0xb058f99c8186daa4, ll: 0xae0d7dcbc2a675ab, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xa79220196d290d15, hl: 0x146244d643f7fa2a, lh: 0x90fee0b93d40db31, ll: 0xe67bce480f351d7b, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xa3974967c66edba1, hl: 0x62bb0f3208d9a1ba, lh: 0xcdd5aab43dfdb463, ll: 0x9338ef1dac85e113, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x9f9c530783244ad2, hl: 0x7926e92808bd580c, lh: 0x9a874314df180c72, ll: 0x2272c79abfdb422c, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x9ba13cf6aace496c, hl: 0x4819e620d5fcc067, lh: 0x9066b677760637d4, ll: 0x308f6e39ffa6ca4c, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x97a6073344c2b34b, hl: 0xdc494943d427214e, lh: 0x423f0610339ed04b, ll: 0x185c41879a1a0e44, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x93aab1bb58284b8b, hl: 0xdf0805c4161e404b, lh: 0xb467a7c6839cc262, ll: 0x831c3f31eb48d551, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x8faf3c8cebf6b6a8, hl: 0x2d615caaa0514c3b, lh: 0xf729c68cd270f129, ll: 0xaab9342f19cba76c, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x8bb3a7a606f674a0, hl: 0x85c60c12eca0aedb, lh: 0xa3fb0e5c1d39e0e8, ll: 0x1dca7781b6e7202f, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x87b7f304afc0db1a, hl: 0x4c207a522524f8de, lh: 0x3d54277ac7f378a6, ll: 0xa5d1bbca5392d277, ex: -8, sgn: 0x1 },
    PowQint { hh: 0x83bc1ea6ecc00f81, hl: 0x64243e02c6215a4e, lh: 0xb38c33565546e35c, ll: 0x19646b6a5fd02489, ex: -8, sgn: 0x1 },
    PowQint { hh: 0xff805515885e0250, hl: 0x435ab4da6a5bb48c, lh: 0xcd29dd6d72582491, ll: 0xba6e335a1a33227f, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xf7882d5c7832c6cc, hl: 0x9e06fc84b6ea5e24, lh: 0x699801dab452e328, ll: 0x96dc3d1e75ba8032, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xef8fc61eb4b74f6e, hl: 0x91ab122ee427cfb4, lh: 0x8862e24ccd48f678, ll: 0x95fa76270a5d0366, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xe7971f584945efae, hl: 0x5f832513e3211642, lh: 0xa65998dde4dd76e0, ll: 0xbbb102dc658c60, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xdf9e390540da5fbe, hl: 0x5e7b48cfeeb85aa7, lh: 0xbcaca74cb74df3d2, ll: 0x55bfb0c4fdd76008, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xd7a51321a611b0c1, hl: 0xb36a9f58eb4ccd07, lh: 0x8770a2e82b32cf54, ll: 0xc9fdca283fb5d971, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xcfabada9832a4101, hl: 0x3360751e43c7af35, lh: 0x5d10db5217ec2ab8, ll: 0xc60248447782dce7, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xc7b20898e203b01e, hl: 0x6fab78aca91193cb, lh: 0x5e4d97ba155a9de6, ll: 0xcdd79f978d1afd7b, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xbfb823ebcc1ed344, hl: 0xeb432409cffdad8d, lh: 0x568dc2013b32ced6, ll: 0x72b53615be59209e, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xb7bdff9e4a9da959, hl: 0x793b5acf3a336461, lh: 0x9cffddada1c113a2, ll: 0xb54d414e644993a8, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xafc39bac66434f27, hl: 0xc3ea2cd93f316b33, lh: 0xbfcaabcf0318ef95, ll: 0x85a480f694e7b857, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xa7c8f8122773f38d, hl: 0xfc679a28e9d9f212, lh: 0x487785d971aec0af, ll: 0x61cbdae5b7255821, ex: -9, sgn: 0x1 },
    PowQint { hh: 0x9fce14cb9634cba6, hl: 0xb20f215bd3b58c60, lh: 0xd8ba6eedf272eeb0, ll: 0x574dfcf4f87b33e8, ex: -9, sgn: 0x1 },
    PowQint { hh: 0x97d2f1d4ba2c06f0, hl: 0xd1aacedcefe9d376, lh: 0xb21c7fe4cdbc5967, ll: 0xd35c35c4241c3714, ex: -9, sgn: 0x1 },
    PowQint { hh: 0x8fd78f299aa0c375, hl: 0xcbef6fac33691e95, lh: 0x466fab846a1e3e70, ll: 0xef6ef4000ffc2f4b, ex: -9, sgn: 0x1 },
    PowQint { hh: 0x87dbecc63e7b01ed, hl: 0xe2f1775134c8da75, lh: 0x134f09715ee9c6cf, ll: 0x48be7593379645aa, ex: -9, sgn: 0x1 },
    PowQint { hh: 0xffc0154d588733c5, hl: 0x3c742a7c76356395, lh: 0xb1d845d134023d8e, ll: 0x66ad982559cdd0ce, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xefc7d18dd4485b9e, hl: 0xca47c52b7d7ffce2, lh: 0x13c8ea71e3d8fe30, ll: 0x8edd8e108ea7f135, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xdfcf0e45fbce3e80, hl: 0x7e4cfbd830393b87, lh: 0x83304a61505642d8, ll: 0xceeccccf5069ebf8, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xcfd5cb6dd9ef05dd, hl: 0x7370ae83f9e72748, lh: 0x140f4a016e0c0d28, ll: 0x5aea5efc41fa18fd, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xbfdc08fd78c229b9, hl: 0xe6dbb624f9739781, lh: 0xbbd85b81581c98f8, ll: 0xe1340de77cd6a600, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xafe1c6ece1a058dd, hl: 0x97fa2fd0c9dc723d, lh: 0x998985ef1e4636e0, ll: 0x306c5597c846f0b9, ex: -10, sgn: 0x1 },
    PowQint { hh: 0x9fe705341d236102, hl: 0x7199cd06ae5d39b3, lh: 0x67da60b1a110ff9, ll: 0x14c940c27f248ced, ex: -10, sgn: 0x1 },
    PowQint { hh: 0x8febc3cb332616ff, hl: 0x7b6d1248c3e1fd3f, lh: 0xd8ceb8a313143c9c, ll: 0xe1449e20d24508b2, ex: -10, sgn: 0x1 },
    PowQint { hh: 0xffe0055455887de0, hl: 0x26828c92649a3a38, lh: 0xc3585d8bbd3ac1b8, ll: 0xd315929badc83115, ex: -11, sgn: 0x1 },
    PowQint { hh: 0xdfe7839214b4e8ae, hl: 0xda6959f7f0e01bf0, lh: 0x3ff9151061ec91aa, ll: 0x8f307c96ffa40bba, ex: -11, sgn: 0x1 },
    PowQint { hh: 0xbfee023faf0c2480, hl: 0xb47505bfa5a03b06, lh: 0x2b8ff7c8377c9037, ll: 0x6cd9392c0d17528b, ex: -11, sgn: 0x1 },
    PowQint { hh: 0x9ff3814d2e4a36b2, hl: 0xa8740b91c95df537, lh: 0x5526081fe3d93a56, ll: 0x3f68c3cd00e45f8b, ex: -11, sgn: 0x1 },
    PowQint { hh: 0xfff0015535588833, hl: 0x3c56c598c659c2a2, lh: 0xf5c74f2f07e4f272, ll: 0xc451b2e04ebd63ee, ex: -12, sgn: 0x1 },
    PowQint { hh: 0xbff7008ff5e0c257, hl: 0x379eba7e6465ff63, lh: 0x3535a7e74bbb0089, ll: 0x937a324b4307d36, ex: -12, sgn: 0x1 },
    PowQint { hh: 0xfff8005551558885, hl: 0xde026e271ee0549c, lh: 0x8cd0b8002d083c9b, ll: 0x2e9198222f25f83c, ex: -13, sgn: 0x1 },
    PowQint { hh: 0x0, hl: 0x0, lh: 0x0, ll: 0x0, ex: 255, sgn: 0x1 },
    PowQint { hh: 0x0, hl: 0x0, lh: 0x0, ll: 0x0, ex: 255, sgn: 0x1 },
    PowQint { hh: 0xc004802401440c26, hl: 0xdfeb485085f6f453, lh: 0xb62f8fe41e621f91, ll: 0x274178d2188f9ea7, ex: -13, sgn: 0x0 },
    PowQint { hh: 0xa00640535a37a37a, hl: 0x6bc1e20eac8448b4, lh: 0xdf9f60ec72f7062, ll: 0x6f190de53deca5e8, ex: -12, sgn: 0x0 },
    PowQint { hh: 0xe00c40e4bd6e4efd, hl: 0xc72446cc1bf728bd, lh: 0x5e7d3be7e456c8a7, ll: 0x180e4b0fc869da77, ex: -12, sgn: 0x0 },
    PowQint { hh: 0x900a20f319a3e273, hl: 0x569b26aaa485ea5b, lh: 0xf5e4d6d9243bca81, ll: 0x2714208ba14d04c8, ex: -11, sgn: 0x0 },
    PowQint { hh: 0xb00f21bbe3e388ee, hl: 0x5f69768284463b9b, lh: 0x18baa187613466f, ll: 0x5b94041491764cd7, ex: -11, sgn: 0x0 },
    PowQint { hh: 0xd01522dcc4f87991, hl: 0x14d9d76196d8043a, lh: 0x179e870f7485c2eb, ll: 0x7931552a9aec92fb, ex: -11, sgn: 0x0 },
    PowQint { hh: 0xf01c2465c5e61b6f, hl: 0x661e135f49a47c40, lh: 0x42882a135aa4aa82, ll: 0x82166812bed98c2d, ex: -11, sgn: 0x0 },
    PowQint { hh: 0x881213337898871e, hl: 0x9a31ba0cbc030352, lh: 0xdc58134f3ce2ed6e, ll: 0x6c0826bdc4127939, ex: -10, sgn: 0x0 },
    PowQint { hh: 0x98169478296fad41, hl: 0x7ad1e9c315328f7d, lh: 0xcc0b6a758f391573, ll: 0xa0bdfad5f77c4a7f, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xa81b9608fc3c50ec, hl: 0xf105b66ec4703ede, lh: 0x76406288c82a0e9c, ll: 0xc06e5c3eaccc9b65, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xb82117edf8832797, hl: 0xd6aef30cd312169a, lh: 0x24ed9892618f8da1, ll: 0x6091c8f53e42724e, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xc8271a2f2689e388, hl: 0xe6e2acf8f4d4c249, lh: 0x830dad0cbcb297de, ll: 0x6f8eeb67afc8978d, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xd82d9cd48f574c00, hl: 0x28bb3cd9f2a65fb4, lh: 0x9c8f264a305434a2, ll: 0x719267af576b8da7, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xe8349fe63cb35564, hl: 0x224a96f5a7471c45, lh: 0xd39ed746e5b2ba94, ll: 0xdb742c4b8aeaa82e, ex: -10, sgn: 0x0 },
    PowQint { hh: 0xf83c236c39273972, hl: 0xd462b63756c87e80, lh: 0x157ee3bffb879ef4, ll: 0x9e384ccad23b6068, ex: -10, sgn: 0x0 },
    PowQint { hh: 0x842213b747fec7bb, hl: 0x3ff51287882500ed, lh: 0x124d4848d57cf1e2, ll: 0xca3575b044a7e9d6, ex: -9, sgn: 0x0 },
    PowQint { hh: 0x8c2655faa6a1323f, hl: 0x1ab9679b55f78a6a, lh: 0x84963a91b59a785c, ll: 0xf77577a5e4380677, ex: -9, sgn: 0x0 },
    PowQint { hh: 0x942ad8843ee1a9cd, hl: 0x17e4b7ac6c600cb4, lh: 0x6767118f1a71745b, ll: 0x98a85668eda9496f, ex: -9, sgn: 0x0 },
    PowQint { hh: 0x9c2f9b581787cf0d, hl: 0xfd1a09c848e3950d, lh: 0xe0e66fad558345db, ll: 0xd0914651b6655eb2, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xa4349e7a37bc21ed, hl: 0x318b2ddd9d0a33b3, lh: 0x9dd7a4359a20f4ae, ll: 0x176ea6faed5bf263, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xac39e1eea7080dbc, hl: 0x9dd91e52c79fd070, lh: 0x184596be172aa3d1, ll: 0x8a86b1bb367fee8, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xb43f65b96d55f55a, hl: 0x72de1d99ce252efd, lh: 0x149ec47368e2b10f, ll: 0xb294ccdf83577dc0, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xbc4529de92f13f58, hl: 0xd7bd1d62ef25480d, lh: 0x7b1a44d708e0875b, ll: 0x83a3462cb58566da, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xc44b2e6220866227, hl: 0x7f921124f1ecb59e, lh: 0x7696655fbc6715a6, ll: 0xb820b79a7e7be96f, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xcc5173481f22f03f, hl: 0x271ee1cd6d5cdf9d, lh: 0x808228274a503b4b, ll: 0x3ec027918b227262, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xd457f8949835a44e, hl: 0xfad0cc8b5faea8cb, lh: 0xa39dee1517d770f7, ll: 0x87b62eb6a5071ae6, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xdc5ebe4b958e6d6b, hl: 0xe57a0acb9d5cd4de, lh: 0xd926113c7cf9cae4, ll: 0x2cc6a626c5980669, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xe465c471215e7b41, hl: 0xc81bb5a8d789f443, lh: 0x8c30a4efa2085a91, ll: 0xd8416fa14d8a0531, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xec6d0b0946384a46, hl: 0x9b1beb40437575f4, lh: 0x86e839aee0bd3623, ll: 0x447c2a52014276c5, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xf47492180f0fafef, hl: 0x7944509046652d98, lh: 0xb65fa4f60aca7f76, ll: 0x4229769700e69546, ex: -9, sgn: 0x0 },
    PowQint { hh: 0xfc7c59a18739e6e7, hl: 0x94e51ebff53a2f15, lh: 0x12a476e601733b9f, ll: 0xe7eb2f0e037ceedb, ex: -9, sgn: 0x0 },
    PowQint { hh: 0x824230d4dd36cda4, hl: 0x8bbc7f765b13ebbe, lh: 0x68772abd1ce3258c, ll: 0xe7cf18b488213d56, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x8646551a5a617b6b, hl: 0xf61305ef7390939c, lh: 0x1819673e1d680b66, ll: 0x3bb660c119045dcb, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x8a4a99a34159d69f, hl: 0x3abc32a78afd4b7a, lh: 0xea68f0383acd9ff4, ll: 0xe7d3305627ebab51, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x8e4efe71988d8426, hl: 0x17596a598cb29436, lh: 0x3dddd5d01649b409, ll: 0x314d41b7d5759903, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x92538387669afa1b, hl: 0x1c890bee9a9d743c, lh: 0x7139a25d67ed976c, ll: 0x715b9888be5228e7, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x965828e6b25185ec, hl: 0xeaafbd07b543145c, lh: 0xb28914b789a13376, ll: 0xc286d314221430a0, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x9a5cee9182b15280, hl: 0x6517bc4112d64b17, lh: 0x3e099f46da82a60f, ll: 0x5ac8c579eeb8644c, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x9e61d489deeb6e53, hl: 0xdb94a1dfd653d3a5, lh: 0x46503739bf42fb2e, ll: 0xeabea04e3ce90eed, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xa266dad1ce61d1a3, hl: 0x2ada01ce7ed3607f, lh: 0x99d41a958f292523, ll: 0x2b08613964628dc6, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xa66c016b58a7648c, hl: 0xd3b36c029ea7bb5d, lh: 0x36f49e73617ad152, ll: 0x967313472d10eeee, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xaa71485885800538, hl: 0x94c529f32403828, lh: 0x253f332743a0ff31, ll: 0x6548b3ed5877119a, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xae76af9b5ce08dfb, hl: 0xb6b6676248bba138, lh: 0xb6c98155115da0b7, ll: 0x6fcf6732c378b707, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xb27c3735e6eedb86, hl: 0x7bdd0c2a9c7a679a, lh: 0x5fb1c32c4c750e98, ll: 0xb5b84cc7549d184a, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xb47f0724b1906935, hl: 0x23deb274e953a258, lh: 0x990d7e42e0f2ed1b, ll: 0xe6c4e93f7ba138fe, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xb884bf4697559ffa, hl: 0xdae7e343fa859415, lh: 0x5e4e41c1b5e85e4a, ll: 0xf82d9009ecaad498, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xbc8a97c544fdd5eb, hl: 0x17759bff5c717992, lh: 0x949294749166f218, ll: 0x780bea6b173a668d, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xc09090a2c35aa070, hl: 0x52e7e4dde874dacd, lh: 0xa952b40de6b303a6, ll: 0x46e9f250087d1466, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xc496a9e11b6eb30c, hl: 0xa88971f8277a4d10, lh: 0xcc6e1825f856fe70, ll: 0x18193291e2b36381, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xc89ce382566de587, hl: 0x269de85f0df92587, lh: 0xe65771fd08853e31, ll: 0xa9b4b0681339900, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xcca33d887dbd3a1a, hl: 0x180d255422c3377c, lh: 0x35564b2dfc6a51cc, ll: 0xad4c9d66d29442ba, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xd0a9b7f59af2e3a2, hl: 0x46da70925ee85c05, lh: 0x7b96716bbe5fc916, ll: 0x949df14f9331856d, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xd4b052cbb7d64bcf, hl: 0x37968ceafaf7b452, lh: 0x866ac7791182f8a4, ll: 0x879a1365f37550b8, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xd8b70e0cde601954, hl: 0x5dfba4cfdd38a058, lh: 0xc04093a8c6018f91, ll: 0x343b553466b61759, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xdcbde9bb18ba361b, hl: 0x4ae21abe75d5a19a, lh: 0xd62f6d57c561e135, ll: 0x49b45337d2f46eb8, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xe0c4e5d8713fd576, hl: 0xd3bd4fd98a1e6fe5, lh: 0x625d637fcaa83aa9, ll: 0x32bb34856444782c, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xe4cc0266f27d7a57, hl: 0x33cf7d5ebfb93ad3, lh: 0x6a8d8f7f711ab809, ll: 0xe15b1d297f6f796c, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xe8d33f68a730fd7f, hl: 0x2743c805a4928086, lh: 0x8923300474737280, ll: 0xd02a66f2f0de4bef, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xecda9cdf9a4993ba, hl: 0x5dbeb9795455a5, lh: 0x5b168ca67fe36520, ll: 0xaf0629427a97e44f, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xf0e21acdd6e7d412, hl: 0xb6ed80852ae6fd62, lh: 0xdfbedfa9caad16a4, ll: 0x5f822584035372e8, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xf4e9b935685dbe0b, hl: 0xf237cff1acb306b3, lh: 0x8557e05d2318ee0, ll: 0x5453667bec383296, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xf8f178185a2ebfd9, hl: 0xd81648249cece4c, lh: 0x3f4609735b1102e2, ll: 0x295ae12732b36daf, ex: -8, sgn: 0x0 },
    PowQint { hh: 0xfcf95778b80fbc98, hl: 0x176cd56887ac7fe8, lh: 0xaa02e8447626768d, ll: 0x553f90bb90928bc4, ex: -8, sgn: 0x0 },
    PowQint { hh: 0x8080abac46f38946, hl: 0x662d417ced007a45, lh: 0xc0be1062bd88c8e8, ll: 0xe925964e76028722, ex: -7, sgn: 0x0 },
];

const POW_T1_3: [PowQint; 64] = [
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8164d1f3bc030773, hl: 0x7be56527bd14def4, lh: 0x9eb851655e2e5c4d, ll: 0xd08075ac1f200e4c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x82cd8698ac2ba1d7, hl: 0x3e2a475b46520bff, lh: 0x29f1a4afbefa5d7c, ll: 0x2502f15067378a17, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x843a28c3acde4046, hl: 0x1af92eca13fd1582, lh: 0xd96b414ec4c9d06, ll: 0x806bddad09d9c4a3, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x85aac367cc487b14, hl: 0xc5c95b8c2154c1b2, lh: 0x148a0459e7585151, ll: 0x5d42b362af1ee859, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x871f61969e8d1010, hl: 0x3a1727c57b52a956, lh: 0x259ac58894f4fcb3, ll: 0x5229a7352c9b247b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x88980e8092da8527, hl: 0x5df8d76c98c67562, lh: 0xe623d58b3772ba13, ll: 0x8bc3587fb118c94d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8a14d575496efd9a, hl: 0x80ca1d92c3680c2, lh: 0x259c4df53d76e910, ll: 0xe9c32d22e935007d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8b95c1e3ea8bd6e6, hl: 0xfbe4628758a53c90, lh: 0x1aa84ffbebac349f, ll: 0x91e135ee84a3f734, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8d1adf5b7e5ba9e5, hl: 0xb4c7b4968e41ad36, lh: 0x183926ae7d718dc2, ll: 0x724a166325437476, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8ea4398b45cd53c0, hl: 0x2dc0144c8783d4c5, lh: 0xa11037230b367828, ll: 0xeb90ce3700bf59b6, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9031dc431466b1dc, hl: 0x775814a8494e87e2, lh: 0x43e90e15c2002132, ll: 0x6f398dfe3f7903f1, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x91c3d373ab11c336, hl: 0xfd6d8e0ae5ac9d8, lh: 0x1942b34816fb4f26, ll: 0xf1203caf65bfb9b9, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x935a2b2f13e6e92b, hl: 0xd339940e9d924ee7, lh: 0x2748c36eeaffa273, ll: 0x583eab6852a22bb1, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x94f4efa8fef70961, hl: 0x2e8afad12551de54, lh: 0x4856046901ff6c05, ll: 0x35fb634c2e63a0f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x96942d3720185a00, hl: 0x48ea9b683a9c22c4, lh: 0xe0e68d9f200c5358, ll: 0x9a22b1526bb6a2e4, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9837f0518db8a96f, hl: 0x46ad23182e42f6f6, lh: 0x5e139a1b14fa8178, ll: 0xd78b65cbefa7bb70, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x99e0459320b7fa64, hl: 0xe43086cb34b5fcae, lh: 0x8ac981ca9ceca6b3, ll: 0x1560e51a5df911dc, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9b8d39b9d54e5538, hl: 0xa2a817a2a3cc3f1f, lh: 0x928b5fce34cdf21, ll: 0x9769d9b0a908a786, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9d3ed9a72cffb750, hl: 0xde494cf050e99b0b, lh: 0x1ff17c29677589a0, ll: 0x33a6fe2d4fd53e8a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x9ef5326091a111ad, hl: 0xa0911f09ebb9fdd1, lh: 0x65c15c122133e2a2, ll: 0x21f977fe7c7fa118, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa0b0510fb9714fc2, hl: 0x192dc79edb0fd9a9, lh: 0x782a0735d02b1a20, ll: 0x9f33f7bc78dc629f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa27043030c496818, hl: 0x9b7a04ef80cfdea7, lh: 0x9da4384dbc2c8eae, ll: 0x5a7a799221808de9, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa43515ae09e6809e, hl: 0xd1db4831781e1ee, lh: 0xbae743abfbc07376, ll: 0x4c72418596cc5bd0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa5fed6a9b15138ea, hl: 0x1cbd7f621710701b, lh: 0x1dd170ace2bcfc17, ll: 0x2589c98a8290d3f0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa7cd93b4e9653569, hl: 0x9ec5b4d5039f72af, lh: 0x1424bd194d3999e, ll: 0xdd30939a1d1e929c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xa9a15ab4ea7c0ef8, hl: 0x541e24ec3531fa73, lh: 0x3951f214c02d824a, ll: 0x325c9e2203504517, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xab7a39b5a93ed337, hl: 0x658023b2759e0079, lh: 0x7ad59ec00ebe6393, ll: 0x967357d6b36df9f8, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xad583eea42a14ac6, hl: 0x4980a8c8f59a2ec4, lh: 0x6be409407034fded, ll: 0xb165f141833a67da, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xaf3b78ad690a4374, hl: 0xdf26101ccbb35032, lh: 0xa4502c14f429ded9, ll: 0x5a8c73beaa946990, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb123f581d2ac258f, hl: 0x87d037e96d215d8e, lh: 0x757cfb9913adc577, ll: 0x97ced890d5b0b0c0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb311c412a9112489, hl: 0x3ecf14dc798a519b, lh: 0xfa6e051d6f8bc3ff, ll: 0xba1e54cf684354df, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb504f333f9de6484, hl: 0x597d89b3754abe9f, lh: 0x1d6f60ba893ba84c, ll: 0xed17ac8583339915, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb6fd91e328d17791, hl: 0x7165f0ddd541a59, lh: 0xf88abbe777df360e, ll: 0x20850e774a86cd8f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xb8fbaf4762fb9ee9, hl: 0x1b879778566b65a1, lh: 0xa5ab16cf451056ed, ll: 0x322d7893ed4da9a8, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xbaff5ab2133e45fb, hl: 0x74d519d24593838c, lh: 0x2f30d0bdcaa516d, ll: 0x6c373a75c2828202, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xbd08a39f580c36be, hl: 0xa8811fb66d0faf7a, lh: 0x15b34bbcb0298f41, ll: 0xd9a4be023ece032, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xbf1799b67a731082, hl: 0xe815d0abcbf0b850, lh: 0xa13fc7e6faf9c830, ll: 0x83ea957596be426d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xc12c4cca66709456, hl: 0x7c457d59a50087b5, lh: 0x6b2e5dd607a9969c, ll: 0xdefefee72ae7a33d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xc346ccda24976407, hl: 0x20ec856128b83a42, lh: 0x6b9f89b7dabbcb2b, ll: 0x5b718d616c4fef19, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xc5672a115506dadd, hl: 0x3e2ad0c964dd9f37, lh: 0x6b0f939998251a36, ll: 0xc7686006e4e6c093, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xc78d74c8abb9b15c, hl: 0xc13a2e3976c0277e, lh: 0x4da570a2c574a304, ll: 0xcea65224bc9900d0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xc9b9bd866e2f27a2, hl: 0x80e1f92a0511697e, lh: 0x257ac0db1f419377, ll: 0xf4dd023ff93c7ffb, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xcbec14fef2727c5c, hl: 0xf4907c8f45ebf6dc, lh: 0xeb8a25b7b40c0426, ll: 0x639aa6f940962626, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xce248c151f8480e3, hl: 0xe235838f95f2c6ed, lh: 0x6f28610b8c36485a, ll: 0x2bbd398af35c079f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xd06333daef2b2594, hl: 0xd6d45c6559a4d502, lh: 0x11546d3ea28976d6, ll: 0x2a33269ab05c3e5d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xd2a81d91f12ae45a, hl: 0x12248e57c3de4028, lh: 0x52029c0b81f7be57, ll: 0xfa7663033f05357b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xd4f35aabcfedfa1f, hl: 0x5921deffa6262c5a, lh: 0xb8e7a32e5783da5c, ll: 0xfa628009459a2417, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xd744fccad69d6af4, hl: 0x39a68bb9902d3fde, lh: 0x1d733af522058b16, ll: 0xb5c13ada0e77829a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xd99d15c278afd7b5, hl: 0xfe873deca3e12bab, lh: 0xc0edda4d891be43d, ll: 0xb70cfbb1bdf6eb5d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xdbfbb797daf23755, hl: 0x3d840d5a9e29aa64, lh: 0x481e1ab725b12d56, ll: 0x613b0d1dbfa0d717, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xde60f4825e0e9123, hl: 0xdd07a2d9e8466859, lh: 0x1438495eacdf256, ll: 0xcc2490c8643ef6b4, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xe0ccdeec2a94e111, hl: 0x65895048dd333ca, lh: 0x224b251b33092002, ll: 0x1cb99d3f1ff298a2, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xe33f8972be8a5a51, hl: 0x9bfe90795980eec, lh: 0xf358a8d368fceaea, ll: 0xfa8fcbb2e85b853f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xe5b906e77c8348a8, hl: 0x1e5e8f4a4edbb0ec, lh: 0xaacd6065b6e9f6ac, ll: 0xcefcd5b62a14b818, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xe8396a503c4bdc68, hl: 0x791790d0ac70c7dd, lh: 0xfe312f84fa665204, ll: 0x3a1c6473409c261d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xeac0c6e7dd24392e, hl: 0xd02d75b3706e54fa, lh: 0xc4faace043b7f91c, ll: 0x17d8d1e8ca31880b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xed4f301ed9942b84, hl: 0x600d2db6a64bfb12, lh: 0x3787630a764ae4c9, ll: 0xc8e7c95b06416e6d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xefe4b99bdcdaf5cb, hl: 0x46561cf6948db912, lh: 0xd4a277eaddaa925c, ll: 0x9392870834f21a53, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xf281773c59ffb139, hl: 0xe8980a9cc8f47a4b, lh: 0x2cf0b49df0bd70e9, ll: 0x7c43b0ea5d43228d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xf5257d152486cc2c, hl: 0x7b9d0c7aed980fc3, lh: 0x6f510308677709f5, ll: 0xbdd80329364aa2a0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xf7d0df730ad13bb8, hl: 0xfe90d496d60fb6ea, lh: 0xe914ffb4723793f1, ll: 0xef6797b5a11efb7c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xfa83b2db722a033a, hl: 0x7c25bb14315d7fcc, lh: 0x8006fe21a95d14dc, ll: 0x4844b29bf4af18e8, ex: 0, sgn: 0x0 },
    PowQint { hh: 0xfd3e0c0cf486c174, hl: 0x853f3a5931e0ee03, lh: 0x61b7bb285a60791, ll: 0x9d2285b6754edd61, ex: 0, sgn: 0x0 },
];

const POW_T2_3: [PowQint; 64] = [
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80058baf7fee3b5d, hl: 0x1c718b38e549cb93, lh: 0x34a318717a85d198, ll: 0x945b3ca6120b7d55, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x800b179c82028fd0, hl: 0x945e54e2ae18f2f0, lh: 0x36ee988aaff03620, ll: 0x76cc37ff9584ce15, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8010a3c708e73282, hl: 0x2b96d62d51c15a07, lh: 0x68b51f6090715cda, ll: 0xe7a99fea0d150e10, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8016302f17467628, hl: 0x3690dfe44d11d008, lh: 0x403605216aed73f0, ll: 0x49b8f71dcaa49423, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x801bbcd4afcacb08, hl: 0xe23a986bd3e626f0, lh: 0x5bdd95c213fb273c, ll: 0x9e66ef0d411e38d0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x802149b7d51ebefb, hl: 0x7bdbadbc888aeb29, lh: 0x201cf874aa8cafc4, ll: 0x92f52199af16c4de, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8026d6d889ecfd69, hl: 0xb904bbfb40d3a2b6, lh: 0x84a6d5d525029ce2, ll: 0x32bdce1e8420f0a8, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x802c6436d0e04f50, hl: 0xff8ce94a6797b3ce, lh: 0x345f82f5b1fae20e, ll: 0x3d0b18c06975c162, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8031f1d2aca39b43, hl: 0xad9db772901d96b5, lh: 0x8f6321e8e84c97d3, ll: 0x3cc84ae246bf5abb, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80377fac1fe1e56a, hl: 0x61cd0bffd7cfc682, lh: 0xc0432e96c959387b, ll: 0xb9c4ef247a66c427, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x803d0dc32d464f85, hl: 0x43456f71b96affd4, lh: 0x34c51656768b5277, ll: 0xb09b272d97fcc8, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80429c17d77c18ed, hl: 0x49fc841afba9c3c5, lh: 0xaedee98517f79365, ll: 0x836514d2d81fdf14, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80482aaa212e9e95, hl: 0x86f7b54f6c45c85e, lh: 0x14747b1b6977fb14, ll: 0xbec69e11682e0863, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x804db97a0d095b0c, hl: 0x6c9f1f7d1efcfe68, lh: 0x6b994b07993e3561, ll: 0x9e86080e1001781d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x805348879db7e67d, hl: 0x171eb1ceef1d1f28, lh: 0x5629bb4d6d20a74a, ll: 0x7407003ab22ffa82, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8058d7d2d5e5f6b0, hl: 0x94d589f608ee4aa2, lh: 0x2adc0c3f864ba0f5, ll: 0x9dc70119154b8f9a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x805e675bb83f5f0f, hl: 0x2ed38ab8472b2143, lh: 0xc40f99da125c266f, ll: 0x94d103f4365ed44b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8063f722477010a1, hl: 0xb1652de1378af1a0, lh: 0x8e5b66f89923f0ce, ll: 0x4c9bb4d5be541cc3, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8069872686241a12, hl: 0xb4ad9233a0390cac, lh: 0x930d2b4079a002bd, ll: 0x5cf73638639bbbd6, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x806f17687707a7af, hl: 0xe54ec5f966eb1872, lh: 0x76754509f037248a, ll: 0xd762ffd79b46d451, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8074a7e81cc7036b, hl: 0x4d204ecfc11f4aaa, lh: 0xf02c00376690ea79, ll: 0x233e0911cc8de5f9, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x807a38a57a0e94dc, hl: 0x9bf3ef4d9be2d1e4, lh: 0x6dbfe64309a2b072, ll: 0x3c5cacc11f785d53, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x807fc9a0918ae142, hl: 0x7068ab2230585d12, lh: 0x9fe6067d9e828773, ll: 0xdc2ac4e4e300cb2c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80855ad965e88b83, hl: 0xa0cc0a49c10ea66a, lh: 0xf0eb8fefacaf32d8, ll: 0x78899d5679c5b99e, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x808aec4ff9d45430, hl: 0x84099bf6830f2767, lh: 0x9a875f4408858619, ll: 0xdfa0d299eae4aa3a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80907e044ffb1984, hl: 0x3aa8b9cbbc65a8aa, lh: 0x8b22713e014be438, ll: 0x47da7d37d3e079f6, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80960ff66b09d765, hl: 0xf7d88c0928ba3946, lh: 0xd1441da0989f9760, ll: 0xff7e8daa7390655a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x809ba2264dada76a, hl: 0x4a8a4f44bb703db6, lh: 0x212bb24b9d533796, ll: 0xfcdbcb683daab7f0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80a13493fa93c0d4, hl: 0x6699dc50dd96b773, lh: 0x8712128a139dc866, ll: 0xab9445c9a773244f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80a6c73f74697897, hl: 0x6e0472ed4ccfa2df, lh: 0xc2857930dae5bef1, ll: 0x95df5640f17d2dbe, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80ac5a28bddc4157, hl: 0xba2dc7e0c72e51ba, lh: 0x6765fb22ac558aca, ll: 0x9a33e936c809a0e7, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80b1ed4fd999ab6c, hl: 0x25335719b6e6fd20, lh: 0x1f60261b05f1202, ll: 0x3c355acba4df4fa, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80b780b4ca4f64df, hl: 0x534dfa7417846aa4, lh: 0x68164a4ae2414ea4, ll: 0x2c64cb5808ef6fa6, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80bd145792ab3970, hl: 0xfc41c5c2d5336ccc, lh: 0x65250abea5b33d49, ll: 0xad82dbaac7bfa2e3, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80c2a838355b1297, hl: 0x34dc28baed8f3fde, lh: 0x533c9eca3a17497d, ll: 0xa1b8b14b109d4838, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80c83c56b50cf77f, hl: 0xb880575ea03548c1, lh: 0x4704388d9f1b3cd2, ll: 0x86f4e188e2ca8a59, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80cdd0b3146f0d11, hl: 0x32c1f98704428c71, lh: 0x7e5ed5955b2d4887, ll: 0x5b7e292a686df542, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80d3654d562f95ec, hl: 0x890e222a5eb95372, lh: 0x1197e58ebf689d43, ll: 0x3896d92dd4431f8b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80d8fa257cfcf26e, hl: 0x24628efd9ca9d59a, lh: 0xc5f4be776ef6a61a, ll: 0x101735de189170ec, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80de8f3b8b85a0af, hl: 0x3b13310f5ad57fb0, lh: 0x9bad68937edd6b38, ll: 0xeae4250b29447d4b, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80e4248f84783c87, hl: 0x1a9dfefaeb616563, lh: 0x94426c99024f23f0, ll: 0x235b5252cafbaa02, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80e9ba216a837f8c, hl: 0x718d1151d109bf97, lh: 0x85189bdd7ac4b012, ll: 0x9bea88f10391b325, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80ef4ff140564116, hl: 0x996709da2e25f04b, lh: 0xe18453f8dafeabf1, ll: 0xf5867174289d8d94, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80f4e5ff089f763e, hl: 0xe0adc640acaa6b0a, lh: 0x8b6d28b5eb20d2f2, ll: 0xb125fb6305bf7e6d, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x80fa7c4ac60e31e1, hl: 0xd4eb5edc6b341283, lh: 0x370761b5ce7d7e44, ll: 0xf1eb5df89b727f7c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x810012d47b51a4a0, hl: 0x8ccd7223820719e3, lh: 0x118525e07f78529c, ll: 0x97f6dffe47385081, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8105a99c2b191ce1, hl: 0xf24ebd6eb9ca4292, lh: 0x70f4efb7d5c90568, ll: 0x5301745d3b39c4d0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x810b40a1d81406d4, hl: 0xcef03ab14a6654f, lh: 0xa9c9ffc2ca67ffde, ll: 0xada5b6f36036c85a, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8110d7e584f1ec6d, hl: 0x4bf94297d1519822, lh: 0x9ee96b903910b0f, ll: 0x45fe2b1237a101fc, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x81166f673462756d, hl: 0xd0d8372f966cf15d, lh: 0xb70c0ef050a08aa9, ll: 0xd499953c6b9aa8f0, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x811c0726e9156760, hl: 0xb97931db7b7be2ec, lh: 0x135c526104fa1c29, ll: 0x215ef11d179cc996, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x81219f24a5baa59d, hl: 0x6abd3b0eab9c7047, lh: 0xa7712808fe956328, ll: 0x717f9b1d39438323, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x812737606d023148, hl: 0xdaf888e965081519, lh: 0xada38ad7502e18a9, ll: 0x6ebf0e93981c95f2, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x812ccfda419c2956, hl: 0xdc8046821f46122d, lh: 0x8b2f742bd9d4370a, ll: 0x5718a10a231edabf, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x813268922638ca8b, hl: 0x6846ad73a8d9027f, lh: 0x1163a8bcf6bffce3, ll: 0x2e1b37721d94b76, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x813801881d886f7b, hl: 0xe885724f14131286, lh: 0x9cea3c3530355654, ll: 0xf9c7f1fa9145fa7f, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x813d9abc2a3b9090, hl: 0x83768490519df895, lh: 0x605362ea89eb07d4, ll: 0x4794c4e3bcb98244, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8143342e4f02c405, hl: 0x661b22b45e25de17, lh: 0xa82b3121936ae61d, ll: 0x91fe35aa6124aefb, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8148cdde8e8ebdec, hl: 0xf11430fef78c6ee, lh: 0x932801def6b0fb, ll: 0x8aa35adbcc33b28e, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x814e67cceb90502c, hl: 0x99775205944eadc4, lh: 0x2555ab2151b96f7c, ll: 0x1ab6ca4ae6eda941, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x815401f968b86a87, hl: 0x7de463a40d18260, lh: 0xdc941f1fd7a051c0, ll: 0xdddfd0f8f59dec56, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x81599c6408b81a94, hl: 0x8f4a0b6748df795f, lh: 0x988da3f28bde163d, ll: 0x951855dd23786b9c, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x815f370cce408bc8, hl: 0xe2404468cfe5ab9f, lh: 0x4db5f07dc6319207, ll: 0x221ce2379e877086, ex: 0, sgn: 0x0 },
];

const POW_P_3: [PowQint; 18] = [
    PowQint { hh: 0xe38e39d490f62b2f, hl: 0x0, lh: 0x0, ll: 0x0, ex: -5, sgn: 0x1 },
    PowQint { hh: 0xf0f0f1e1e1d4e1cf, hl: 0xbbb343000334fd0f, lh: 0x0, ll: 0x0, ex: -5, sgn: 0x0 },
    PowQint { hh: 0xffffffffffff88b8, hl: 0xc17633c5a3181e76, lh: 0x0, ll: 0x0, ex: -5, sgn: 0x1 },
    PowQint { hh: 0x8888888888885088, hl: 0x8f6a4426b02f93be, lh: 0x0, ll: 0x0, ex: -4, sgn: 0x0 },
    PowQint { hh: 0x9249249249249249, hl: 0x24a2676c009fc980, lh: 0x0, ll: 0x0, ex: -4, sgn: 0x1 },
    PowQint { hh: 0x9d89d89d89d89d89, hl: 0xd8ab89d5a96621f1, lh: 0x0, ll: 0x0, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xaaaaaaaaaaaaaaaa, hl: 0xaaaaaaaaa815192a, lh: 0x0, ll: 0x0, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xba2e8ba2e8ba2e8b, hl: 0xa2e8ba2e899ae964, lh: 0x0, ll: 0x0, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xcccccccccccccccc, hl: 0xcccccccccccccccd, lh: 0xcc491481418dc51, ll: 0x1cebff4e21be093e, ex: -4, sgn: 0x1 },
    PowQint { hh: 0xe38e38e38e38e38e, hl: 0x38e38e38e38e38e3, lh: 0xba38ce3dcedbed7d, ll: 0xfa2cc6f77565683f, ex: -4, sgn: 0x0 },
    PowQint { hh: 0xffffffffffffffff, hl: 0xffffffffffffffff, lh: 0xfffffffc6072860a, ll: 0x786bd58754911c58, ex: -4, sgn: 0x1 },
    PowQint { hh: 0x9249249249249249, hl: 0x2492492492492492, lh: 0x492492481c930545, ll: 0xf0298bcd6e1b2310, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xaaaaaaaaaaaaaaaa, hl: 0xaaaaaaaaaaaaaaaa, lh: 0xaaaaaaaaaaaaaab8, ll: 0xd8b61a619485f089, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xcccccccccccccccc, hl: 0xcccccccccccccccc, lh: 0xccccccccccccccd2, ll: 0xccc65d183d01d5ef, ex: -3, sgn: 0x0 },
    PowQint { hh: 0xffffffffffffffff, hl: 0xffffffffffffffff, lh: 0xffffffffffffffff, ll: 0xffffffcdc3a6a23c, ex: -3, sgn: 0x1 },
    PowQint { hh: 0xaaaaaaaaaaaaaaaa, hl: 0xaaaaaaaaaaaaaaaa, lh: 0xaaaaaaaaaaaaaaaa, ll: 0xaaaaaaa4aab50b70, ex: -2, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0xd, ex: -1, sgn: 0x1 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
];

const POW_Q_3: [PowQint; 15] = [
    PowQint { hh: 0xc9cba547af749429, hl: 0x0, lh: 0x0, ll: 0x0, ex: -37, sgn: 0x0 },
    PowQint { hh: 0xb092309ec73dd7db, hl: 0x0, lh: 0x0, ll: 0x0, ex: -33, sgn: 0x0 },
    PowQint { hh: 0x8f76c77fc6c4bda8, hl: 0xcd9aab7578033f6d, lh: 0x0, ll: 0x0, ex: -29, sgn: 0x0 },
    PowQint { hh: 0xd7322b3faa271c7d, hl: 0xb3537cbfd60dcb9, lh: 0x0, ll: 0x0, ex: -26, sgn: 0x0 },
    PowQint { hh: 0x93f27dbbc4fae397, hl: 0x780b69f6554de3d9, lh: 0x0, ll: 0x0, ex: -22, sgn: 0x0 },
    PowQint { hh: 0xb8ef1d2ab6399c7d, hl: 0x560e44741a6a8e66, lh: 0x0, ll: 0x0, ex: -19, sgn: 0x0 },
    PowQint { hh: 0xd00d00d00d00d00d, hl: 0xd00d00d00d00cf, lh: 0x0, ll: 0x0, ex: -16, sgn: 0x0 },
    PowQint { hh: 0xd00d00d00d00d00d, hl: 0xd00d00d00d00ce, lh: 0xca5a80878f19216b, ll: 0xd236a7fa15252936, ex: -13, sgn: 0x0 },
    PowQint { hh: 0xb60b60b60b60b60b, hl: 0x60b60b60b60b60b6, lh: 0xb60b60be6ac2e60, ll: 0x800a9987617257e3, ex: -10, sgn: 0x0 },
    PowQint { hh: 0x8888888888888888, hl: 0x8888888888888888, lh: 0x888888890ac16c5a, ll: 0xf78e687c535a714, ex: -7, sgn: 0x0 },
    PowQint { hh: 0xaaaaaaaaaaaaaaaa, hl: 0xaaaaaaaaaaaaaaaa, lh: 0xaaaaaaaaaaaaaaaa, ll: 0x6b3ad4c251cd03d5, ex: -5, sgn: 0x0 },
    PowQint { hh: 0xaaaaaaaaaaaaaaaa, hl: 0xaaaaaaaaaaaaaaaa, lh: 0xaaaaaaaaaaaaaaaa, ll: 0x4df8c3de374c499e, ex: -3, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x1446e270, ex: -1, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x262ce809, ex: 0, sgn: 0x0 },
    PowQint { hh: 0x8000000000000000, hl: 0x0, lh: 0x0, ll: 0x0, ex: 0, sgn: 0x0 },
];

// ---------------------------------------------------------------------------
// tanh
//
// From src/binary64/tanh/tanh.c:
//   Correctly rounded hyperbolic tangent function for binary64 values.
//   Copyright (c) 2023-2026 Alexei Sibidanov, Cyprien Peignier, Paul Zimmermann.
//   Alexei Sibidanov designed the original algorithm, while Cyprien Peignier
//   and Paul Zimmermann extended the fma formula for
//   |x0| <= 0x1.d12ed0af1a27fp-27, and improved the minimax polynomial for
//   x0 <= |x| < 0.25.
//   This file is part of the CORE-MATH project
//   (https://core-math.gitlabpages.inria.fr/). MIT license, as above.
// ---------------------------------------------------------------------------

#[inline(always)]
fn tanh_fasttwosub(x: f64, y: f64) -> (f64, f64) {
    let s = x - y;
    let z = x - s;
    (s, z - y)
}

#[inline(always)]
fn tanh_muldd_acc(xh: f64, xl: f64, ch: f64, cl: f64) -> (f64, f64) {
    let plh = xl * ch;
    let phl = xh * cl;
    let phh = xh * ch;
    let mut phh_rest = fma(xh, ch, -phh);
    phh_rest += phl + plh;
    fasttwosum(phh, phh_rest)
}

#[inline(always)]
fn tanh_mulddd_acc(xh: f64, xl: f64, c: f64) -> (f64, f64) {
    let pl = xl * c;
    let ph = xh * c;
    let mut ph_rest = fma(xh, c, -ph);
    ph_rest += pl;
    fasttwosum(ph, ph_rest)
}

/// On input `l` approximates the upper part of the polynomial (evaluated in
/// double arithmetic only).
fn tanh_polydd(xh: f64, xl: f64, c: &[[f64; 2]], l: f64) -> (f64, f64) {
    let mut i = c.len() - 1;
    let (mut ch, t) = fasttwosum(c[i][0], l);
    let mut cl = t + c[i][1];
    while i > 0 {
        i -= 1;
        (ch, cl) = tanh_muldd_acc(xh, xl, ch, cl);
        let (th, tl) = fasttwosum(c[i][0], ch);
        ch = th;
        cl = (cl + c[i][1]) + tl;
    }
    (ch, cl)
}

#[cold]
fn tanh_exp_accurate(x: f64, t: f64, th: f64, tl: f64) -> (f64, f64) {
    const CH: [[f64; 2]; 3] = [
        [hf!("0x1p+0"), hf!("0x1.6c16bd194535dp-94")],
        [hf!("0x1p-1"), hf!("-0x1.8259d904fd34fp-93")],
        [hf!("0x1.5555555555555p-3"), hf!("0x1.53e93e9f26e62p-57")],
    ];
    const L2H: f64 = hf!("0x1.62e42ffp-13");
    const L2L: f64 = hf!("0x1.718432a1b0e26p-47");
    const L2LL: f64 = hf!("0x1.9ff0342542fc3p-102");
    let dx = x - L2H * t;
    let mut dxl = L2L * t;
    let dxll = L2LL * t + fma(L2L, t, -dxl);
    let dxh = dx + dxl;
    dxl = ((dx - dxh) + dxl) + dxll;
    let fl = dxh
        * (hf!("0x1.5555555555555p-5")
            + dxh * (hf!("0x1.11111113e93e9p-7") + dxh * hf!("0x1.6c16c169400a7p-10")));
    let (fh, fl) = tanh_polydd(dxh, dxl, &CH, fl);
    let (fh, fl) = tanh_muldd_acc(dxh, dxl, fh, fl);
    let (fh, fl) = tanh_muldd_acc(th, tl, fh, fl);
    let zh = th + fh;
    let zl = (th - zh) + fh;
    let uh = zh + tl;
    let ul = ((zh - uh) + tl) + zl;
    let vh = uh + fl;
    let vl = ((uh - vh) + fl) + ul;
    (vh, vl)
}

/// |x| < 0.25.
#[cold]
fn tanh_zero(x: f64) -> f64 {
    const CH: [[f64; 2]; 9] = [
        [hf!("-0x1.5555555555555p-2"), hf!("-0x1.5555555554cc4p-56")],
        [hf!("0x1.1111111111111p-3"), hf!("0x1.111110f8c0178p-59")],
        [hf!("-0x1.ba1ba1ba1ba1cp-5"), hf!("0x1.7917c1d676ff5p-59")],
        [hf!("0x1.664f4882c10fap-6"), hf!("-0x1.9d5cb27c0af28p-63")],
        [hf!("-0x1.226e355e6c23cp-7"), hf!("-0x1.c9674586913f3p-61")],
        [hf!("0x1.d6d3d0e157db3p-9"), hf!("-0x1.71376fa06ce94p-65")],
        [hf!("-0x1.7da36452b5e46p-10"), hf!("-0x1.aba8d51bd9cp-65")],
        [hf!("0x1.3558247faa32dp-11"), hf!("-0x1.e0cfb423aedfdp-65")],
        [hf!("-0x1.f57d76ea30928p-13"), hf!("-0x1.c30601213cae9p-67")],
    ];
    const CL: [f64; 5] = [
        hf!("0x1.967e0a63ca836p-14"),
        hf!("-0x1.497b99d2a77d1p-15"),
        hf!("0x1.0ae346258cbdep-16"),
        hf!("-0x1.aade68fb2f076p-18"),
        hf!("0x1.22e609bf8671fp-19"),
    ];
    let x2 = x * x;
    let x2l = fma(x, x, -x2);
    let y2 = x2 * (CL[0] + x2 * (CL[1] + x2 * (CL[2] + x2 * (CL[3] + x2 * CL[4]))));
    let (y1, y2) = tanh_polydd(x2, x2l, &CH, y2);
    let (y1, y2) = tanh_mulddd_acc(y1, y2, x);
    let (y1, y2) = tanh_muldd_acc(y1, y2, x2, x2l);
    let (y0, y1) = fasttwosum(x, y1);
    let (mut y1, y2) = fasttwosum(y1, y2);
    let mut t = y1.to_bits();
    if t & (!0u64 >> 12) == 0 {
        let w = y2.to_bits();
        if (w ^ t) >> 63 != 0 {
            t = t.wrapping_sub(1);
        } else {
            t = t.wrapping_add(1);
        }
        y1 = f64::from_bits(t);
        if x.abs() == hf!("0x1.ac343b179fec4p-3") {
            return tanh_database(x, y0 + y1);
        }
    }
    y0 + y1
}

#[cold]
fn tanh_database(x: f64, mut f: f64) -> f64 {
    const DB: [[f64; 3]; 12] = [
        [hf!("0x1.ac343b179fec4p-3"), hf!("0x1.a612499c53078p-3"), hf!("0x1p-57")],
        [hf!("0x1.00764a988bf73p-2"), hf!("0x1.f676484c0703bp-3"), hf!("-0x1p-104")],
        [hf!("0x1.17d1e8a63711fp-2"), hf!("0x1.110e96a6c2d96p-2"), hf!("-0x1p-105")],
        [hf!("0x1.291c601a05276p-2"), hf!("0x1.210b7d0c03743p-2"), hf!("0x1p-56")],
        [hf!("0x1.36f33d51c264dp-2"), hf!("0x1.2dbb7b1c91363p-2"), hf!("-0x1p-106")],
        [hf!("0x1.43eaea23649c3p-2"), hf!("0x1.39877ed028641p-2"), hf!("-0x1p-55")],
        [hf!("0x1.d88d7550b2826p-2"), hf!("0x1.b9a3637366afdp-2"), hf!("0x1p-56")],
        [hf!("0x1.e611aa58ab608p-2"), hf!("0x1.c493dc899e4a6p-2"), hf!("-0x1p-55")],
        [hf!("0x1.01efe7ac8c15dp-1"), hf!("0x1.dc3fe1b524821p-2"), hf!("-0x1p-104")],
        [hf!("0x1.1005ec0bccabbp-1"), hf!("0x1.f20b1c8557dedp-2"), hf!("-0x1p-55")],
        [hf!("0x1.33dfeb0fa4bfep-1"), hf!("0x1.1372f9ee76e99p-1"), hf!("0x1p-55")],
        [hf!("0x1.49f24ac5cac35p-1"), hf!("0x1.22c495ff06104p-1"), hf!("-0x1p-104")],
    ];
    let mut a: i32 = 0;
    let mut b: i32 = DB.len() as i32 - 1;
    let mut m = (a + b) / 2;
    let ax = x.abs();
    while a <= b {
        let row = DB[m as usize];
        if row[0] < ax {
            a = m + 1;
        } else if row[0] == ax {
            let s = 1.0f64.copysign(x);
            f = s * row[1] + s * row[2];
            break;
        } else {
            b = m - 1;
        }
        m = (a + b) / 2;
    }
    f
}

/// Hyperbolic tangent, correctly rounded.
pub fn cr_tanh(x: f64) -> f64 {
    // tanh(x) is approximated by a minimax polynomial for |x| < 0.25. Other
    // values use tanh(|x|) = 1 - 2*exp(-2*|x|)/(1 + exp(-2*|x|)); for large
    // |x| > 3.683 that term becomes small and a less precise exponential
    // does.
    let ax = x.abs();
    let aix = ax.to_bits();
    // For |x| >= 0x1.30fc1931f09cap+4, tanh(x) rounds to +1 or -1 to
    // nearest; this avoids a spurious overflow in v0 below.
    if aix >= 0x40330fc1931f09ca {
        if aix > 0x7ff0000000000000 {
            return x + x; // nan
        }
        let f = 1.0f64.copysign(x);
        if aix == 0x7ff0000000000000 {
            return f;
        }
        let df = hf!("0x1p-55").copysign(x);
        return f - df;
    }
    const S: f64 = hf!("-0x1.71547652b82fep+13");
    let v0 = fma(ax, S, hf!("0x1.8000004p+25"));
    let jt = v0.to_bits();
    let tt: u64 = !((1u64 << 27) - 1);
    let t = f64::from_bits(jt & tt) - hf!("0x1.8p25");
    let i1 = ((jt >> 27) & 0x3f) as usize;
    let i0 = ((jt >> 33) & 0x3f) as usize;
    let ie = ((jt << 13) as i64) >> 52;
    let sp = f64::from_bits(((1023 + ie) as u64) << 52);
    const CH: [f64; 4] = [
        hf!("0x1p+1"),
        hf!("0x1p+1"),
        hf!("0x1.55555557e54ffp+0"),
        hf!("0x1.55555553a12f4p-1"),
    ];
    let t0h = TANH_T0[i0][1];
    let t1h = TANH_T1[i1][1];
    let mut th = t0h * t1h;
    let mut tl;
    if aix < 0x400d76c8b4395810 {
        // |x| ~< 3.683
        if aix < 0x3fd0000000000000 {
            // |x| < 0x1p-2
            if aix <= 0x3e4d12ed0af1a27f {
                // |x| <= 0x1.d12ed0af1a27fp-27
                if aix == 0 {
                    return x;
                }
                return fma(x, hf!("-0x1p-55"), x);
            }
            const C: [f64; 8] = [
                hf!("-0x1.5555555555555p-2"),
                hf!("0x1.1111111110f33p-3"),
                hf!("-0x1.ba1ba1b9b8ea6p-5"),
                hf!("0x1.664f4838e0a43p-6"),
                hf!("-0x1.226e17d1bc09bp-7"),
                hf!("0x1.d6c64dfba2565p-9"),
                hf!("-0x1.7bdd094d327afp-10"),
                hf!("0x1.1535ad0c31d0ep-11"),
            ];
            let x2 = x * x;
            let x3 = x2 * x;
            let x4 = x2 * x2;
            let x8 = x4 * x4;
            let p1 = (C[4] + x2 * C[5]) + x4 * (C[6] + x2 * C[7]);
            let mut p0 = (C[0] + x2 * C[1]) + x4 * (C[2] + x2 * C[3]);
            p0 += x8 * p1;
            p0 *= x3;
            let (rh, rl) = fasttwosum(x, p0);
            // The C notes this bound was checked exhaustively on the
            // intervals it names (with and without fma contraction).
            let e = x3 * hf!("0x1.c0p-52");
            let lb = rh + (rl - e);
            let ub = rh + (rl + e);
            if lb == ub {
                return lb;
            }
            return tanh_zero(x);
        }

        let t0l = TANH_T0[i0][0];
        let t1l = TANH_T1[i1][0];
        tl = t0h * t1l + t1h * t0l + fma(t0h, t1h, -th);
        th *= sp;
        tl *= sp;
        const L2H: f64 = hf!("-0x1.62e42ffp-14");
        const L2L: f64 = hf!("-0x1.718432a1b0e26p-48");
        let dx = (L2H * t - ax) - L2L * t;
        let dx2 = dx * dx;
        let p = dx * ((CH[0] + dx * CH[1]) + dx2 * (CH[2] + dx * CH[3]));
        let rh = th;
        let rl = tl + rh * p;
        let (rh, rl) = fasttwosum(rh, rl);

        let (mut ph, mut pl) = (rh, rl);
        let (qh, qd) = fasttwosum(1.0, rh);
        let ql = rl + qd;

        let rqh = 1.0 / qh;
        let rql = (ql * rqh + fma(rqh, qh, -1.0)) * -rqh;
        (ph, pl) = tanh_muldd_acc(ph, pl, rqh, rql);

        // Tested exhaustively upstream, with and without fma contraction.
        let e = rh * hf!("0x1.0dp-62");
        let (mut rh, mut rl) = tanh_fasttwosub(0.5, ph);
        rl -= pl;
        rh *= 2.0f64.copysign(x);
        rl *= 2.0f64.copysign(x);
        let lb = rh + (rl - e);
        let ub = rh + (rl + e);
        if lb == ub {
            return lb;
        }
    } else {
        // 3.683 ~< x < 0x1.30fc1931f09cap+4
        const L2: f64 = hf!("-0x1.62e42fefa39efp-14");
        let dx = fma(L2, t, -ax);
        let dx2 = dx * dx;
        let p = dx * ((CH[0] + dx * CH[1]) + dx2 * (CH[2] + dx * CH[3]));
        let mut rh = th * sp;
        rh += (p + ((2.0 * hf!("0x1.3p-55")) * ax)) * rh;
        // Tested exhaustively upstream, with and without fma contraction.
        let e = rh * hf!("0x1.1p-49");
        rh = (2.0 * rh) / (1.0 + rh);
        let one = 1.0f64.copysign(x);
        rh = rh.copysign(x);
        let lb = one - (rh + e);
        let ub = one - (rh - e);
        if lb == ub {
            return lb;
        }

        let t0l = TANH_T0[i0][0];
        let t1l = TANH_T1[i1][0];
        tl = t0h * t1l + t1h * t0l + fma(t0h, t1h, -th);
        th *= sp;
        tl *= sp;
    }
    let (rh, rl) = tanh_exp_accurate(-2.0 * ax, t, th, tl);
    let (qh, qd) = fasttwosum(1.0, rh);
    let ql = rl + qd;
    let (qh, ql) = fasttwosum(qh, ql);
    let rqh = 1.0 / qh;
    let rql = (ql * rqh + fma(rqh, qh, -1.0)) * -rqh;
    let (ph, pl) = tanh_muldd_acc(rh, rl, rqh, rql);
    let (rh, rl) = tanh_fasttwosub(0.5, ph);
    let rl = rl - pl;
    let (rh, rl) = fasttwosum(rh, rl);
    let s = 2.0f64.copysign(x);
    let res = s * rh + s * rl;
    let lu = rl.to_bits();
    if (lu.wrapping_add(32) & (!0u64 >> 12)) < 65 {
        return tanh_database(x, res);
    }
    res
}

const TANH_T0: [[f64; 2]; 64] = [
    [hf!("0x0p+0"), hf!("0x1p+0")],
    [hf!("-0x1.19083535b085ep-56"), hf!("0x1.02c9a3e778061p+0")],
    [hf!("0x1.d73e2a475b466p-55"), hf!("0x1.059b0d3158574p+0")],
    [hf!("0x1.186be4bb285p-57"), hf!("0x1.0874518759bc8p+0")],
    [hf!("0x1.8a62e4adc610ap-54"), hf!("0x1.0b5586cf9890fp+0")],
    [hf!("0x1.03a1727c57b52p-59"), hf!("0x1.0e3ec32d3d1a2p+0")],
    [hf!("-0x1.6c51039449b3ap-54"), hf!("0x1.11301d0125b51p+0")],
    [hf!("-0x1.32fbf9af1369ep-54"), hf!("0x1.1429aaea92dep+0")],
    [hf!("-0x1.19041b9d78a76p-55"), hf!("0x1.172b83c7d517bp+0")],
    [hf!("0x1.e5b4c7b4968e4p-55"), hf!("0x1.1a35beb6fcb75p+0")],
    [hf!("0x1.e016e00a2643cp-54"), hf!("0x1.1d4873168b9aap+0")],
    [hf!("0x1.dc775814a8494p-55"), hf!("0x1.2063b88628cd6p+0")],
    [hf!("0x1.9b07eb6c70572p-54"), hf!("0x1.2387a6e756238p+0")],
    [hf!("0x1.2bd339940e9dap-55"), hf!("0x1.26b4565e27cddp+0")],
    [hf!("0x1.612e8afad1256p-55"), hf!("0x1.29e9df51fdee1p+0")],
    [hf!("0x1.0024754db41d4p-54"), hf!("0x1.2d285a6e4030bp+0")],
    [hf!("0x1.6f46ad23182e4p-55"), hf!("0x1.306fe0a31b715p+0")],
    [hf!("0x1.32721843659a6p-54"), hf!("0x1.33c08b26416ffp+0")],
    [hf!("-0x1.63aeabf42eae2p-54"), hf!("0x1.371a7373aa9cbp+0")],
    [hf!("-0x1.5e436d661f5e2p-56"), hf!("0x1.3a7db34e59ff7p+0")],
    [hf!("0x1.ada0911f09ebcp-55"), hf!("0x1.3dea64c123422p+0")],
    [hf!("-0x1.ef3691c309278p-58"), hf!("0x1.4160a21f72e2ap+0")],
    [hf!("0x1.89b7a04ef80dp-59"), hf!("0x1.44e086061892dp+0")],
    [hf!("0x1.3c1a3b69062fp-56"), hf!("0x1.486a2b5c13cdp+0")],
    [hf!("0x1.d4397afec42e2p-56"), hf!("0x1.4bfdad5362a27p+0")],
    [hf!("-0x1.4b309d25957e4p-54"), hf!("0x1.4f9b2769d2ca7p+0")],
    [hf!("-0x1.07abe1db13cacp-55"), hf!("0x1.5342b569d4f82p+0")],
    [hf!("0x1.9bb2c011d93acp-54"), hf!("0x1.56f4736b527dap+0")],
    [hf!("0x1.6324c054647acp-54"), hf!("0x1.5ab07dd485429p+0")],
    [hf!("0x1.ba6f93080e65ep-54"), hf!("0x1.5e76f15ad2148p+0")],
    [hf!("-0x1.383c17e40b496p-54"), hf!("0x1.6247eb03a5585p+0")],
    [hf!("-0x1.bb60987591c34p-54"), hf!("0x1.6623882552225p+0")],
    [hf!("-0x1.bdd3413b26456p-54"), hf!("0x1.6a09e667f3bcdp+0")],
    [hf!("-0x1.bbe3a683c88aap-57"), hf!("0x1.6dfb23c651a2fp+0")],
    [hf!("-0x1.16e4786887a9ap-55"), hf!("0x1.71f75e8ec5f74p+0")],
    [hf!("-0x1.0245957316dd4p-54"), hf!("0x1.75feb564267c9p+0")],
    [hf!("-0x1.41577ee04993p-55"), hf!("0x1.7a11473eb0187p+0")],
    [hf!("0x1.05d02ba15797ep-56"), hf!("0x1.7e2f336cf4e62p+0")],
    [hf!("-0x1.d4c1dd41532d8p-54"), hf!("0x1.82589994cce13p+0")],
    [hf!("-0x1.fc6f89bd4f6bap-54"), hf!("0x1.868d99b4492edp+0")],
    [hf!("0x1.6e9f156864b26p-54"), hf!("0x1.8ace5422aa0dbp+0")],
    [hf!("0x1.5cc13a2e3976cp-55"), hf!("0x1.8f1ae99157736p+0")],
    [hf!("-0x1.75fc781b57ebcp-57"), hf!("0x1.93737b0cdc5e5p+0")],
    [hf!("-0x1.d185b7c1b85dp-54"), hf!("0x1.97d829fde4e5p+0")],
    [hf!("0x1.c7c46b071f2bep-56"), hf!("0x1.9c49182a3f09p+0")],
    [hf!("-0x1.359495d1cd532p-54"), hf!("0x1.a0c667b5de565p+0")],
    [hf!("-0x1.d2f6edb8d41e2p-54"), hf!("0x1.a5503b23e255dp+0")],
    [hf!("0x1.0fac90ef7fd32p-54"), hf!("0x1.a9e6b5579fdbfp+0")],
    [hf!("0x1.7a1cd345dcc82p-54"), hf!("0x1.ae89f995ad3adp+0")],
    [hf!("-0x1.2805e3084d708p-57"), hf!("0x1.b33a2b84f15fbp+0")],
    [hf!("-0x1.5584f7e54ac3ap-56"), hf!("0x1.b7f76f2fb5e47p+0")],
    [hf!("0x1.23dd07a2d9e84p-55"), hf!("0x1.bcc1e904bc1d2p+0")],
    [hf!("0x1.11065895048dep-55"), hf!("0x1.c199bdd85529cp+0")],
    [hf!("0x1.2884dff483cacp-54"), hf!("0x1.c67f12e57d14bp+0")],
    [hf!("0x1.503cbd1e949dcp-56"), hf!("0x1.cb720dcef9069p+0")],
    [hf!("-0x1.cbc3743797a9cp-54"), hf!("0x1.d072d4a07897cp+0")],
    [hf!("0x1.2ed02d75b3706p-55"), hf!("0x1.d5818dcfba487p+0")],
    [hf!("0x1.c2300696db532p-54"), hf!("0x1.da9e603db3285p+0")],
    [hf!("-0x1.1a5cd4f184b5cp-54"), hf!("0x1.dfc97337b9b5fp+0")],
    [hf!("0x1.39e8980a9cc9p-55"), hf!("0x1.e502ee78b3ff6p+0")],
    [hf!("-0x1.e9c23179c2894p-54"), hf!("0x1.ea4afa2a490dap+0")],
    [hf!("0x1.dc7f486a4b6bp-54"), hf!("0x1.efa1bee615a27p+0")],
    [hf!("0x1.9d3e12dd8a18ap-54"), hf!("0x1.f50765b6e454p+0")],
    [hf!("0x1.74853f3a5931ep-55"), hf!("0x1.fa7c1819e90d8p+0")],
];

const TANH_T1: [[f64; 2]; 64] = [
    [hf!("0x0p+0"), hf!("0x1p+0")],
    [hf!("0x1.ae8e38c59c72ap-54"), hf!("0x1.000b175effdc7p+0")],
    [hf!("-0x1.7b5d0d58ea8f4p-58"), hf!("0x1.00162f3904052p+0")],
    [hf!("0x1.4115cb6b16a8ep-54"), hf!("0x1.0021478e11ce6p+0")],
    [hf!("-0x1.d7c96f201bb2ep-55"), hf!("0x1.002c605e2e8cfp+0")],
    [hf!("0x1.84711d4c35eap-54"), hf!("0x1.003779a95f959p+0")],
    [hf!("-0x1.0484245243778p-55"), hf!("0x1.0042936faa3d8p+0")],
    [hf!("-0x1.4b237da2025fap-54"), hf!("0x1.004dadb113dap+0")],
    [hf!("-0x1.5e00e62d6b30ep-56"), hf!("0x1.0058c86da1c0ap+0")],
    [hf!("0x1.a1d6cedbb948p-54"), hf!("0x1.0063e3a559473p+0")],
    [hf!("-0x1.4acf197a00142p-54"), hf!("0x1.006eff583fc3dp+0")],
    [hf!("-0x1.eaf2ea42391a6p-57"), hf!("0x1.007a1b865a8cap+0")],
    [hf!("0x1.da93f90835f76p-56"), hf!("0x1.0085382faef83p+0")],
    [hf!("-0x1.6a79084ab093cp-55"), hf!("0x1.00905554425d4p+0")],
    [hf!("0x1.86364f8fbe8f8p-54"), hf!("0x1.009b72f41a12bp+0")],
    [hf!("-0x1.82e8e14e3110ep-55"), hf!("0x1.00a6910f3b6fdp+0")],
    [hf!("-0x1.4f6b2a7609f72p-55"), hf!("0x1.00b1afa5abcbfp+0")],
    [hf!("-0x1.e1a258ea8f71ap-56"), hf!("0x1.00bcceb7707ecp+0")],
    [hf!("0x1.4362ca5bc26f2p-56"), hf!("0x1.00c7ee448ee02p+0")],
    [hf!("0x1.095a56c919d02p-54"), hf!("0x1.00d30e4d0c483p+0")],
    [hf!("-0x1.406ac4e81a646p-57"), hf!("0x1.00de2ed0ee0f5p+0")],
    [hf!("0x1.b5a6902767e08p-54"), hf!("0x1.00e94fd0398ep+0")],
    [hf!("-0x1.91b206085932p-54"), hf!("0x1.00f4714af41d3p+0")],
    [hf!("0x1.427068ab22306p-55"), hf!("0x1.00ff93412315cp+0")],
    [hf!("0x1.c1d0660524e08p-54"), hf!("0x1.010ab5b2cbd11p+0")],
    [hf!("-0x1.e7bdfb3204be8p-54"), hf!("0x1.0115d89ff3a8bp+0")],
    [hf!("0x1.843aa8b9cbbc6p-55"), hf!("0x1.0120fc089ff63p+0")],
    [hf!("-0x1.34104ee7edae8p-56"), hf!("0x1.012c1fecd613bp+0")],
    [hf!("-0x1.2b6aeb6176892p-56"), hf!("0x1.0137444c9b5b5p+0")],
    [hf!("0x1.a8cd33b8a1bb2p-56"), hf!("0x1.01426927f5278p+0")],
    [hf!("0x1.2edc08e5da99ap-56"), hf!("0x1.014d8e7ee8d2fp+0")],
    [hf!("0x1.57ba2dc7e0c72p-55"), hf!("0x1.0158b4517bb88p+0")],
    [hf!("0x1.b61299ab8cdb8p-54"), hf!("0x1.0163da9fb3335p+0")],
    [hf!("-0x1.90565902c5f44p-54"), hf!("0x1.016f0169949edp+0")],
    [hf!("0x1.70fc41c5c2d54p-55"), hf!("0x1.017a28af25567p+0")],
    [hf!("0x1.4b9a6e145d76cp-54"), hf!("0x1.018550706ab62p+0")],
    [hf!("-0x1.008eff5142bfap-56"), hf!("0x1.019078ad6a19fp+0")],
    [hf!("-0x1.77669f033c7dep-54"), hf!("0x1.019ba16628de2p+0")],
    [hf!("-0x1.09bb78eeead0ap-54"), hf!("0x1.01a6ca9aac5f3p+0")],
    [hf!("0x1.371231477ece6p-54"), hf!("0x1.01b1f44af9f9ep+0")],
    [hf!("0x1.5e7626621eb5ap-56"), hf!("0x1.01bd1e77170b4p+0")],
    [hf!("-0x1.bc72b100828a4p-54"), hf!("0x1.01c8491f08f08p+0")],
    [hf!("-0x1.ce39cbbab8bbep-57"), hf!("0x1.01d37442d507p+0")],
    [hf!("0x1.16996709da2e2p-55"), hf!("0x1.01de9fe280ac8p+0")],
    [hf!("-0x1.c11f5239bf536p-55"), hf!("0x1.01e9cbfe113efp+0")],
    [hf!("0x1.e1d4eb5edc6b4p-55"), hf!("0x1.01f4f8958c1c6p+0")],
    [hf!("-0x1.afb99946ee3fp-54"), hf!("0x1.020025a8f6a35p+0")],
    [hf!("-0x1.8f06d8a148a32p-54"), hf!("0x1.020b533856324p+0")],
    [hf!("-0x1.2bf310fc54eb6p-55"), hf!("0x1.02168143b0281p+0")],
    [hf!("-0x1.c95a035eb4176p-54"), hf!("0x1.0221afcb09e3ep+0")],
    [hf!("-0x1.491793e46834cp-54"), hf!("0x1.022cdece68c4fp+0")],
    [hf!("-0x1.3e8d0d9c4909p-56"), hf!("0x1.02380e4dd22adp+0")],
    [hf!("-0x1.314aa16278aa4p-54"), hf!("0x1.02433e494b755p+0")],
    [hf!("0x1.48daf888e965p-55"), hf!("0x1.024e6ec0da046p+0")],
    [hf!("0x1.56dc8046821f4p-55"), hf!("0x1.02599fb483385p+0")],
    [hf!("0x1.45b42356b9d46p-54"), hf!("0x1.0264d1244c719p+0")],
    [hf!("-0x1.082ef51b61d7ep-56"), hf!("0x1.027003103b10ep+0")],
    [hf!("0x1.2106ed0920a34p-56"), hf!("0x1.027b357854772p+0")],
    [hf!("-0x1.fd4cf26ea5d0ep-54"), hf!("0x1.0286685c9e059p+0")],
    [hf!("-0x1.09f8775e78084p-54"), hf!("0x1.02919bbd1d1d8p+0")],
    [hf!("0x1.64cbba902ca28p-58"), hf!("0x1.029ccf99d720ap+0")],
    [hf!("0x1.4383ef231d206p-54"), hf!("0x1.02a803f2d170dp+0")],
    [hf!("0x1.4a47a505b3a46p-54"), hf!("0x1.02b338c811703p+0")],
    [hf!("0x1.e47120223468p-54"), hf!("0x1.02be6e199c811p+0")],
];
