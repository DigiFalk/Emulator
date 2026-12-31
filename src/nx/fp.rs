//! Zwevendekomma volgens ARM-regels. De host doet het rekenwerk; NaN's en minimum/maximum
//! wijken op x86 af en worden hier rechtgezet. Alleen de standaard afrondingsmodus.

pub trait Float: Copy + PartialOrd {
    const DEFAULT_NAN: u64;
    const QUIET: u64;
    const SIGN: u64;
    fn from(bits: u64) -> Self;
    fn bits(self) -> u64;
    fn nan(self) -> bool;
    fn arith(op: Op, a: Self, b: Self) -> Self;
    fn fma(n: Self, a: Self, b: Self) -> Self;
    fn sqrt(self) -> Self;
    fn round(self, mode: Round) -> Self;
    fn to_int(self, fbits: u32, mode: Round, bits: u32, signed: bool) -> u64;
    fn from_int(v: u64, fbits: u32, bits: u32, signed: bool) -> Self;
    fn mul_is_invalid(a: Self, b: Self) -> bool;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Op { Add, Sub, Mul, Div, Max, Min, MaxNum, MinNum }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Round { Even, Up, Down, Zero, Away }

macro_rules! float {
    ($t:ty, $u:ty, $nan:literal, $quiet:literal) => {
        impl Float for $t {
            const DEFAULT_NAN: u64 = $nan;
            const QUIET: u64 = $quiet;
            const SIGN: u64 = 1 << (<$u>::BITS - 1);
            #[inline(always)]
            fn from(bits: u64) -> Self { <$t>::from_bits(bits as $u) }
            #[inline(always)]
            fn bits(self) -> u64 { self.to_bits() as u64 }
            #[inline(always)]
            fn nan(self) -> bool { self.is_nan() }
            fn arith(op: Op, a: Self, b: Self) -> Self {
                match op {
                    Op::Add => a + b,
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    // Bij gelijke waarden beslist het teken: +0 is groter dan -0.
                    Op::Max | Op::MaxNum => if a > b || (a == b && a.is_sign_positive()) { a } else { b },
                    Op::Min | Op::MinNum => if a < b || (a == b && a.is_sign_negative()) { a } else { b },
                }
            }
            fn fma(n: Self, a: Self, b: Self) -> Self { a.mul_add(b, n) }
            fn sqrt(self) -> Self { <$t>::sqrt(self) }
            fn round(self, mode: Round) -> Self {
                match mode {
                    Round::Even => self.round_ties_even(),
                    Round::Up => self.ceil(),
                    Round::Down => self.floor(),
                    Round::Zero => self.trunc(),
                    Round::Away => <$t>::round(self),
                }
            }
            fn to_int(self, fbits: u32, mode: Round, bits: u32, signed: bool) -> u64 {
                // f64 kan elke f32 exact aan, en vermenigvuldigen met een macht van 2 is exact.
                let v = Float::round(self as f64 * 2f64.powi(fbits as i32), mode);
                match (bits, signed) {
                    (32, true) => v as i32 as u32 as u64,
                    (32, false) => v as u32 as u64,
                    (_, true) => v as i64 as u64,
                    _ => v as u64,
                }
            }
            fn from_int(v: u64, fbits: u32, bits: u32, signed: bool) -> Self {
                let f = match (bits, signed) {
                    (32, true) => v as i32 as $t,
                    (32, false) => v as u32 as $t,
                    (_, true) => v as i64 as $t,
                    _ => v as $t,
                };
                f / (2 as $t).powi(fbits as i32)
            }
            fn mul_is_invalid(a: Self, b: Self) -> bool {
                (a.is_infinite() && b == 0.0) || (a == 0.0 && b.is_infinite())
            }
        }
    };
}
float!(f32, u32, 0x7FC0_0000, 0x0040_0000);
float!(f64, u64, 0x7FF8_0000_0000_0000, 0x0008_0000_0000_0000);

fn pick_nan<F: Float>(values: &[u64]) -> Option<u64> {
    let nan = |v: &&u64| F::from(**v).nan();
    values.iter().filter(nan).find(|v| **v & F::QUIET == 0).or_else(|| values.iter().find(nan)).map(|v| v | F::QUIET)
}

fn canonical<F: Float>(v: F) -> u64 {
    if v.nan() { F::DEFAULT_NAN } else { v.bits() }
}

fn binary<F: Float>(op: Op, a: u64, b: u64) -> u64 {
    if matches!(op, Op::MaxNum | Op::MinNum) {
        let quiet = |v: u64| F::from(v).nan() && v & F::QUIET != 0;
        match (quiet(a), quiet(b)) {
            (true, false) if !F::from(b).nan() => return b,
            (false, true) if !F::from(a).nan() => return a,
            _ => {}
        }
    }
    pick_nan::<F>(&[a, b]).unwrap_or_else(|| canonical(F::arith(op, F::from(a), F::from(b))))
}

fn muladd<F: Float>(n: u64, a: u64, b: u64) -> u64 {
    let signalling = [n, a, b].iter().any(|v| F::from(*v).nan() && v & F::QUIET == 0);
    if !signalling && F::mul_is_invalid(F::from(a), F::from(b)) {
        return F::DEFAULT_NAN;
    }
    pick_nan::<F>(&[n, a, b]).unwrap_or_else(|| canonical(F::fma(F::from(n), F::from(a), F::from(b))))
}

fn unary<F: Float>(a: u64, f: impl Fn(F) -> F) -> u64 {
    pick_nan::<F>(&[a]).unwrap_or_else(|| canonical(f(F::from(a))))
}

/// `$e` = elementgrootte in bits (32 of 64); waarden zijn ruwe bits.
macro_rules! by_size {
    ($e:expr, $f:ident($($a:expr),*)) => { if $e == 64 { $f::<f64>($($a),*) } else { $f::<f32>($($a),*) } };
}

pub fn op(e: u32, op: Op, a: u64, b: u64) -> u64 { by_size!(e, binary(op, a, b)) }
pub fn fma(e: u32, n: u64, a: u64, b: u64) -> u64 { by_size!(e, muladd(n, a, b)) }
pub fn sqrt(e: u32, a: u64) -> u64 {
    if e == 64 { unary::<f64>(a, Float::sqrt) } else { unary::<f32>(a, Float::sqrt) }
}
pub fn round(e: u32, a: u64, mode: Round) -> u64 {
    if e == 64 { unary::<f64>(a, |v| Float::round(v, mode)) } else { unary::<f32>(a, |v| Float::round(v, mode)) }
}
pub fn neg(e: u32, a: u64) -> u64 { a ^ (1 << (e - 1)) }
pub fn abs(e: u32, a: u64) -> u64 { a & !(1 << (e - 1)) }
pub fn cmp(e: u32, a: u64, b: u64) -> Option<std::cmp::Ordering> {
    if e == 64 { f64::from_bits(a).partial_cmp(&f64::from_bits(b)) } else { f32::from_bits(a as u32).partial_cmp(&f32::from_bits(b as u32)) }
}
pub fn to_int(e: u32, a: u64, fbits: u32, mode: Round, bits: u32, signed: bool) -> u64 {
    if e == 64 { f64::from_bits(a).to_int(fbits, mode, bits, signed) } else { f32::from_bits(a as u32).to_int(fbits, mode, bits, signed) }
}
pub fn from_int(e: u32, v: u64, fbits: u32, bits: u32, signed: bool) -> u64 {
    if e == 64 { <f64 as Float>::from_int(v, fbits, bits, signed).bits() } else { <f32 as Float>::from_int(v, fbits, bits, signed).bits() }
}
pub fn widen(a: u64) -> u64 {
    let v = f32::from_bits(a as u32);
    if v.is_nan() {
        return (a >> 31 & 1) << 63 | 0x7FF8 << 48 | (a & 0x3F_FFFF) << 29;
    }
    (v as f64).to_bits()
}
pub fn narrow(a: u64) -> u64 {
    let v = f64::from_bits(a);
    if v.is_nan() {
        return (a >> 63) << 31 | 0x7FC0_0000 | (a >> 29 & 0x3F_FFFF);
    }
    (v as f32).to_bits() as u64
}

/// FMULX: als vermenigvuldigen, maar 0 × oneindig geeft ±2.
pub fn mulx(e: u32, a: u64, b: u64) -> u64 {
    let special = if e == 64 { f64::mul_is_invalid(f64::from_bits(a), f64::from_bits(b)) } else { f32::mul_is_invalid(f32::from_bits(a as u32), f32::from_bits(b as u32)) };
    let two = if e == 64 { 2f64.to_bits() } else { 2f32.to_bits() as u64 };
    if special { two | (a ^ b) & 1 << (e - 1) } else { op(e, Op::Mul, a, b) }
}

/// FRECPS (2 - a*b) en FRSQRTS ((3 - a*b) / 2), met één afronding.
pub fn newton(e: u32, a: u64, b: u64, sqrt: bool) -> u64 {
    let a = neg(e, a);
    let (x, y) = if e == 64 { (f64::from_bits(a), f64::from_bits(b)) } else { (f32::from_bits(a as u32) as f64, f32::from_bits(b as u32) as f64) };
    let from = |v: f64| if e == 64 { v.to_bits() } else { (v as f32).to_bits() as u64 };
    if f64::mul_is_invalid(x, y) {
        return from(if sqrt { 1.5 } else { 2.0 });
    }
    if !sqrt {
        return fma(e, from(2.0), a, b);
    }
    // Eerst halveren houdt het resultaat bij één afronding, zolang de helft exact is.
    let halve = |v: f64| from(v * 0.5);
    let (ha, hb) = if x.abs() >= y.abs() { (halve(x), b) } else { (a, halve(y)) };
    if x.is_nan() || y.is_nan() { fma(e, from(1.5), a, b) } else { fma(e, from(1.5), ha, hb) }
}

/// FRECPE en FRSQRTE: de tabelschatting uit de ARM-handleiding (8 bits nauwkeurig).
pub fn estimate(e: u32, a: u64, sqrt: bool) -> u64 {
    let (frac_bits, exp_max, default_nan) = if e == 64 { (52, 2047i64, f64::DEFAULT_NAN) } else { (23, 255, f32::DEFAULT_NAN) };
    let sign = a & 1 << (e - 1);
    let mut exp = (a >> frac_bits) as i64 & exp_max;
    let mut frac = (a & ((1 << frac_bits) - 1)) << (52 - frac_bits);
    if exp == exp_max && frac != 0 {
        return a | 1 << (frac_bits - 1);
    }
    let infinity = (exp_max as u64) << frac_bits;
    if exp == 0 && frac == 0 {
        return sign | infinity;
    }
    if sqrt && sign != 0 {
        return default_nan;
    }
    if exp == exp_max {
        return sign;
    }
    let pack = |exp: i64, frac: u64| sign | (exp as u64) << frac_bits | frac >> (52 - frac_bits);
    if sqrt {
        if exp == 0 {
            while frac >> 51 == 0 {
                (frac, exp) = (frac << 1, exp - 1);
            }
            frac = frac << 1 & ((1 << 52) - 1);
        }
        let mut s = if exp & 1 == 0 { 256 | frac >> 44 } else { 128 | frac >> 45 };
        s = if s < 256 { s * 2 + 1 } else { ((s >> 1 << 1) + 1) * 2 };
        let mut b = 512;
        while s * (b + 1) * (b + 1) < 1 << 28 {
            b += 1;
        }
        let r = b.div_ceil(2);
        return pack((exp_max / 2 * 3 - 1 - exp).div_euclid(2), (r & 0xFF) << 44);
    }
    let tiny = if e == 64 { a & !(1 << 63) < 1 << 50 } else { a & 0x7FFF_FFFF < 1 << 21 };
    if tiny {
        return sign | infinity;
    }
    if exp == 0 {
        if frac >> 51 == 0 {
            (exp, frac) = (-1, frac << 2);
        } else {
            frac <<= 1;
        }
        frac &= (1 << 52) - 1;
    }
    let s = (256 | frac >> 44) * 2 + 1;
    let r = ((1 << 19) / s).div_ceil(2);
    let out = exp_max / 2 * 2 - 1 - exp;
    let mut frac = (r & 0xFF) << 44;
    if out <= 0 {
        frac = (1 << 51 | frac >> 1) >> -out;
    }
    pack(out.max(0), frac)
}
