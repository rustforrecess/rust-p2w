//! Exact decimal rounding of a float: `round(x, n)` and `format(x, ".nf")`.
//!
//! Both round the float's EXACT value, not an approximation of it. 2.675 is
//! stored as 2.67499999999999982236431605997495353221893310546875, so
//! `round(2.675, 2)` is 2.67 and `f"{2.675:.2f}"` is "2.67", as in CPython.
//! Scaling first (`nearest(x * 100) / 100`) gets this wrong: the multiply
//! itself rounds 267.4999999999999822… to exactly 267.5, a tie it then
//! breaks to 268.
//!
//! The method is CPython's: work out x × 10ⁿ exactly as a big integer, round
//! it half-to-even, and write its digits. `round` then reads that text back
//! as a float, so the result is the float nearest the rounded decimal.
//!
//! A float is m × 2^q with m < 2^53, so x × 10ⁿ is m × 10ⁿ × 2^q: whole
//! numbers times powers of 2 and 10, which a small fixed-size big integer
//! holds exactly. No allocation and no `std`: the native runtime includes
//! this file by path (`runtime/src/lib.rs`), so the board, the browser's
//! host and the Stepper all run the same code.

/// 32-bit limbs, least significant first. 180 × 32 = 5760 bits covers the
/// largest case, a fraction with all 1074 of its digits (m × 10^1074 × 2,
/// about 3630 bits), and the largest whole float (about 1025 bits).
const LIMBS: usize = 180;

/// A float has at most 1074 digits after the point; past that every digit
/// is 0, so rounding there changes nothing.
const MAX_FRACTION_DIGITS: i32 = 1074;

struct Big {
    limbs: [u32; LIMBS],
    len: usize,
}

impl Big {
    fn from_u64(v: u64) -> Big {
        let mut b = Big {
            limbs: [0; LIMBS],
            len: 0,
        };
        b.limbs[0] = v as u32;
        b.limbs[1] = (v >> 32) as u32;
        b.len = 2;
        b.trim();
        b
    }

    fn trim(&mut self) {
        while self.len > 0 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    fn is_zero(&self) -> bool {
        self.len == 0
    }

    fn is_odd(&self) -> bool {
        self.len > 0 && self.limbs[0] & 1 == 1
    }

    fn mul_small(&mut self, k: u32) {
        let mut carry: u64 = 0;
        for i in 0..self.len {
            let v = self.limbs[i] as u64 * k as u64 + carry;
            self.limbs[i] = v as u32;
            carry = v >> 32;
        }
        if carry != 0 {
            self.limbs[self.len] = carry as u32;
            self.len += 1;
        }
    }

    fn mul_pow10(&mut self, mut n: i32) {
        while n >= 9 {
            self.mul_small(1_000_000_000);
            n -= 9;
        }
        let mut k = 1u32;
        for _ in 0..n {
            k *= 10;
        }
        if k > 1 {
            self.mul_small(k);
        }
    }

    fn shl(&mut self, bits: u32) {
        if self.is_zero() {
            return;
        }
        let words = (bits / 32) as usize;
        let rest = bits % 32;
        if words > 0 {
            for i in (0..self.len).rev() {
                self.limbs[i + words] = self.limbs[i];
            }
            for l in self.limbs.iter_mut().take(words) {
                *l = 0;
            }
            self.len += words;
        }
        if rest > 0 {
            let mut carry = 0u32;
            for i in words..self.len {
                let v = self.limbs[i];
                self.limbs[i] = (v << rest) | carry;
                carry = v >> (32 - rest);
            }
            if carry != 0 {
                self.limbs[self.len] = carry;
                self.len += 1;
            }
        }
    }

    /// Shift right, dropping bits; true if any dropped bit was 1.
    fn shr_sticky(&mut self, bits: u32) -> bool {
        let words = (bits / 32) as usize;
        let rest = bits % 32;
        if words >= self.len {
            let lost = !self.is_zero();
            self.len = 0;
            return lost;
        }
        let mut lost = self.limbs[..words].iter().any(|&l| l != 0);
        if words > 0 {
            for i in words..self.len {
                self.limbs[i - words] = self.limbs[i];
            }
            self.len -= words;
        }
        if rest > 0 {
            lost |= self.limbs[0] & ((1u32 << rest) - 1) != 0;
            for i in 0..self.len {
                let hi = if i + 1 < self.len {
                    self.limbs[i + 1]
                } else {
                    0
                };
                self.limbs[i] = (self.limbs[i] >> rest) | (hi << (32 - rest));
            }
        }
        self.trim();
        lost
    }

    /// Divide in place by a small number; returns the remainder.
    fn div_small(&mut self, d: u32) -> u32 {
        let mut rem: u64 = 0;
        for i in (0..self.len).rev() {
            let cur = (rem << 32) | self.limbs[i] as u64;
            self.limbs[i] = (cur / d as u64) as u32;
            rem = cur % d as u64;
        }
        self.trim();
        rem as u32
    }

    fn add_one(&mut self) {
        for i in 0..self.len {
            let (v, over) = self.limbs[i].overflowing_add(1);
            self.limbs[i] = v;
            if !over {
                return;
            }
        }
        self.limbs[self.len] = 1;
        self.len += 1;
    }

    /// Emit the decimal digits, most significant first, at least `min_len`
    /// of them (zero-padded on the left).
    fn emit_digits(mut self, min_len: usize, emit: &mut dyn FnMut(u8)) {
        // Base-10^9 chunks, least significant first.
        let mut chunks = [0u32; LIMBS * 32 / 29 + 1];
        let mut n = 0;
        while !self.is_zero() {
            chunks[n] = self.div_small(1_000_000_000);
            n += 1;
        }
        // Count the digits so padding can go first.
        let top_digits = if n == 0 {
            0
        } else {
            let mut t = chunks[n - 1];
            let mut d = 0;
            while t > 0 {
                d += 1;
                t /= 10;
            }
            d
        };
        let total = if n == 0 { 0 } else { (n - 1) * 9 + top_digits };
        for _ in total..min_len {
            emit(b'0');
        }
        for i in (0..n).rev() {
            let width = if i == n - 1 { top_digits } else { 9 };
            let mut buf = [0u8; 9];
            let mut c = chunks[i];
            for slot in buf.iter_mut().take(width).rev() {
                *slot = b'0' + (c % 10) as u8;
                c /= 10;
            }
            for &b in buf.iter().take(width) {
                emit(b);
            }
        }
    }
}

/// |x| × 10ⁿ rounded half-to-even to a whole number, exactly. `x` is
/// finite; `n` is in -330..=1074 (callers clamp).
fn scaled_round(x: f64, n: i32) -> Big {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, q) = if exp == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp - 1075)
    };
    // Work with 2 × |x| × 10ⁿ: after flooring, its last bit says whether
    // the dropped part was at least a half, and `sticky` whether it was
    // more than exactly a half.
    let mut big = Big::from_u64(m);
    big.shl(1);
    if q > 0 {
        big.shl(q as u32);
    }
    if n > 0 {
        big.mul_pow10(n);
    }
    let mut sticky = false;
    if q < 0 {
        sticky |= big.shr_sticky((-q) as u32);
    }
    // Dividing by 10 one step at a time floors the same as dividing once.
    for _ in 0..(-n).max(0) {
        sticky |= big.div_small(10) != 0;
    }
    let half = big.is_odd();
    big.shr_sticky(1);
    if half && (sticky || big.is_odd()) {
        big.add_one();
    }
    big
}

/// `format(x, ".nf")`, CPython's text exactly: `n` digits after the point,
/// the exact value rounded half-to-even. A negative number keeps its sign
/// even when it rounds to zero ("-0.00"). Writes the text through `emit`.
pub fn fixed(x: f64, n: u32, emit: &mut dyn FnMut(u8)) {
    if x.is_nan() {
        for &b in b"nan" {
            emit(b);
        }
        return;
    }
    if x.is_sign_negative() {
        emit(b'-');
    }
    if x.is_infinite() {
        for &b in b"inf" {
            emit(b);
        }
        return;
    }
    let digits = (n as i32).min(MAX_FRACTION_DIGITS);
    let big = scaled_round(x.abs(), digits);
    // Split the digits at the point as they stream past.
    let frac = digits as usize;
    let mut count = 0usize;
    let mut total = 0usize;
    big_len_into(&big, frac + 1, &mut total);
    let mut put = |b: u8| {
        if frac > 0 && count == total - frac {
            emit(b'.');
        }
        emit(b);
        count += 1;
    };
    big.emit_digits(frac + 1, &mut put);
    for _ in digits..n as i32 {
        emit(b'0');
    }
}

/// How many digits `emit_digits(min_len)` will write.
fn big_len_into(big: &Big, min_len: usize, out: &mut usize) {
    let copy = Big {
        limbs: big.limbs,
        len: big.len,
    };
    let mut n = 0usize;
    copy.emit_digits(0, &mut |_| n += 1);
    *out = n.max(min_len);
}

/// `round(x, n)` for a float: the float nearest to x rounded half-to-even
/// at the 10⁻ⁿ place (n may be negative: round(1234.5, -2) is 1200.0).
/// `Err(())` when the rounded value is too large for a float, which CPython
/// reports as OverflowError.
pub fn round(x: f64, n: i64) -> Result<f64, ()> {
    if !x.is_finite() || x == 0.0 {
        return Ok(x);
    }
    // CPython's own limits: past 323 places nothing changes, and past
    // -308 every float rounds to (signed) zero.
    if n > 323 {
        return Ok(x);
    }
    if n < -308 {
        return Ok(0.0 * x);
    }
    let n = n as i32;
    let big = scaled_round(x.abs(), n);
    // The text "[-]digits e-n", read back by Rust's correctly rounded
    // parser. At most 309 + 323 digits plus sign and exponent.
    let mut buf = [0u8; 700];
    let mut len = 0usize;
    let mut push = |b: u8| {
        buf[len] = b;
        len += 1;
    };
    if x < 0.0 {
        push(b'-');
    }
    big.emit_digits(1, &mut push);
    push(b'e');
    let mut e = -n;
    if e < 0 {
        push(b'-');
        e = -e;
    }
    let mut ebuf = [0u8; 4];
    let mut k = 0;
    loop {
        ebuf[k] = b'0' + (e % 10) as u8;
        k += 1;
        e /= 10;
        if e == 0 {
            break;
        }
    }
    for i in (0..k).rev() {
        push(ebuf[i]);
    }
    let text = core::str::from_utf8(&buf[..len]).map_err(|_| ())?;
    let v: f64 = text.parse().map_err(|_| ())?;
    if v.is_infinite() { Err(()) } else { Ok(v) }
}

/// A float has at most 767 significant digits; past that every digit is 0.
const MAX_SIG_DIGITS: usize = 780;

/// |x| (finite, not zero) to exactly `p` significant digits, the exact value
/// rounded half-to-even. Writes the digits into `out` and returns the
/// decimal exponent of the first one: x ≈ d.ddd × 10^exponent.
fn significant(x: f64, p: usize, out: &mut [u8; MAX_SIG_DIGITS]) -> i32 {
    let bits = x.to_bits();
    let exp2 = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (m, q) = if exp2 == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp2 - 1075)
    };
    // floor(log2 x), then floor(k × log10 2) by 78913 / 2^18: the true
    // decimal exponent, or one off. The loop settles it, and also catches a
    // rounding carry (9.9996 to 3 digits is 10.0, one place up).
    let k = q + 63 - m.leading_zeros() as i32;
    let mut e = ((k as i64 * 78913) >> 18) as i32;
    for _ in 0..4 {
        let big = scaled_round(x, p as i32 - 1 - e);
        let mut len = 0usize;
        big.emit_digits(0, &mut |d| {
            if len < MAX_SIG_DIGITS {
                out[len] = d;
            }
            len += 1;
        });
        if len == p {
            return e;
        }
        if len > p {
            e += 1;
        } else {
            e -= 1;
        }
    }
    e
}

fn emit_all(bytes: &[u8], emit: &mut dyn FnMut(u8)) {
    for &b in bytes {
        emit(b);
    }
}

/// `e+05`, `e-324`: the exponent with its sign and at least two digits.
fn emit_exponent(e: i32, upper: bool, emit: &mut dyn FnMut(u8)) {
    emit(if upper { b'E' } else { b'e' });
    emit(if e < 0 { b'-' } else { b'+' });
    let mut v = e.unsigned_abs();
    let mut buf = [0u8; 4];
    let mut n = 0;
    while v > 0 || n < 2 {
        buf[n] = b'0' + (v % 10) as u8;
        v /= 10;
        n += 1;
    }
    for i in (0..n).rev() {
        emit(buf[i]);
    }
}

/// CPython's float formats, exactly: `kind` is one of `f F e E g G %`, or
/// `n` for a precision with no type (`f"{x:.3}"`: like `g`, but it keeps a
/// `.0` and switches to an exponent one digit sooner). Every digit comes
/// from the float's exact value, rounded half-to-even.
pub fn format(x: f64, kind: u8, prec: u32, emit: &mut dyn FnMut(u8)) {
    let upper = matches!(kind, b'F' | b'E' | b'G');
    if !x.is_finite() {
        if x.is_infinite() && x < 0.0 {
            emit(b'-');
        }
        let word: &[u8] = match (x.is_nan(), upper) {
            (true, false) => b"nan",
            (true, true) => b"NAN",
            (false, false) => b"inf",
            (false, true) => b"INF",
        };
        emit_all(word, emit);
        if kind == b'%' {
            emit(b'%');
        }
        return;
    }
    match kind {
        b'f' | b'F' => fixed(x, prec, emit),
        // CPython multiplies first, as a float, then formats fixed.
        b'%' => {
            fixed(x * 100.0, prec, emit);
            emit(b'%');
        }
        b'e' | b'E' => scientific(x, prec as usize, upper, emit),
        _ => general(x, prec as usize, kind == b'n', upper, emit),
    }
}

/// `e`: one digit, the point, `p` digits, the exponent.
fn scientific(x: f64, p: usize, upper: bool, emit: &mut dyn FnMut(u8)) {
    if x.is_sign_negative() {
        emit(b'-');
    }
    let mut digits = [b'0'; MAX_SIG_DIGITS];
    let want = (p + 1).min(MAX_SIG_DIGITS);
    let e = if x == 0.0 {
        0
    } else {
        significant(x.abs(), want, &mut digits)
    };
    emit(digits[0]);
    if p > 0 {
        emit(b'.');
        emit_all(&digits[1..want], emit);
        for _ in want..p + 1 {
            emit(b'0');
        }
    }
    emit_exponent(e, upper, emit);
}

/// `g` (and a bare precision, `dot0`): `p` significant digits without
/// trailing zeros, written fixed unless the exponent is below -4 or at
/// least `p` (`p - 1` for a bare precision, which also keeps a `.0`).
fn general(x: f64, p: usize, dot0: bool, upper: bool, emit: &mut dyn FnMut(u8)) {
    let p = p.max(1);
    if x.is_sign_negative() {
        emit(b'-');
    }
    let mut digits = [b'0'; MAX_SIG_DIGITS];
    let want = p.min(MAX_SIG_DIGITS);
    // CPython treats zero as the single digit 0 with the point after it.
    let (mut len, decpt) = if x == 0.0 {
        (1usize, 1i32)
    } else {
        (want, significant(x.abs(), want, &mut digits) + 1)
    };
    while len > 1 && digits[len - 1] == b'0' {
        len -= 1;
    }
    let d = &digits[..len];
    let limit = if dot0 { p as i32 - 1 } else { p as i32 };
    if decpt <= -4 || decpt > limit {
        emit(d[0]);
        if len > 1 {
            emit(b'.');
            emit_all(&d[1..], emit);
        }
        emit_exponent(decpt - 1, upper, emit);
    } else if decpt <= 0 {
        emit_all(b"0.", emit);
        for _ in 0..-decpt {
            emit(b'0');
        }
        emit_all(d, emit);
    } else if decpt as usize >= len {
        emit_all(d, emit);
        for _ in len..decpt as usize {
            emit(b'0');
        }
        if dot0 {
            emit_all(b".0", emit);
        }
    } else {
        emit_all(&d[..decpt as usize], emit);
        emit(b'.');
        emit_all(&d[decpt as usize..], emit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_s(x: f64, n: u32) -> String {
        let mut s = Vec::new();
        fixed(x, n, &mut |b| s.push(b));
        String::from_utf8(s).unwrap()
    }

    #[test]
    fn the_cases_that_started_it() {
        assert_eq!(round(2.675, 2), Ok(2.67));
        assert_eq!(fixed_s(2.675, 2), "2.67");
        assert_eq!(fixed_s(1e22, 2), "10000000000000000000000.00");
        assert_eq!(fixed_s(123456789.98765433, 5), "123456789.98765");
        assert_eq!(fixed_s(0.1, 30), "0.100000000000000005551115123126");
        assert_eq!(fixed_s(450359962737050.06, 1), "450359962737050.1");
    }

    #[test]
    fn ties_go_to_even_on_the_exact_value() {
        assert_eq!(fixed_s(2.5, 0), "2");
        assert_eq!(fixed_s(3.5, 0), "4");
        assert_eq!(fixed_s(0.125, 2), "0.12");
        assert_eq!(fixed_s(0.375, 2), "0.38");
        assert_eq!(round(25.0, -1), Ok(20.0));
        assert_eq!(round(35.0, -1), Ok(40.0));
        assert_eq!(round(1234.5678, -2), Ok(1200.0));
    }

    #[test]
    fn signs_zeros_and_specials() {
        assert_eq!(fixed_s(-0.001, 2), "-0.00");
        assert_eq!(fixed_s(-0.0, 1), "-0.0");
        assert_eq!(fixed_s(f64::INFINITY, 2), "inf");
        assert_eq!(fixed_s(f64::NEG_INFINITY, 2), "-inf");
        assert_eq!(fixed_s(f64::NAN, 2), "nan");
        assert!(round(-0.001, 2).unwrap().is_sign_negative());
        assert_eq!(round(f64::INFINITY, 2), Ok(f64::INFINITY));
        assert_eq!(round(1.5, 400), Ok(1.5));
        assert_eq!(round(1.7976931348623157e308, -308), Err(()));
    }

    #[test]
    fn the_extremes_fit() {
        // The smallest float, with every one of its digits.
        let s = fixed_s(5e-324, 1074);
        assert!(s.starts_with("0.000"));
        assert!(s.ends_with("5"));
        assert_eq!(s.len(), 2 + 1074);
        // More places than a float has: zeros.
        // (CPython: format(5e-324, ".1100f") ends "...5625" + 26 zeros.)
        assert!(fixed_s(5e-324, 1100).ends_with(&format!("5625{}", "0".repeat(26))));
        // The largest float, whole.
        assert_eq!(fixed_s(f64::MAX, 0).len(), 309);
    }
}
