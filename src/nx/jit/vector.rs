//! Zwevendekomma en vectoren. Uitkomsten worden eerst in kladregisters gemaakt; pas als vaststaat
//! dat x86 en ARM het eens zijn gaan ze naar het ARM-register. Waar ze verschillen (niet-getallen,
//! getallen die niet in een geheel getal passen) doet de interpreter het over.

use super::block::{Kind, Translator};
use super::x86::*;
use crate::nx::cpu::{bit, bits, ones};
use crate::nx::simd::{expand_fp, modified_imm};

const X0: u8 = 0;
const X1: u8 = 1;
const X2: u8 = 2;
const X3: u8 = 3;

/// Dezelfde waarde in elk element.
fn splat(e: u32, v: u64) -> u128 {
    (0..128 / e).fold(0, |out, k| out | ((v & ones(e)) as u128) << (k * e))
}
/// Schudpatroon voor VPSHUFB; `None` geeft nul.
fn shuffle(f: impl Fn(u32) -> Option<u32>) -> Rm {
    Rm::C((0..16).fold(0, |out, k| out | (f(k).unwrap_or(0x80) as u128) << (k * 8)))
}

#[derive(Clone, Copy, PartialEq)]
enum Fp { Add, Sub, Mul, Div, Min, Max }

/// Vorm van een bewerking: elementgrootte, breedte, en of het om één los element gaat.
#[derive(Clone, Copy)]
struct Form {
    e: u32,
    width: u32,
    scalar: bool,
}

impl Form {
    fn scalar(e: u32) -> Self {
        Self { e, width: e, scalar: true }
    }
    fn pp(self) -> u8 {
        (self.e == 64) as u8 | (self.scalar as u8) << 1
    }
}

impl Translator {
    // ---- bouwstenen ----

    fn p(&mut self, op: u8, d: u8, a: u8, b: Rm) {
        self.a.vex(1, 1, false, op, d, a, b);
    }
    fn p38(&mut self, op: u8, d: u8, a: u8, b: Rm) {
        self.a.vex(1, 2, false, op, d, a, b);
    }
    fn and(&mut self, d: u8, a: u8, b: Rm) {
        self.p(0xDB, d, a, b);
    }
    fn xor(&mut self, d: u8, a: u8, b: Rm) {
        self.p(0xEF, d, a, b);
    }
    fn or(&mut self, d: u8, a: u8, b: Rm) {
        self.p(0xEB, d, a, b);
    }
    fn invert(&mut self, d: u8, a: u8) {
        self.xor(d, a, Rm::C(u128::MAX));
    }
    /// Kiest de instructie per elementgrootte; `ops` loopt van 8 naar 64 bits als (tabel, code).
    fn by_size(&mut self, ops: [(u8, u8); 4], e: u32, d: u8, a: u8, b: Rm) -> bool {
        let (map, op) = ops[e.trailing_zeros() as usize - 3];
        if map != 0 {
            self.a.vex(1, map, false, op, d, a, b);
        }
        map != 0
    }
    fn add(&mut self, e: u32, d: u8, a: u8, b: Rm) {
        self.by_size([(1, 0xFC), (1, 0xFD), (1, 0xFE), (1, 0xD4)], e, d, a, b);
    }
    fn sub(&mut self, e: u32, d: u8, a: u8, b: Rm) {
        self.by_size([(1, 0xF8), (1, 0xF9), (1, 0xFA), (1, 0xFB)], e, d, a, b);
    }
    fn equal(&mut self, e: u32, d: u8, a: u8, b: Rm) {
        self.by_size([(1, 0x74), (1, 0x75), (1, 0x76), (2, 0x29)], e, d, a, b);
    }
    fn greater(&mut self, e: u32, d: u8, a: u8, b: Rm) {
        self.by_size([(1, 0x64), (1, 0x65), (1, 0x66), (2, 0x37)], e, d, a, b);
    }
    fn max(&mut self, e: u32, u: bool, d: u8, a: u8, b: Rm) -> bool {
        let ops = if u { [(1, 0xDE), (2, 0x3E), (2, 0x3F), (0, 0)] } else { [(2, 0x3C), (1, 0xEE), (2, 0x3D), (0, 0)] };
        self.by_size(ops, e, d, a, b)
    }
    fn min(&mut self, e: u32, u: bool, d: u8, a: u8, b: Rm) -> bool {
        let ops = if u { [(1, 0xDA), (2, 0x3A), (2, 0x3B), (0, 0)] } else { [(2, 0x38), (1, 0xEA), (2, 0x39), (0, 0)] };
        self.by_size(ops, e, d, a, b)
    }
    fn mul(&mut self, e: u32, d: u8, a: u8, b: Rm) -> bool {
        self.by_size([(0, 0), (1, 0xD5), (2, 0x40), (0, 0)], e, d, a, b)
    }
    /// Schuift elementen van 16, 32 of 64 bits; `way` is 2 (rechts), 4 (met teken) of 6 (links).
    fn shift_lanes(&mut self, way: u8, e: u32, d: u8, s: u8, n: u32) {
        let op = 0x71 + (e.trailing_zeros() as u8 - 4);
        self.a.vexi(1, 1, false, op, way, d, Rm::R(s), n as u8);
    }
    fn shl(&mut self, e: u32, d: u8, s: u8, n: u32) {
        if e == 8 {
            self.shift_lanes(6, 16, d, s, n);
            return self.and(d, d, Rm::C(splat(8, 0xFF << n)));
        }
        self.shift_lanes(6, e, d, s, n);
    }
    fn shr(&mut self, e: u32, unsigned: bool, d: u8, s: u8, n: u32) {
        if !unsigned && matches!(e, 16 | 32) {
            return self.shift_lanes(4, e, d, s, n);
        }
        let n = if unsigned { n } else { n.min(e - 1) };
        if e == 8 {
            self.shift_lanes(2, 16, d, s, n);
            self.and(d, d, Rm::C(splat(8, 0xFF >> n)));
        } else {
            self.shift_lanes(2, e, d, s, n);
        }
        if !unsigned {
            let sign = Rm::C(splat(e, 1 << (e - 1 - n)));
            self.xor(d, d, sign);
            self.sub(e, d, d, sign);
        }
    }
    fn pshufb(&mut self, d: u8, s: u8, pattern: Rm) {
        self.p38(0x00, d, s, pattern);
    }
    fn pshufd(&mut self, d: u8, s: u8, order: u8) {
        self.a.vexi(1, 1, false, 0x70, d, 0, Rm::R(s), order);
    }
    fn low_halves(&mut self, d: u8, a: u8, b: u8) {
        self.p(0x6C, d, a, Rm::R(b));
    }
    fn high_halves(&mut self, d: u8, a: u8, b: u8) {
        self.p(0x6D, d, a, Rm::R(b));
    }
    pub(super) fn repeat(&mut self, e: u32, d: u8, s: u8, index: u32) {
        match e {
            64 => self.pshufd(d, s, if index == 0 { 0x44 } else { 0xEE }),
            32 => self.pshufd(d, s, index as u8 * 0x55),
            _ => self.pshufb(d, s, shuffle(|k| Some(index * e / 8 + k % (e / 8)))),
        }
    }
    /// Elementen uit de onderste (of bovenste) helft twee keer zo breed.
    fn widen(&mut self, e: u32, unsigned: bool, upper: bool, d: u8, s: u8) {
        let from = if upper { self.high_halves(d, s, s); d } else { s };
        let op = [0x20, 0x23, 0x25][e.trailing_zeros() as usize - 3] + if unsigned { 0x10 } else { 0 };
        self.p38(op, d, 0, Rm::R(from));
    }
    /// Van elk dubbel element het onderste (of bovenste) deel, achter elkaar in de onderste helft.
    fn narrow(&mut self, e: u32, high: bool, d: u8, s: u8) {
        let b = e / 8;
        self.pshufb(d, s, shuffle(|k| (k < 8).then(|| k / b * b * 2 + k % b + if high { b } else { 0 })));
    }
    /// De even elementen van a en dan b in X1, de oneven in X2. Gebruikt ook X0 en X3.
    fn pairs(&mut self, e: u32, width: u32, mut a: u8, mut b: u8) {
        if width == 64 {
            self.low_halves(X0, a, b);
            (a, b) = (X0, X0);
        }
        match e {
            64 => {
                self.low_halves(X1, a, b);
                self.high_halves(X2, a, b);
            }
            32 => {
                self.a.vexi(0, 1, false, 0xC6, X1, a, Rm::R(b), 0x88);
                self.a.vexi(0, 1, false, 0xC6, X2, a, Rm::R(b), 0xDD);
            }
            _ => {
                let b8 = e / 8;
                let split = shuffle(|k| Some(k % 8 / b8 * b8 * 2 + k % b8 + if k >= 8 { b8 } else { 0 }));
                self.pshufb(X1, a, split);
                self.pshufb(X3, b, split);
                self.high_halves(X2, X1, X3);
                self.low_halves(X1, X1, X3);
            }
        }
    }

    /// Zet `s` in het ARM-register en wist alles boven `width` bits.
    pub(super) fn done(&mut self, rd: u32, d: u8, width: u32, s: u8) {
        match width {
            128 => self.a.vmov(d, Rm::R(s)),
            64 => self.a.vmovq(d, Rm::R(s)),
            _ => self.a.vexi(1, 3, false, 0x21, d, s, Rm::R(s), 0x0E), // INSERTPS die lanes 1-3 wist
        }
        self.vwrote_width(rd, width);
    }
    /// Als `done`, voor een x86-bewerking die de bovenste bits van ARM-register `from` overneemt.
    fn done_scalar(&mut self, rd: u32, d: u8, e: u32, s: u8, from: u32) {
        let width = if self.clean[from as usize] as u32 <= e { 128 } else { e };
        self.done(rd, d, width, s);
        self.vwrote_width(rd, e);
    }
    /// Voor de smalle vormen: onderste helft nieuw, of bovenste helft nieuw met de oude onderste.
    fn done_narrow(&mut self, rd: u32, d: u8, upper: bool, s: u8) {
        if upper {
            self.low_halves(d, d, s);
            self.vwrote(rd);
        } else {
            self.done(rd, d, 64, s);
        }
    }

    fn fp(&mut self, f: Form, op: Fp, d: u8, a: u8, b: Rm) {
        let op = [0x58, 0x5C, 0x59, 0x5E, 0x5D, 0x5F][op as usize];
        self.a.vex(f.pp(), 1, false, op, d, a, b);
    }
    /// d = d + a*b, met `minus_product` en `minus_sum` voor de tekens; één afronding.
    fn fp_fma(&mut self, f: Form, minus_product: bool, minus_sum: bool, d: u8, a: u8, b: Rm) {
        let op = match (minus_product, minus_sum) {
            (false, false) => 0xB8,
            (false, true) => 0xBA,
            (true, false) => 0xBC,
            (true, true) => 0xBE,
        };
        self.a.vex(1, 2, f.e == 64, op + f.scalar as u8, d, a, b);
    }
    fn fp_compare(&mut self, f: Form, d: u8, a: u8, b: u8, how: u8) {
        self.a.vexi(f.pp(), 1, false, 0xC2, d, a, Rm::R(b), how);
    }
    fn ucomis(&mut self, e: u32, a: u8, b: Rm) {
        self.a.clobbered = true;
        self.a.vex((e == 64) as u8, 1, false, 0x2E, a, 0, b);
    }
    /// Naar de interpreter als a of b ergens een niet-getal heeft. Gebruikt X3 en RDX.
    fn cold_if_nan(&mut self, cold: usize, f: Form, a: u8, b: u8) {
        if f.scalar {
            self.ucomis(f.e, a, Rm::R(b));
            return self.cold_if(cold, P);
        }
        self.fp_compare(f, X3, a, b, 3);
        self.cold_if_any(cold, f, X3);
    }
    /// Naar de interpreter als ergens de hoogste bit staat.
    fn cold_if_any(&mut self, cold: usize, f: Form, x: u8) {
        self.a.vex((f.e == 64) as u8, 1, false, 0x50, RDX, 0, Rm::R(x));
        self.a.test_imm(false, RDX, (1 << (f.width / f.e)) - 1);
        self.cold_if(cold, NE);
    }
    /// FMIN en FMAX: x86 kiest bij gelijke waarden de tweede, ARM kijkt naar het teken van nul.
    fn fp_min_max(&mut self, f: Form, max: bool, d: u8, a: u8, b: u8, spare: u8) {
        let op = if max { Fp::Max } else { Fp::Min };
        self.fp(f, op, spare, b, Rm::R(a));
        self.fp(f, op, d, a, Rm::R(b));
        if max { self.and(d, d, Rm::R(spare)) } else { self.or(d, d, Rm::R(spare)) }
    }
    fn fp_round(&mut self, f: Form, d: u8, s: u8, mode: u8) {
        let op = 8 + (f.e == 64) as u8 + 2 * f.scalar as u8;
        // Voor een vector moet vvvv leeg (nul) blijven.
        self.a.vexi(1, 3, false, op, d, if f.scalar { s } else { 0 }, Rm::R(s), mode | 8);
    }
    fn power(e: u32, n: i32) -> Rm {
        Rm::C(if e == 64 { splat(64, 2f64.powi(n).to_bits()) } else { splat(32, 2f32.powi(n).to_bits() as u64) })
    }

    /// Breuk naar geheel getal in RAX. Gebruikt X0 en RDX.
    #[allow(clippy::too_many_arguments)]
    fn float_to_int(&mut self, cold: usize, e: u32, mut s: u8, fbits: u32, mode: u8, size: u32, signed: bool) {
        let f = Form::scalar(e);
        if fbits != 0 {
            self.fp(f, Fp::Mul, X0, s, Self::power(e, fbits as i32));
            s = X0;
        }
        if mode != 3 {
            self.fp_round(f, X0, s, mode);
            s = X0;
        }
        self.a.vex(f.pp(), 1, size == 64 || !signed, 0x2C, RAX, 0, Rm::R(s));
        if signed {
            // Past het niet, dan geeft x86 het kleinste getal.
            self.a.alu_imm(Alu::Cmp, size == 64, Rm::R(RAX), 1);
            self.cold_if(cold, O);
        } else if size == 64 {
            self.a.test(true, RAX, RAX);
            self.cold_if(cold, S);
        } else {
            self.a.mov(true, RDX, Rm::R(RAX));
            self.a.shift(Shift::Shr, true, RDX, 32);
            self.cold_if(cold, NE);
        }
    }
    /// Geheel getal naar breuk in X0, met nullen erboven.
    fn int_to_float(&mut self, cold: usize, e: u32, mut s: Reg, fbits: u32, size: u32, signed: bool) {
        let f = Form::scalar(e);
        if !signed && size == 32 {
            self.a.mov(false, RAX, Rm::R(s));
            s = RAX;
        } else if !signed {
            self.a.test(true, s, s);
            self.cold_if(cold, S);
        }
        self.xor(X0, X0, Rm::R(X0));
        self.a.vex(f.pp(), 1, size == 64 || !signed, 0x2A, X0, X0, Rm::R(s));
        if fbits != 0 {
            self.fp(f, Fp::Mul, X0, X0, Self::power(e, -(fbits as i32)));
        }
    }

    // ---- losse getallen ----

    pub fn vector(&mut self, i: u32) -> bool {
        if bit(i, 28) && !bit(i, 30) {
            if bit(i, 29) {
                return false;
            }
            return if bit(i, 24) { self.fused(i) } else { self.scalar(i) };
        }
        !bit(i, 31) && self.lanes(i)
    }

    fn fused(&mut self, i: u32) -> bool {
        if bit(i, 31) || bit(i, 23) {
            return false;
        }
        let f = Form::scalar(if bit(i, 22) { 64 } else { 32 });
        let (rd, ra) = (bits(i, 4, 0), bits(i, 14, 10));
        let (n, m, c) = (self.vread(bits(i, 9, 5)), self.vread(bits(i, 20, 16)), self.vread(ra));
        let d = self.vwrite(rd);
        let cold = self.cold();
        let (o1, o0) = (bit(i, 21), bit(i, 15));
        self.a.vmov(X0, Rm::R(c));
        self.fp_fma(f, o1 != o0, o1, X0, n, Rm::R(m));
        self.cold_if_nan(cold, f, X0, X0);
        self.done_scalar(rd, d, f.e, X0, ra);
        true
    }

    fn scalar(&mut self, i: u32) -> bool {
        let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let size = if bit(i, 31) { 64 } else { 32 };
        let convert = !bit(i, 21) || bits(i, 15, 10) == 0;
        if convert && bit(i, 21) && i & 0xFFFE_0000 == 0x9EAE_0000 {
            if bit(i, 16) {
                let (s, d) = (self.read_or_zero(rn, RAX), self.vread(rd));
                self.a.vexi(1, 3, true, 0x22, d, d, Rm::R(s), 1);
                self.vwrote(rd);
            } else {
                let (s, d) = (self.vread(rn), self.write_or_drop(rd, RAX));
                self.a.vexi(1, 3, true, 0x16, s, 0, Rm::R(d), 1);
                self.wrote_or_drop(rd);
            }
            return true;
        }
        if bit(i, 23) {
            return false;
        }
        let e = if bit(i, 22) { 64 } else { 32 };
        let f = Form::scalar(e);
        if convert {
            let (fbits, mode, op) = match (bit(i, 21), bits(i, 20, 19), bits(i, 18, 16)) {
                (false, mode, op) => {
                    let fbits = 64 - bits(i, 15, 10);
                    if fbits > size || !matches!((mode, op), (0, 2 | 3) | (3, 0 | 1)) {
                        return false;
                    }
                    (fbits, mode, op)
                }
                (_, mode, op) if op < 2 || (mode == 0 && matches!(op, 2 | 3)) || (mode == 0 && op >= 6 && e == size) => (0, mode, op),
                _ => return false,
            };
            // Bij ARM is 1 naar boven en 2 naar beneden, bij x86 andersom.
            let mode = [0, 2, 1, 3][mode as usize];
            match op {
                0 | 1 => {
                    let (s, d) = (self.vread(rn), self.write_or_drop(rd, RAX));
                    let cold = self.cold();
                    self.float_to_int(cold, e, s, fbits, mode, size, op == 0);
                    self.a.mov(size == 64, d, Rm::R(RAX));
                    self.wrote_or_drop(rd);
                }
                2 | 3 => {
                    let (s, d) = (self.read_or_zero(rn, RAX), self.vwrite(rd));
                    let cold = self.cold();
                    self.int_to_float(cold, e, s, fbits, size, op == 2);
                    self.a.vmov(d, Rm::R(X0));
                    self.vwrote_width(rd, e);
                }
                6 => {
                    let (s, d) = (self.vread(rn), self.write_or_drop(rd, RAX));
                    self.a.vex(1, 1, e == 64, 0x7E, s, 0, Rm::R(d));
                    self.wrote_or_drop(rd);
                }
                _ => {
                    let (s, d) = (self.read_or_zero(rn, RAX), self.vwrite(rd));
                    self.a.vex(1, 1, e == 64, 0x6E, d, 0, Rm::R(s));
                    self.vwrote_width(rd, e);
                }
            }
            return true;
        }
        if size == 64 {
            return false;
        }
        match bits(i, 11, 10) {
            0 if bit(i, 12) => {
                if rn != 0 {
                    return false;
                }
                let d = self.vwrite(rd);
                match expand_fp(bits(i, 20, 13), e) {
                    0 => self.xor(d, d, Rm::R(d)),
                    v => self.a.vmov(d, Rm::C(v as u128)),
                }
                self.vwrote_width(rd, e);
            }
            0 if bit(i, 13) => {
                // FCMP
                if bits(i, 15, 14) != 0 || bits(i, 2, 0) != 0 {
                    return false;
                }
                let a = self.vread(rn);
                let b = if bit(i, 3) { None } else { Some(self.vread(rm)) };
                if self.compare_swapped() {
                    let b = b.unwrap_or_else(|| {
                        self.xor(X1, X1, Rm::R(X1));
                        X1
                    });
                    self.ucomis(e, b, Rm::R(a));
                    self.set_flags(Kind::FloatSwapped);
                } else {
                    self.ucomis(e, a, b.map_or(Rm::C(0), Rm::R));
                    self.set_flags(Kind::Float);
                }
            }
            0 if bit(i, 14) => return self.one_source(i, f, rd, rn),
            0 => return false,
            1 => {
                // FCCMP
                let cond = bits(i, 15, 12);
                if cond >> 1 == 7 {
                    return false;
                }
                let (a, b) = (self.vread(rn), self.vread(rm));
                let cc = self.condition(cond);
                let no = self.a.jcc(cc.not());
                self.ucomis(e, a, Rm::R(b));
                self.set_all_flags(Kind::Float);
                self.or_flags(no, bits(i, 3, 0));
            }
            3 => {
                // FCSEL
                let cond = bits(i, 15, 12);
                if cond >> 1 == 7 {
                    return false;
                }
                let (a, b, d) = (self.vread(rn), self.vread(rm), self.vwrite(rd));
                let cc = self.condition(cond);
                let w = e == 64;
                self.a.vex(1, 1, w, 0x7E, a, 0, Rm::R(RAX));
                self.a.vex(1, 1, w, 0x7E, b, 0, Rm::R(RCX));
                self.a.cmov(cc.not(), w, RAX, RCX);
                self.a.vex(1, 1, w, 0x6E, d, 0, Rm::R(RAX));
                self.vwrote_width(rd, e);
            }
            _ => {
                let op = bits(i, 15, 12);
                if op > 8 {
                    return false;
                }
                let (a, b, d) = (self.vread(rn), self.vread(rm), self.vwrite(rd));
                let cold = self.cold();
                if matches!(op, 4..=7) {
                    self.cold_if_nan(cold, f, a, b);
                    self.fp_min_max(f, op & 1 == 0, X0, a, b, X1);
                    self.done(rd, d, e, X0);
                } else {
                    let op2 = [Fp::Mul, Fp::Div, Fp::Add, Fp::Sub, Fp::Mul][if op == 8 { 4 } else { op as usize }];
                    self.fp(f, op2, X0, a, Rm::R(b));
                    self.cold_if_nan(cold, f, X0, X0);
                    if op == 8 {
                        self.xor(X0, X0, Rm::C(1 << (e - 1)));
                    }
                    self.done_scalar(rd, d, e, X0, rn);
                }
            }
        }
        true
    }

    fn one_source(&mut self, i: u32, f: Form, rd: u32, rn: u32) -> bool {
        let (op, e) = (bits(i, 20, 15), f.e);
        if !matches!((op, e), (0..=3 | 8..=11 | 14 | 15, _) | (4, 64) | (5, 32)) {
            return false;
        }
        let (a, d) = (self.vread(rn), self.vwrite(rd));
        match op {
            0 => self.done_scalar(rd, d, e, a, rn),
            1 => {
                self.and(d, a, Rm::C(ones(e - 1) as u128));
                self.vwrote_width(rd, e);
            }
            2 => {
                self.xor(X0, a, Rm::C(1 << (e - 1)));
                self.done_scalar(rd, d, e, X0, rn);
            }
            3 => {
                let cold = self.cold();
                self.a.vex(f.pp(), 1, false, 0x51, X0, a, Rm::R(a));
                self.cold_if_nan(cold, f, X0, X0);
                self.done_scalar(rd, d, e, X0, rn);
            }
            4 | 5 => {
                let cold = self.cold();
                self.xor(X0, X0, Rm::R(X0));
                self.a.vex(f.pp(), 1, false, 0x5A, X0, X0, Rm::R(a));
                let to = Form::scalar(96 - e);
                self.cold_if_nan(cold, to, X0, X0);
                self.a.vmov(d, Rm::R(X0));
                self.vwrote_width(rd, to.e);
            }
            _ => {
                let cold = self.cold();
                self.fp_round(f, X0, a, [0, 2, 1, 3][if op < 12 { op as usize - 8 } else { 0 }]);
                self.cold_if_nan(cold, f, X0, X0);
                self.done_scalar(rd, d, e, X0, rn);
            }
        }
        true
    }

    // ---- vectoren ----

    fn lanes(&mut self, i: u32) -> bool {
        let (q, scalar) = (bit(i, 30), bit(i, 28));
        let width = if q { 128 } else { 64 };
        if bit(i, 24) {
            return match (bit(i, 10), bit(i, 23), bits(i, 22, 19)) {
                (false, ..) => self.by_element(i, scalar, width),
                (_, true, _) => false,
                (_, _, 0) => !scalar && self.constant_vector(i, width),
                _ => self.shift_vector(i, scalar, width),
            };
        }
        if bit(i, 21) {
            return match (bit(i, 10), bit(i, 11), bits(i, 20, 17)) {
                (true, ..) => self.three_same(i, scalar, width),
                (false, true, 0b0000) => self.two_misc(i, scalar, width),
                (false, true, 0b1000) => self.across(i, scalar, width),
                (false, false, _) => !scalar && self.three_different(i, q),
                _ => false,
            };
        }
        if bit(i, 10) {
            return !bit(i, 15) && bits(i, 23, 22) == 0 && self.copy(i, scalar);
        }
        !scalar && !bit(i, 15) && self.permute(i, width)
    }

    /// Form van een zwevendekommavector, of `None` als die niet bestaat.
    fn fp_form(i: u32, scalar: bool, width: u32) -> Option<Form> {
        let e = if bit(i, 22) { 64 } else { 32 };
        match scalar {
            true => Some(Form::scalar(e)),
            false => (e < width).then_some(Form { e, width, scalar }),
        }
    }

    fn constant_vector(&mut self, i: u32, width: u32) -> bool {
        let (Some(zeros), Some(ones)) = (modified_imm(i, 0), modified_imm(i, u128::MAX)) else { return false };
        let rd = bits(i, 4, 0);
        if zeros == ones {
            let d = self.vwrite(rd);
            if zeros == 0 { self.xor(d, d, Rm::R(d)) } else { self.a.vmov(d, Rm::C(zeros)) }
        } else {
            // Elke bit hangt alleen van zichzelf af.
            let d = self.vread(rd);
            self.and(d, d, Rm::C(ones));
            self.or(d, d, Rm::C(zeros));
        }
        self.vwrote_width(rd, width);
        true
    }

    fn permute(&mut self, i: u32, width: u32) -> bool {
        let (rd, rn, rm, size) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16), bits(i, 23, 22));
        if bit(i, 29) {
            let pos = bits(i, 14, 11);
            if size != 0 || pos * 8 >= width {
                return false;
            }
            let (a, b, d) = (self.vread(rn), self.vread(rm), self.vwrite(rd));
            if width == 128 {
                self.a.vexi(1, 3, false, 0x0F, X0, b, Rm::R(a), pos as u8);
            } else {
                self.low_halves(X0, a, b);
                self.a.vexi(1, 1, false, 0x73, 3, X0, Rm::R(X0), pos as u8);
            }
            self.done(rd, d, width, X0);
            return true;
        }
        if !bit(i, 11) {
            // TBL; TBX doet de interpreter
            if size != 0 || bit(i, 12) {
                return false;
            }
            let count = bits(i, 14, 13) + 1;
            let tables: Vec<u8> = (0..count).map(|k| self.vread((rn + k) % 32)).collect();
            let (index, d) = (self.vread(rm), self.vwrite(rd));
            for (k, t) in tables.into_iter().enumerate() {
                let mut at = index;
                if k > 0 {
                    self.sub(8, X1, index, Rm::C(splat(8, k as u64 * 16)));
                    at = X1;
                }
                // Alles vanaf 16 krijgt de hoogste bit, en dat geeft nul.
                self.p(0xDC, X1, at, Rm::C(splat(8, 0x70)));
                let to = if k == 0 { X0 } else { X1 };
                self.pshufb(to, t, Rm::R(X1));
                if k > 0 {
                    self.or(X0, X0, Rm::R(X1));
                }
            }
            self.done(rd, d, width, X0);
            return true;
        }
        let (e, kind, second) = (8 << size, bits(i, 13, 12), bit(i, 14));
        if (e == 64 && width == 64) || kind == 0 {
            return false;
        }
        let (a, b, d) = (self.vread(rn), self.vread(rm), self.vwrite(rd));
        match kind {
            1 => {
                self.pairs(e, width, a, b);
                self.done(rd, d, width, if second { X2 } else { X1 });
                return true;
            }
            2 if e < 64 => {
                let low = splat(2 * e, ones(e));
                if second {
                    self.shift_lanes(2, 2 * e, X0, a, e);
                    self.and(X1, b, Rm::C(!low));
                } else {
                    self.and(X0, a, Rm::C(low));
                    self.shift_lanes(6, 2 * e, X1, b, e);
                }
                self.or(X0, X0, Rm::R(X1));
            }
            _ => {
                let op = [0x60, 0x61, 0x62, 0x6C][size as usize];
                let high = second && width == 128;
                self.p(if !high { op } else if e == 64 { 0x6D } else { op + 8 }, X0, a, Rm::R(b));
                if second && !high {
                    self.a.vexi(1, 1, false, 0x73, 3, X0, Rm::R(X0), 8);
                }
            }
        }
        self.done(rd, d, width, X0);
        true
    }

    fn copy(&mut self, i: u32, scalar: bool) -> bool {
        let (q, op, imm5, imm4) = (bit(i, 30), bit(i, 29), bits(i, 20, 16), bits(i, 14, 11));
        let (rd, rn, scale) = (bits(i, 4, 0), bits(i, 9, 5), imm5.trailing_zeros());
        if scale > 3 {
            return false;
        }
        let (e, lane) = (8u32 << scale, imm5 >> (scale + 1));
        let width = if q { 128 } else { 64 };
        if scalar {
            if op || imm4 != 0 {
                return false;
            }
            let (s, d) = (self.vread(rn), self.vwrite(rd));
            self.pshufb(d, s, shuffle(|k| (k < e / 8).then(|| lane * e / 8 + k)));
            self.vwrote_width(rd, e.max(32));
            return true;
        }
        if op {
            if !q {
                return false;
            }
            let (s, d) = (self.vread(rn), self.vread(rd));
            let from = imm4 >> scale;
            if e == 32 {
                self.a.vexi(1, 3, false, 0x21, d, d, Rm::R(s), (from << 6 | lane << 4) as u8);
            } else {
                self.take(e, RAX, s, from);
                self.insert(e, d, RAX, lane);
            }
            self.vwrote(rd);
            return true;
        }
        match imm4 {
            0 | 1 if e < width => {
                let (from, index) = if imm4 == 0 {
                    (self.vread(rn), lane)
                } else {
                    let s = self.read_or_zero(rn, RAX);
                    self.a.vex(1, 1, e == 64, 0x6E, X1, 0, Rm::R(s));
                    (X1, 0)
                };
                let d = self.vwrite(rd);
                self.repeat(e, X0, from, index);
                self.done(rd, d, width, X0);
            }
            3 if q => {
                let (s, d) = (self.read_or_zero(rn, RAX), self.vread(rd));
                self.insert(e, d, s, lane);
                self.vwrote(rd);
            }
            5 if e < width / 2 => {
                let (s, d) = (self.vread(rn), self.write_or_drop(rd, RAX));
                self.take(e, RAX, s, lane);
                self.a.sign_extend(q, e / 8, d, Rm::R(RAX));
                self.wrote_or_drop(rd);
            }
            7 if q == (e == 64) => {
                let (s, d) = (self.vread(rn), self.write_or_drop(rd, RAX));
                self.take(e, d, s, lane);
                self.wrote_or_drop(rd);
            }
            _ => return false,
        }
        true
    }
    /// Element naar een gewoon register, met nullen erboven.
    pub(super) fn take(&mut self, e: u32, d: Reg, s: u8, lane: u32) {
        if lane == 0 && e >= 32 {
            return self.a.vex(1, 1, e == 64, 0x7E, s, 0, Rm::R(d));
        }
        self.a.vexi(1, 3, e == 64, [0x14, 0x15, 0x16, 0x16][e.trailing_zeros() as usize - 3], s, 0, Rm::R(d), lane as u8);
    }
    pub(super) fn insert(&mut self, e: u32, d: u8, s: Reg, lane: u32) {
        let (map, op) = [(3, 0x20), (1, 0xC4), (3, 0x22), (3, 0x22)][e.trailing_zeros() as usize - 3];
        self.a.vexi(1, map, e == 64, op, d, d, Rm::R(s), lane as u8);
    }

    fn shift_vector(&mut self, i: u32, scalar: bool, width: u32) -> bool {
        let (u, immhb, op) = (bit(i, 29), bits(i, 22, 16), bits(i, 15, 11));
        let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        let e = 8u32 << (31 - (immhb >> 3).leading_zeros());
        let (right, left) = (2 * e - immhb, immhb - e);
        match op {
            0b10000 | 0b10001 if !u && !scalar && e < 64 => {
                let upper = width == 128;
                let (mut a, d) = (self.vread(rn), if upper { self.vread(rd) } else { self.vwrite(rd) });
                if op & 1 != 0 {
                    self.add(2 * e, X0, a, Rm::C(splat(2 * e, 1 << (right - 1))));
                    a = X0;
                }
                self.shift_lanes(2, 2 * e, X0, a, right);
                self.narrow(e, false, X0, X0);
                self.done_narrow(rd, d, upper, X0);
                return true;
            }
            0b10100 if !scalar && e < 64 => {
                let (a, d) = (self.vread(rn), self.vwrite(rd));
                self.widen(e, u, width == 128, d, a);
                if left > 0 {
                    self.shift_lanes(6, 2 * e, d, d, left);
                }
                self.vwrote(rd);
                return true;
            }
            _ => {}
        }
        if matches!(op, 0b11100 | 0b11111) && e >= 32 {
            if e == 64 && !scalar {
                return false;
            }
            return self.fixed_vector(i, Form { e, width: if scalar { e } else { width }, scalar }, right, op == 0b11111);
        }
        if if scalar { e != 64 } else { e > width / 2 } {
            return false;
        }
        let keep = matches!((op, u), (0b00010 | 0b00110, _) | (0b01010 | 0b01000, true));
        if !keep && !matches!((op, u), (0b00000 | 0b00100, _) | (0b01010, false)) {
            return false;
        }
        let width = if scalar { 64 } else { width };
        let (a, d) = (self.vread(rn), if keep { self.vread(rd) } else { self.vwrite(rd) });
        match op {
            0b01010 => {
                self.shl(e, X0, a, left);
                if u {
                    self.and(X1, d, Rm::C(splat(e, ones(left))));
                    self.or(X0, X0, Rm::R(X1));
                }
            }
            0b01000 => {
                self.shr(e, true, X0, a, right);
                self.and(X1, d, Rm::C(splat(e, if right == e { u64::MAX } else { !(ones(e) >> right) })));
                self.or(X0, X0, Rm::R(X1));
            }
            _ => {
                self.shr(e, u, X0, a, right);
                if op & 0b00100 != 0 {
                    // Afronden: de laatste bit die eraf valt erbij.
                    if right > 1 { self.shr(e, true, X1, a, right - 1) } else { self.a.vmov(X1, Rm::R(a)) }
                    self.and(X1, X1, Rm::C(splat(e, 1)));
                    self.add(e, X0, X0, Rm::R(X1));
                }
                if op & 0b00010 != 0 {
                    self.add(e, X0, X0, Rm::R(d));
                }
            }
        }
        self.done(rd, d, width, X0);
        true
    }

    /// Omzetten tussen gehele getallen en breuken, met `fbits` bits achter de komma.
    fn fixed_vector(&mut self, i: u32, f: Form, fbits: u32, to_int: bool) -> bool {
        self.convert_vector(i, f, fbits, if to_int { Some(3) } else { None })
    }

    fn convert_vector(&mut self, i: u32, f: Form, fbits: u32, to_int: Option<u8>) -> bool {
        let (rd, rn, signed) = (bits(i, 4, 0), bits(i, 9, 5), !bit(i, 29));
        if f.e == 64 && !f.scalar {
            return false;
        }
        let (mut a, d) = (self.vread(rn), self.vwrite(rd));
        let cold = self.cold();
        let w = f.e == 64;
        match (f.scalar, to_int) {
            (true, Some(mode)) => {
                self.float_to_int(cold, f.e, a, fbits, mode, f.e, signed);
                self.a.vex(1, 1, w, 0x6E, d, 0, Rm::R(RAX));
                self.vwrote_width(rd, f.e);
            }
            (true, None) => {
                self.a.vex(1, 1, w, 0x7E, a, 0, Rm::R(RAX));
                self.int_to_float(cold, f.e, RAX, fbits, f.e, signed);
                self.a.vmov(d, Rm::R(X0));
                self.vwrote_width(rd, f.e);
            }
            (_, Some(mode)) => {
                if fbits != 0 {
                    self.fp(f, Fp::Mul, X0, a, Self::power(f.e, fbits as i32));
                    a = X0;
                }
                if mode != 3 {
                    self.fp_round(f, X0, a, mode);
                    a = X0;
                }
                self.a.vex(2, 1, false, 0x5B, X0, 0, Rm::R(a));
                if signed {
                    self.equal(32, X1, X0, Rm::C(splat(32, 1 << 31)));
                    self.cold_if_any(cold, f, X1);
                } else {
                    self.cold_if_any(cold, f, X0);
                }
                self.done(rd, d, f.width, X0);
            }
            (_, None) => {
                if !signed {
                    self.cold_if_any(cold, f, a);
                }
                self.a.vex(0, 1, false, 0x5B, X0, 0, Rm::R(a));
                if fbits != 0 {
                    self.fp(f, Fp::Mul, X0, X0, Self::power(f.e, -(fbits as i32)));
                }
                self.done(rd, d, f.width, X0);
            }
        }
        true
    }

    fn three_same(&mut self, i: u32, scalar: bool, width: u32) -> bool {
        let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 15, 11));
        let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        if op == 0b00011 {
            if scalar {
                return false;
            }
            let (a, b) = (self.vread(rn), self.vread(rm));
            let d = if u && size != 0 { self.vread(rd) } else { self.vwrite(rd) };
            match (u, size) {
                (false, 0) => self.and(X0, a, Rm::R(b)),
                (false, 1) => self.p(0xDF, X0, b, Rm::R(a)),
                (false, 2) if a == b => self.a.vmov(X0, Rm::R(a)),
                (false, 2) => self.or(X0, a, Rm::R(b)),
                (false, _) => {
                    self.invert(X0, b);
                    self.or(X0, X0, Rm::R(a));
                }
                (true, 0) => self.xor(X0, a, Rm::R(b)),
                (true, 1) => {
                    self.xor(X0, a, Rm::R(b));
                    self.and(X0, X0, Rm::R(d));
                    self.xor(X0, X0, Rm::R(b));
                }
                _ => {
                    self.xor(X0, a, Rm::R(d));
                    if size == 2 { self.and(X0, X0, Rm::R(b)) } else { self.p(0xDF, X0, b, Rm::R(X0)) }
                    self.xor(X0, X0, Rm::R(d));
                }
            }
            self.done(rd, d, width, X0);
            return true;
        }
        if op >= 0b11000 {
            let Some(f) = Self::fp_form(i, scalar, width) else { return false };
            return self.fp_three_same(f, u, bit(i, 23), op & 7, rd, rn, rm);
        }
        let e = 8 << size;
        let pairwise = matches!(op, 20 | 21 | 23);
        if e == 64 && ((width == 64 && !scalar) || !matches!(op, 6 | 7 | 16 | 17 | 23)) || (scalar && (e != 64 || op == 23)) {
            return false;
        }
        let known = match op {
            0 | 4 | 8 => false,
            1 | 5 => e <= 16,
            2 => u && e <= 16,
            6 | 7 | 12..=17 | 20 | 21 => true,
            18 => e > 8,
            19 => !u && e > 8,
            23 => !u,
            _ => false,
        };
        if !known {
            return false;
        }
        let width = if scalar { 64 } else { width };
        let (mut a, mut b) = (self.vread(rn), self.vread(rm));
        let d = if matches!(op, 15 | 18) { self.vread(rd) } else { self.vwrite(rd) };
        if pairwise {
            self.pairs(e, width, a, b);
            (a, b) = (X1, X2);
        }
        match op {
            1 => self.p([0xEC, 0xDC][u as usize] + size as u8, X0, a, Rm::R(b)),
            5 => self.p([0xE8, 0xD8][u as usize] + size as u8, X0, a, Rm::R(b)),
            2 => self.p([0xE0, 0xE3][size as usize], X0, a, Rm::R(b)),
            6 | 7 => {
                if u {
                    let sign = Rm::C(splat(e, 1 << (e - 1)));
                    self.xor(X1, a, sign);
                    self.xor(X2, b, sign);
                    (a, b) = (X1, X2);
                }
                if op == 6 {
                    self.greater(e, X0, a, Rm::R(b));
                } else {
                    self.greater(e, X0, b, Rm::R(a));
                    self.invert(X0, X0);
                }
            }
            12 | 20 => _ = self.max(e, u, X0, a, Rm::R(b)),
            13 | 21 => _ = self.min(e, u, X0, a, Rm::R(b)),
            14 | 15 => {
                self.max(e, u, X0, a, Rm::R(b));
                self.min(e, u, X1, a, Rm::R(b));
                self.sub(e, X0, X0, Rm::R(X1));
                if op == 15 {
                    self.add(e, X0, X0, Rm::R(d));
                }
            }
            16 if u => self.sub(e, X0, a, Rm::R(b)),
            16 | 23 => self.add(e, X0, a, Rm::R(b)),
            17 if u => self.equal(e, X0, a, Rm::R(b)),
            17 => {
                self.and(X0, a, Rm::R(b));
                self.xor(X1, X1, Rm::R(X1));
                self.equal(e, X0, X0, Rm::R(X1));
                self.invert(X0, X0);
            }
            _ => {
                self.mul(e, X0, a, Rm::R(b));
                match (op, u) {
                    (18, false) => self.add(e, X0, X0, Rm::R(d)),
                    (18, true) => self.sub(e, X0, d, Rm::R(X0)),
                    _ => {}
                }
            }
        }
        self.done(rd, d, width, X0);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn fp_three_same(&mut self, f: Form, u: bool, hi: bool, op: u32, rd: u32, rn: u32, rm: u32) -> bool {
        let e = f.e;
        let exists = matches!(
            (op, hi, u),
            (0 | 2 | 6, ..) | (3 | 4, false, _) | (4 | 5, true, true) | (5 | 7, false, true) | (1 | 7, _, false)
        );
        if !exists || (f.scalar && !matches!((u, hi, op), (_, _, 4) | (true, _, 5) | (true, true, 2) | (false, _, 3 | 7))) {
            return false;
        }
        let pairwise = u && matches!((op, hi), (0, _) | (2, false) | (6, _));
        let (mut a, mut b) = (self.vread(rn), self.vread(rm));
        let d = if op == 1 { self.vread(rd) } else { self.vwrite(rd) };
        if matches!(op, 4 | 5) {
            // Vergelijken: een niet-getal geeft gewoon "nee".
            if op == 5 {
                let keep = Rm::C(splat(e, ones(e - 1)));
                self.and(X1, a, keep);
                self.and(X2, b, keep);
                (a, b) = (X1, X2);
            }
            self.fp_compare(f, X0, a, b, if !u { 0 } else if hi { 0x1E } else { 0x1D });
            self.done(rd, d, f.width, X0);
            return true;
        }
        let cold = self.cold();
        if pairwise {
            self.pairs(e, f.width, a, b);
            (a, b) = (X1, X2);
        }
        if matches!(op, 0 | 6) {
            self.cold_if_nan(cold, f, a, b);
            self.fp_min_max(f, !hi, X0, a, b, X3);
            self.done(rd, d, f.width, X0);
            return true;
        }
        match (op, hi, u) {
            (1, ..) => {
                self.a.vmov(X0, Rm::R(d));
                self.fp_fma(f, hi, false, X0, a, Rm::R(b));
            }
            (2, false, _) => self.fp(f, Fp::Add, X0, a, Rm::R(b)),
            (2, ..) => self.fp(f, Fp::Sub, X0, a, Rm::R(b)),
            (3, ..) => self.fp(f, Fp::Mul, X0, a, Rm::R(b)),
            (7, _, true) => self.fp(f, Fp::Div, X0, a, Rm::R(b)),
            _ => {
                // FRECPS en FRSQRTS
                let start = if hi { 3.0 } else { 2.0 };
                self.a.vmov(X0, Rm::C(splat(e, if e == 64 { f64::to_bits(start) } else { f32::to_bits(start as f32) as u64 })));
                self.fp_fma(f, true, false, X0, a, Rm::R(b));
                if hi {
                    // Oneindig kan nog binnen bereik vallen als er eerst was gehalveerd.
                    self.fp(f, Fp::Sub, X1, X0, Rm::R(X0));
                    self.cold_if_nan(cold, f, X1, X1);
                    self.fp(f, Fp::Mul, X0, X0, Self::power(e, -1));
                }
            }
        }
        self.cold_if_nan(cold, f, X0, X0);
        if (op, hi, u) == (2, true, true) {
            self.and(X0, X0, Rm::C(splat(e, ones(e - 1))));
        }
        self.done(rd, d, f.width, X0);
        true
    }

    fn by_element(&mut self, i: u32, scalar: bool, width: u32) -> bool {
        let (q, u, size, op) = (bit(i, 30), bit(i, 29), bits(i, 23, 22), bits(i, 15, 12));
        let (h, l, m) = (bits(i, 11, 11), bits(i, 21, 21), bits(i, 20, 20));
        let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        if matches!(op, 1 | 5 | 9) {
            if (u && op != 9) || size < 2 || (size == 3 && l == 1) {
                return false;
            }
            let Some(f) = Self::fp_form(i, scalar, width) else { return false };
            let (a, y) = (self.vread(rn), self.vread(bits(i, 20, 16)));
            let d = if op == 9 { self.vwrite(rd) } else { self.vread(rd) };
            let cold = self.cold();
            self.repeat(f.e, X1, y, if size == 2 { h << 1 | l } else { h });
            if op == 9 {
                self.fp(f, Fp::Mul, X0, a, Rm::R(X1));
            } else {
                self.a.vmov(X0, Rm::R(d));
                self.fp_fma(f, op == 5, false, X0, a, Rm::R(X1));
            }
            self.cold_if_nan(cold, f, X0, X0);
            self.done(rd, d, f.width, X0);
            return true;
        }
        let (e, index, rm) = match size {
            1 => (16, h << 2 | l << 1 | m, bits(i, 19, 16)),
            2 => (32, h << 1 | l, bits(i, 20, 16)),
            _ => return false,
        };
        let long = matches!(op, 2 | 6 | 10);
        if scalar || !(long || matches!((op, u), (8, false) | (0 | 4, true))) {
            return false;
        }
        let (a, y) = (self.vread(rn), self.vread(rm));
        let d = if matches!(op, 8 | 10) { self.vwrite(rd) } else { self.vread(rd) };
        self.repeat(e, X1, y, index);
        let mut lane = e;
        if long {
            self.widen(e, u, q, X0, a);
            self.widen(e, u, false, X1, X1);
            self.long_mul(e, u, X0, X0, X1);
            lane = 2 * e;
        } else {
            self.mul(e, X0, a, Rm::R(X1));
        }
        match op {
            8 | 10 => {}
            0 | 2 => self.add(lane, X0, X0, Rm::R(d)),
            _ => self.sub(lane, X0, d, Rm::R(X0)),
        }
        self.done(rd, d, if long { 128 } else { width }, X0);
        true
    }
    /// Vermenigvuldigt al verbrede elementen.
    fn long_mul(&mut self, e: u32, unsigned: bool, d: u8, a: u8, b: u8) {
        match (e, unsigned) {
            (32, true) => self.p(0xF4, d, a, Rm::R(b)),
            (32, false) => self.p38(0x28, d, a, Rm::R(b)),
            _ => _ = self.mul(2 * e, d, a, Rm::R(b)),
        }
    }

    fn three_different(&mut self, i: u32, q: bool) -> bool {
        let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 15, 12));
        let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let e = 8 << size;
        if size == 3 || !matches!(op, 0..=8 | 10 | 12) || (matches!(op, 5 | 7) && e == 32) {
            return false;
        }
        let (mut a, b) = (self.vread(rn), self.vread(rm));
        if op == 4 || op == 6 {
            let d = if q { self.vread(rd) } else { self.vwrite(rd) };
            if op == 4 { self.add(2 * e, X0, a, Rm::R(b)) } else { self.sub(2 * e, X0, a, Rm::R(b)) }
            if u {
                self.add(2 * e, X0, X0, Rm::C(splat(2 * e, 1 << (e - 1))));
            }
            self.narrow(e, true, X0, X0);
            self.done_narrow(rd, d, q, X0);
            return true;
        }
        let d = if matches!(op, 5 | 8 | 10) { self.vread(rd) } else { self.vwrite(rd) };
        if op != 1 && op != 3 {
            self.widen(e, u, q, X0, a);
            a = X0;
        }
        self.widen(e, u, q, X1, b);
        match op {
            0 | 1 => self.add(2 * e, X0, a, Rm::R(X1)),
            2 | 3 => self.sub(2 * e, X0, a, Rm::R(X1)),
            5 | 7 => {
                self.sub(2 * e, X0, a, Rm::R(X1));
                self.p38(if e == 8 { 0x1D } else { 0x1E }, X0, 0, Rm::R(X0));
            }
            _ => self.long_mul(e, u, X0, X0, X1),
        }
        match op {
            5 | 8 => self.add(2 * e, X0, X0, Rm::R(d)),
            10 => self.sub(2 * e, X0, d, Rm::R(X0)),
            _ => {}
        }
        self.done(rd, d, 128, X0);
        true
    }

    fn across(&mut self, i: u32, scalar: bool, width: u32) -> bool {
        let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 16, 12));
        let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        if scalar {
            if !u {
                if op != 0b11011 || size != 3 {
                    return false;
                }
                let (a, d) = (self.vread(rn), self.vwrite(rd));
                self.high_halves(X0, a, a);
                self.add(64, X0, X0, Rm::R(a));
                self.done(rd, d, 64, X0);
                return true;
            }
            let (f, hi) = (Form::scalar(32 << (size & 1)), size & 2 != 0);
            if !matches!((op, hi), (0b01101, false) | (0b01100 | 0b01111, _)) {
                return false;
            }
            let (a, d) = (self.vread(rn), self.vwrite(rd));
            let cold = self.cold();
            self.pshufd(X2, a, if f.e == 64 { 0xEE } else { 0x55 });
            if op == 0b01101 {
                self.fp(f, Fp::Add, X0, a, Rm::R(X2));
                self.cold_if_nan(cold, f, X0, X0);
            } else {
                self.cold_if_nan(cold, f, a, X2);
                self.fp_min_max(f, !hi, X0, a, X2, X1);
            }
            self.done(rd, d, f.e, X0);
            return true;
        }
        let e = 8 << size;
        if e == 64 || (e == 32 && width == 64) {
            return false;
        }
        let sum = match (op, u) {
            (0b11011, false) => true,
            (0b00011, true) if e == 8 => true,
            (0b01010 | 0b11010, _) => false,
            _ => return false,
        };
        let (a, d) = (self.vread(rn), self.vwrite(rd));
        // Een smalle vector telt dubbel; dat maakt voor het grootste en kleinste niet uit.
        if width == 64 { self.a.vmovq(X0, Rm::R(a)) } else { self.a.vmov(X0, Rm::R(a)) }
        if sum && e == 8 {
            self.xor(X1, X1, Rm::R(X1));
            self.p(0xF6, X0, X0, Rm::R(X1));
            self.high_halves(X1, X0, X0);
            self.add(64, X0, X0, Rm::R(X1));
            let bytes = if op == 0b11011 { 1 } else { 2 };
            self.and(X0, X0, Rm::C(ones(bytes * 8) as u128));
            self.a.vmov(d, Rm::R(X0));
            self.vwrote_width(rd, 32);
            return true;
        }
        if width == 64 && !sum {
            self.low_halves(X0, X0, X0);
        }
        for step in [64, 32, 16, 8] {
            if step < e {
                break;
            }
            match step {
                64 => self.pshufd(X1, X0, 0x4E),
                32 => self.pshufd(X1, X0, 0xB1),
                _ => self.shift_lanes(2, 2 * step, X1, X0, step),
            }
            match (sum, op) {
                (true, _) => self.add(e, X0, X0, Rm::R(X1)),
                (_, 0b01010) => _ = self.max(e, u, X0, X0, Rm::R(X1)),
                _ => _ = self.min(e, u, X0, X0, Rm::R(X1)),
            }
        }
        self.and(X0, X0, Rm::C(ones(e) as u128));
        self.a.vmov(d, Rm::R(X0));
        self.vwrote_width(rd, 32);
        true
    }

    fn two_misc(&mut self, i: u32, scalar: bool, width: u32) -> bool {
        let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 16, 12));
        let (rd, rn, q) = (bits(i, 4, 0), bits(i, 9, 5), width == 128);
        if op >= 0b11000 || (0b01100..=0b01111).contains(&op) {
            let Some(f) = Self::fp_form(i, scalar, width) else { return false };
            return self.fp_two_misc(i, f, u, bit(i, 23), op, rd, rn);
        }
        if op == 0b10110 || op == 0b10111 {
            if u || size != 1 || scalar {
                return false;
            }
            let (mut a, d) = (self.vread(rn), if q && op == 0b10110 { self.vread(rd) } else { self.vwrite(rd) });
            let cold = self.cold();
            if op == 0b10110 {
                self.a.vex(1, 1, false, 0x5A, X0, 0, Rm::R(a));
                self.cold_if_nan(cold, Form { e: 32, width: 64, scalar }, X0, X0);
                self.done_narrow(rd, d, q, X0);
            } else {
                if q {
                    self.high_halves(X0, a, a);
                    a = X0;
                }
                self.a.vex(0, 1, false, 0x5A, X0, 0, Rm::R(a));
                self.cold_if_nan(cold, Form { e: 64, width: 128, scalar }, X0, X0);
                self.done(rd, d, 128, X0);
            }
            return true;
        }
        let e = 8 << size;
        match op {
            0b10010 | 0b10100 => {
                if scalar || size == 3 || (size == 2 && (op, u) != (0b10010, false)) {
                    return false;
                }
                let (a, d) = (self.vread(rn), if q { self.vread(rd) } else { self.vwrite(rd) });
                match (op, u) {
                    (0b10010, false) => self.narrow(e, false, X0, a),
                    (0b10100, false) => self.p([0x63, 0x6B][size as usize], X0, a, Rm::R(a)),
                    _ => {
                        let mut from = a;
                        if op == 0b10100 {
                            self.min(2 * e, true, X0, a, Rm::C(splat(2 * e, ones(e))));
                            from = X0;
                        }
                        self.a.vex(1, [1, 2][size as usize], false, [0x67, 0x2B][size as usize], X0, from, Rm::R(from));
                    }
                }
                self.done_narrow(rd, d, q, X0);
                return true;
            }
            0b10011 if u && size < 3 && !scalar => {
                let (a, d) = (self.vread(rn), self.vwrite(rd));
                self.widen(e, true, q, d, a);
                self.shift_lanes(6, 2 * e, d, d, e);
                self.vwrote(rd);
                return true;
            }
            0b00010 | 0b00110 if size < 3 && !scalar => {
                let (a, d) = (self.vread(rn), if op == 6 { self.vread(rd) } else { self.vwrite(rd) });
                self.shift_lanes(6, 2 * e, X1, a, e);
                self.shr(2 * e, u, X1, X1, e);
                self.shr(2 * e, u, X0, a, e);
                self.add(2 * e, X0, X0, Rm::R(X1));
                if op == 6 {
                    self.add(2 * e, X0, X0, Rm::R(d));
                }
                self.done(rd, d, width, X0);
                return true;
            }
            0b00000 | 0b00001 if !scalar => {
                let group = match (op, u) {
                    (0, false) => 64,
                    (0, true) => 32,
                    (1, false) => 16,
                    _ => return false,
                };
                if e >= group {
                    return false;
                }
                let (a, d) = (self.vread(rn), self.vwrite(rd));
                let flip = group / 8 - e / 8;
                self.pshufb(X0, a, shuffle(|k| Some(k ^ flip)));
                self.done(rd, d, width, X0);
                return true;
            }
            0b00101 if !scalar => {
                if !matches!((u, size), (false, 0) | (true, 0 | 1)) {
                    return false;
                }
                let (a, d) = (self.vread(rn), self.vwrite(rd));
                if u && size == 0 {
                    self.invert(X0, a);
                } else {
                    // Per halve byte opzoeken
                    let low = Rm::C(splat(8, 0x0F));
                    self.and(X1, a, low);
                    self.shift_lanes(2, 16, X2, a, 4);
                    self.and(X2, X2, low);
                    let table = |f: &dyn Fn(u32) -> u32| Rm::C((0..16).fold(0, |out, k| out | (f(k) as u128) << (k * 8)));
                    let (one, two) = if u {
                        (table(&|k| k.reverse_bits() >> 24), table(&|k| k.reverse_bits() >> 28))
                    } else {
                        (table(&u32::count_ones), table(&u32::count_ones))
                    };
                    self.a.vmov(X0, one);
                    self.pshufb(X0, X0, Rm::R(X1));
                    self.a.vmov(X3, two);
                    self.pshufb(X3, X3, Rm::R(X2));
                    self.add(8, X0, X0, Rm::R(X3));
                }
                self.done(rd, d, width, X0);
                return true;
            }
            _ => {}
        }
        if if scalar { e != 64 } else { e == 64 && width == 64 } || !matches!((op, u), (0b01000 | 0b01001 | 0b01011, _) | (0b01010, false)) {
            return false;
        }
        if op == 0b01011 && !u && e == 64 {
            return false;
        }
        let width = if scalar { 64 } else { width };
        let (a, d) = (self.vread(rn), self.vwrite(rd));
        self.xor(X1, X1, Rm::R(X1));
        match (op, u) {
            (0b01000, false) => self.greater(e, X0, a, Rm::R(X1)),
            (0b01000, true) => {
                self.greater(e, X0, X1, Rm::R(a));
                self.invert(X0, X0);
            }
            (0b01001, false) => self.equal(e, X0, a, Rm::R(X1)),
            (0b01001, true) => {
                self.greater(e, X0, a, Rm::R(X1));
                self.invert(X0, X0);
            }
            (0b01010, _) => self.greater(e, X0, X1, Rm::R(a)),
            (_, true) => self.sub(e, X0, X1, Rm::R(a)),
            _ => self.p38(0x1C + size as u8, X0, 0, Rm::R(a)),
        }
        self.done(rd, d, width, X0);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn fp_two_misc(&mut self, i: u32, f: Form, u: bool, hi: bool, op: u32, rd: u32, rn: u32) -> bool {
        let e = f.e;
        // (bewerking, hoge helft, teken) naar de afrondwijze van x86
        let convert = match (op, hi) {
            (0b11010, false) => Some(0),
            (0b11011, false) => Some(1),
            (0b11010, true) => Some(2),
            (0b11011, true) => Some(3),
            _ => None,
        };
        if convert.is_some() || (op, hi) == (0b11101, false) {
            return self.convert_vector(i, f, 0, convert);
        }
        let round = match (op, hi, u) {
            (0b11000, false, false) | (0b11001, _, true) => Some(0),
            (0b11001, false, false) => Some(1),
            (0b11000, true, false) => Some(2),
            (0b11001, true, false) => Some(3),
            _ => None,
        };
        // Vergelijken met nul: (wijze, omgedraaid)
        let compare = match (op, hi, u) {
            (0b01100, true, false) => Some(0x1E),
            (0b01100, true, true) => Some(0x1D),
            (0b01101, true, false) => Some(0x00),
            (0b01101, true, true) => Some(0x12),
            (0b01110, true, false) => Some(0x11),
            _ => None,
        };
        let own = matches!((op, hi), (0b01111, true)) || (op, hi, u) == (0b11111, true, true);
        if compare.is_none() && (f.scalar || !(own || round.is_some())) {
            return false;
        }
        let (a, d) = (self.vread(rn), self.vwrite(rd));
        if let Some(how) = compare {
            self.xor(X1, X1, Rm::R(X1));
            self.fp_compare(f, X0, a, X1, how);
        } else if op == 0b01111 {
            let sign = splat(e, 1 << (e - 1));
            if u { self.xor(X0, a, Rm::C(sign)) } else { self.and(X0, a, Rm::C(!sign)) }
        } else {
            let cold = self.cold();
            match round {
                Some(mode) => self.fp_round(f, X0, a, mode),
                None => self.a.vex(f.pp(), 1, false, 0x51, X0, 0, Rm::R(a)),
            }
            self.cold_if_nan(cold, f, X0, X0);
        }
        self.done(rd, d, f.width, X0);
        true
    }
}
