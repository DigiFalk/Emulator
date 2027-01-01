//! Zwevendekomma- en vectorinstructies.

use super::cpu::{bit, bits, ones, sext, Cpu, Stop};
use super::fp::{self, Op, Round};
use std::cmp::Ordering;

fn get(v: u128, e: u32, lane: u32) -> u64 {
    (v >> (lane * e)) as u64 & ones(e)
}
fn put(out: &mut u128, e: u32, lane: u32, v: u64) {
    *out |= ((v & ones(e)) as u128) << (lane * e);
}
fn mask(yes: bool) -> u64 {
    if yes { u64::MAX } else { 0 }
}
/// Element als getal met teken, breed genoeg voor elke tussenuitkomst.
fn wide(v: u64, e: u32, unsigned: bool) -> i128 {
    if unsigned { (v & ones(e)) as i128 } else { sext(v, e) as i64 as i128 }
}
fn saturate(v: i128, e: u32, unsigned: bool) -> u64 {
    let (lo, hi) = if unsigned { (0, (1i128 << e) - 1) } else { (-(1i128 << (e - 1)), (1i128 << (e - 1)) - 1) };
    v.clamp(lo, hi) as u64
}

pub fn execute(cpu: &mut Cpu, i: u32) -> Result<(), Stop> {
    let done = if bit(i, 28) && !bit(i, 30) {
        if bit(i, 24) { fused(cpu, i) } else if bit(i, 21) { scalar_fp(cpu, i) } else { fixed_point(cpu, i) }
    } else if bit(i, 31) {
        None
    } else {
        vector(cpu, i)
    };
    done.ok_or(Stop::Unknown(i))
}

fn fp_size(i: u32) -> Option<u32> {
    match bits(i, 23, 22) {
        0 => Some(32),
        1 => Some(64),
        _ => None,
    }
}

pub(super) fn expand_fp(imm: u32, e: u32) -> u64 {
    let (sign, exp, frac) = ((imm >> 7) as u64, imm >> 6 & 1, (imm & 0x3F) as u64);
    if e == 64 {
        sign << 63 | (if exp != 0 { 0x3FC0 } else { 0x4000 }) << 48 | frac << 48
    } else {
        sign << 31 | (if exp != 0 { 0x3E00 } else { 0x4000 }) << 16 | frac << 19
    }
}

fn fused(cpu: &mut Cpu, i: u32) -> Option<()> {
    let e = fp_size(i).filter(|_| !bit(i, 31) && !bit(i, 29))?;
    let r = |cpu: &Cpu, n| get(cpu.q[n as usize], e, 0);
    let (mut a, b, mut n) = (r(cpu, bits(i, 9, 5)), r(cpu, bits(i, 20, 16)), r(cpu, bits(i, 14, 10)));
    let (o1, o0) = (bit(i, 21), bit(i, 15));
    if o1 {
        n = fp::neg(e, n);
    }
    if o1 != o0 {
        a = fp::neg(e, a);
    }
    cpu.q[bits(i, 4, 0) as usize] = fp::fma(e, n, a, b) as u128;
    Some(())
}

fn fixed_point(cpu: &mut Cpu, i: u32) -> Option<()> {
    let e = fp_size(i).filter(|_| !bit(i, 29))?;
    let size = if bit(i, 31) { 64 } else { 32 };
    let fbits = 64 - bits(i, 15, 10);
    if fbits > size {
        return None;
    }
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    match bits(i, 20, 16) {
        2 | 3 => cpu.q[rd as usize] = fp::from_int(e, cpu.r(rn), fbits, size, !bit(i, 16)) as u128,
        0b11000 | 0b11001 => {
            let v = fp::to_int(e, get(cpu.q[rn as usize], e, 0), fbits, Round::Zero, size, !bit(i, 16));
            cpu.set(rd, v);
        }
        _ => return None,
    }
    Some(())
}

fn scalar_fp(cpu: &mut Cpu, i: u32) -> Option<()> {
    if bit(i, 29) {
        return None;
    }
    let (rd, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
    if bits(i, 15, 10) == 0 {
        let size = if bit(i, 31) { 64 } else { 32 };
        // FMOV tussen Xn en de bovenste helft van Vn
        if i & 0xFFFE_0000 == 0x9EAE_0000 {
            if bit(i, 16) {
                let q = &mut cpu.q[rd as usize];
                *q &= u64::MAX as u128;
                let x = cpu.r(rn);
                cpu.q[rd as usize] |= (x as u128) << 64;
            } else {
                cpu.set(rd, (cpu.q[rn as usize] >> 64) as u64);
            }
            return Some(());
        }
        let e = fp_size(i)?;
        let (mode, op) = (bits(i, 20, 19), bits(i, 18, 16));
        let v = get(cpu.q[rn as usize], e, 0);
        match op {
            0 | 1 => {
                let mode = [Round::Even, Round::Up, Round::Down, Round::Zero][mode as usize];
                cpu.set(rd, fp::to_int(e, v, 0, mode, size, op == 0));
            }
            4 | 5 if mode == 0 => cpu.set(rd, fp::to_int(e, v, 0, Round::Away, size, op == 4)),
            2 | 3 if mode == 0 => cpu.q[rd as usize] = fp::from_int(e, cpu.r(rn), 0, size, op == 2) as u128,
            6 if mode == 0 && e == size => cpu.set(rd, v),
            7 if mode == 0 && e == size => cpu.q[rd as usize] = (cpu.r(rn) & ones(e)) as u128,
            _ => return None,
        }
        return Some(());
    }
    let e = fp_size(i).filter(|_| !bit(i, 31))?;
    let (a, b) = (get(cpu.q[rn as usize], e, 0), get(cpu.q[rm as usize], e, 0));
    let out = match bits(i, 11, 10) {
        1 => {
            if cpu.check(bits(i, 15, 12)) { cpu.float_flags(e, a, b) } else { cpu.flags_from(bits(i, 3, 0)) }
            return Some(());
        }
        3 => if cpu.check(bits(i, 15, 12)) { a } else { b },
        2 => match bits(i, 15, 12) {
            0 => fp::op(e, Op::Mul, a, b),
            1 => fp::op(e, Op::Div, a, b),
            2 => fp::op(e, Op::Add, a, b),
            3 => fp::op(e, Op::Sub, a, b),
            4 => fp::op(e, Op::Max, a, b),
            5 => fp::op(e, Op::Min, a, b),
            6 => fp::op(e, Op::MaxNum, a, b),
            7 => fp::op(e, Op::MinNum, a, b),
            8 => {
                let v = fp::op(e, Op::Mul, a, b);
                fp::neg(e, v)
            }
            _ => return None,
        },
        _ if bit(i, 12) => {
            if bits(i, 9, 5) != 0 {
                return None;
            }
            expand_fp(bits(i, 20, 13), e)
        }
        _ if bit(i, 13) => {
            if bits(i, 15, 14) != 0 || bits(i, 2, 0) != 0 {
                return None;
            }
            cpu.float_flags(e, a, if bit(i, 3) { 0 } else { b });
            return Some(());
        }
        _ if bit(i, 14) => match (bits(i, 20, 15), e) {
            (0, _) => a,
            (1, _) => fp::abs(e, a),
            (2, _) => fp::neg(e, a),
            (3, _) => fp::sqrt(e, a),
            (4, 64) => fp::narrow(a),
            (5, 32) => fp::widen(a),
            (8, _) | (14, _) | (15, _) => fp::round(e, a, Round::Even),
            (9, _) => fp::round(e, a, Round::Up),
            (10, _) => fp::round(e, a, Round::Down),
            (11, _) => fp::round(e, a, Round::Zero),
            (12, _) => fp::round(e, a, Round::Away),
            _ => return None,
        },
        _ => return None,
    };
    cpu.q[rd as usize] = out as u128;
    Some(())
}

/// Alle vectorvormen. De scalaire varianten zijn hetzelfde met precies één element.
fn vector(cpu: &mut Cpu, i: u32) -> Option<()> {
    let (q, u, scalar) = (bit(i, 30), bit(i, 29), bit(i, 28));
    let (rd, rn, rm) = (bits(i, 4, 0) as usize, bits(i, 9, 5) as usize, bits(i, 20, 16) as usize);
    let (a, b, d) = (cpu.q[rn], cpu.q[rm], cpu.q[rd]);
    let width = if q { 128 } else { 64 };
    let size = bits(i, 23, 22);
    let out = if bit(i, 24) {
        if bit(i, 10) {
            if bit(i, 23) {
                return None;
            }
            if bits(i, 22, 19) == 0 {
                if scalar {
                    return None;
                }
                modified_imm(i, d)?
            } else {
                shift_imm(i, a, d, scalar, width)?
            }
        } else {
            by_element(cpu, i, scalar, width)?
        }
    } else if bit(i, 21) {
        match (bit(i, 10), bits(i, 11, 11), bits(i, 20, 17)) {
            (true, ..) => three_same(i, a, b, d, scalar, width)?,
            (false, 1, 0b0000) => two_misc(i, a, d, scalar, width)?,
            (false, 1, 0b1000) => across(i, a, scalar, width)?,
            (false, 0, _) if !scalar => three_different(i, a, b, d)?,
            _ => return None,
        }
    } else if bit(i, 10) && !bit(i, 15) && bits(i, 23, 22) == 0 {
        return copy(cpu, i, scalar);
    } else if scalar || bit(i, 10) || bit(i, 15) {
        return None;
    } else if u {
        // EXT
        let pos = bits(i, 14, 11) * 8;
        if size != 0 || pos >= width {
            return None;
        }
        if q {
            if pos == 0 { a } else { a >> pos | b << (128 - pos) }
        } else {
            (((a as u64 as u128) | (b as u64 as u128) << 64) >> pos) as u64 as u128
        }
    } else if bit(i, 11) {
        // UZP, TRN, ZIP
        let e = 8 << size;
        if e == 64 && !q {
            return None;
        }
        let (n, second, mut out) = (width / e, bits(i, 14, 14), 0);
        for lane in 0..n {
            let v = match bits(i, 13, 12) {
                1 => {
                    let k = lane * 2 + second;
                    if k < n { get(a, e, k) } else { get(b, e, k - n) }
                }
                2 => get(if lane & 1 == 0 { a } else { b }, e, (lane & !1) + second),
                3 => get(if lane & 1 == 0 { a } else { b }, e, lane / 2 + second * n / 2),
                _ => return None,
            };
            put(&mut out, e, lane, v);
        }
        out
    } else {
        // TBL, TBX
        if size != 0 {
            return None;
        }
        let (count, mut out) = (bits(i, 14, 13) + 1, 0);
        for lane in 0..width / 8 {
            let k = get(b, 8, lane) as u32;
            let v = if k < count * 16 {
                get(cpu.q[(rn + k as usize / 16) % 32], 8, k % 16)
            } else if bit(i, 12) {
                get(d, 8, lane)
            } else {
                0
            };
            put(&mut out, 8, lane, v);
        }
        out
    };
    cpu.q[rd] = out;
    Some(())
}

fn copy(cpu: &mut Cpu, i: u32, scalar: bool) -> Option<()> {
    let (q, op, imm5, imm4) = (bit(i, 30), bit(i, 29), bits(i, 20, 16), bits(i, 14, 11));
    let (rd, rn) = (bits(i, 4, 0), bits(i, 9, 5));
    let scale = imm5.trailing_zeros();
    if scale > 3 {
        return None;
    }
    let (e, lane) = (8u32 << scale, imm5 >> (scale + 1));
    let src = cpu.q[rn as usize];
    let insert = |cpu: &mut Cpu, v: u64| {
        let d = &mut cpu.q[rd as usize];
        *d &= !((ones(e) as u128) << (lane * e));
        put(d, e, lane, v);
    };
    if scalar {
        if op || imm4 != 0 {
            return None;
        }
        cpu.q[rd as usize] = get(src, e, lane) as u128;
    } else if op {
        if !q {
            return None;
        }
        insert(cpu, get(src, e, imm4 >> scale));
    } else {
        match imm4 {
            0 | 1 => {
                if e == 64 && !q {
                    return None;
                }
                let v = if imm4 == 0 { get(src, e, lane) } else { cpu.r(rn) };
                let mut out = 0;
                for k in 0..(if q { 128 } else { 64 }) / e {
                    put(&mut out, e, k, v);
                }
                cpu.q[rd as usize] = out;
            }
            3 if q => insert(cpu, cpu.r(rn)),
            5 if e < if q { 64 } else { 32 } => {
                let v = sext(get(src, e, lane), e);
                cpu.set(rd, if q { v } else { v as u32 as u64 });
            }
            7 if q == (e == 64) => cpu.set(rd, get(src, e, lane)),
            _ => return None,
        }
    }
    Some(())
}

pub(super) fn modified_imm(i: u32, d: u128) -> Option<u128> {
    let (q, op, cmode) = (bit(i, 30), bit(i, 29), bits(i, 15, 12));
    let imm = (bits(i, 18, 16) << 5 | bits(i, 9, 5)) as u64;
    if bit(i, 11) {
        return None;
    }
    let twice = |v: u64| v | v << 32;
    let v = match cmode {
        0..=7 => twice(imm << (cmode / 2 * 8)),
        8..=11 => twice(imm << (cmode / 2 % 2 * 8) | imm << (cmode / 2 % 2 * 8 + 16)),
        12 => twice(imm << 8 | 0xFF),
        13 => twice(imm << 16 | 0xFFFF),
        14 if !op => imm * 0x0101_0101_0101_0101,
        14 => (0..8).filter(|k| imm >> k & 1 != 0).map(|k| 0xFFu64 << (k * 8)).sum(),
        _ if !op => twice(expand_fp(imm as u32, 32)),
        _ if q => expand_fp(imm as u32, 64),
        _ => return None,
    };
    let full = |v: u64| if q { v as u128 | (v as u128) << 64 } else { v as u128 };
    let keep = if q { u128::MAX } else { u64::MAX as u128 };
    Some(match (cmode < 12 && cmode & 1 != 0, op) {
        (true, false) => (d | full(v)) & keep,
        (true, true) => d & full(!v),
        (false, true) if cmode < 14 => full(!v),
        _ => full(v),
    })
}

fn shift_imm(i: u32, a: u128, d: u128, scalar: bool, width: u32) -> Option<u128> {
    let (u, immhb, op) = (bit(i, 29), bits(i, 22, 16), bits(i, 15, 11));
    if immhb >> 3 == 0 {
        return None;
    }
    let e = 8u32 << (31 - (immhb >> 3).leading_zeros());
    let (right, left) = (2 * e - immhb, immhb - e);
    let mut out = 0;
    match op {
        0b10000 | 0b10001 if !u && !scalar && e < 64 => {
            // SHRN, RSHRN
            let (upper, round) = (width == 128, if op & 1 != 0 { 1u128 << (right - 1) } else { 0 });
            for lane in 0..64 / e {
                let v = (get(a, e * 2, lane) as u128 + round) >> right;
                put(&mut out, e, lane, v as u64);
            }
            return Some(if upper { d & u64::MAX as u128 | out << 64 } else { out });
        }
        0b10100 if !scalar && e < 64 => {
            // SSHLL, USHLL
            let src = if width == 128 { a >> 64 } else { a };
            for lane in 0..64 / e {
                put(&mut out, e * 2, lane, (wide(get(src, e, lane), e, u) << left) as u64);
            }
            return Some(out);
        }
        _ => {}
    }
    let fixed = matches!(op, 0b11100 | 0b11111) && e >= 32;
    if if scalar { e != 64 && !fixed } else { e > width / 2 } {
        return None;
    }
    for lane in 0..if scalar { 1 } else { width / e } {
        let (x, old) = (get(a, e, lane), get(d, e, lane));
        let shr = |round: bool| ((wide(x, e, u) + if round { 1 << (right - 1) } else { 0 }) >> right) as u64;
        let v = match (op, u) {
            (0b00000, _) => shr(false),
            (0b00010, _) => old.wrapping_add(shr(false)),
            (0b00100, _) => shr(true),
            (0b00110, _) => old.wrapping_add(shr(true)),
            (0b11100, _) if fixed => fp::from_int(e, x, right, e, !u),
            (0b11111, _) if fixed => fp::to_int(e, x, right, Round::Zero, e, !u),
            (0b01010, false) => x << left,
            (0b01010, true) => old & ones(left) | x << left,
            (0b01000, true) => {
                let moved = if right == 64 { 0 } else { ones(e) >> right };
                old & !moved | (if right == 64 { 0 } else { x >> right })
            }
            _ => return None,
        };
        put(&mut out, e, lane, v);
    }
    Some(out)
}

fn three_same(i: u32, a: u128, b: u128, d: u128, scalar: bool, width: u32) -> Option<u128> {
    let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 15, 11));
    let mut out = 0;
    if op == 0b00011 {
        if scalar {
            return None;
        }
        let v = match (u, size) {
            (false, 0) => a & b,
            (false, 1) => a & !b,
            (false, 2) => a | b,
            (false, _) => a | !b,
            (true, 0) => a ^ b,
            (true, 1) => b ^ (b ^ a) & d,
            (true, 2) => d ^ (d ^ a) & b,
            (true, _) => d ^ (d ^ a) & !b,
        };
        return Some(if width == 64 { v as u64 as u128 } else { v });
    }
    if op >= 0b11000 {
        let (e, hi) = (32 << (size & 1), size & 2 != 0);
        if e == 64 && !scalar && width == 64 {
            return None;
        }
        let n = if scalar { 1 } else { width / e };
        // In de scalaire vorm bestaan alleen de vergelijkingen en FABD.
        if scalar && !matches!((u, hi, op & 7), (_, _, 4) | (true, _, 5) | (true, true, 2) | (false, _, 3 | 7)) {
            return None;
        }
        let pairwise = u && matches!((op & 7, hi), (0, _) | (2, false) | (6, _));
        for lane in 0..n {
            let (x, y) = if pairwise {
                let (src, k) = if lane < n / 2 { (a, lane) } else { (b, lane - n / 2) };
                (get(src, e, k * 2), get(src, e, k * 2 + 1))
            } else {
                (get(a, e, lane), get(b, e, lane))
            };
            let old = get(d, e, lane);
            let least = |x, y, ok: fn(Ordering) -> bool| mask(fp::cmp(e, x, y).is_some_and(ok));
            let v = match (op & 7, hi, u) {
                (0, false, _) => fp::op(e, Op::MaxNum, x, y),
                (0, true, _) => fp::op(e, Op::MinNum, x, y),
                (1, false, false) => fp::fma(e, old, x, y),
                (1, true, false) => fp::fma(e, old, fp::neg(e, x), y),
                (2, false, _) => fp::op(e, Op::Add, x, y),
                (2, true, false) => fp::op(e, Op::Sub, x, y),
                (2, true, true) => fp::abs(e, fp::op(e, Op::Sub, x, y)),
                (3, false, true) => fp::op(e, Op::Mul, x, y),
                (3, false, false) => fp::mulx(e, x, y),
                (7, _, false) => fp::newton(e, x, y, hi),
                (4, false, false) => least(x, y, Ordering::is_eq),
                (4, false, true) => least(x, y, Ordering::is_ge),
                (4, true, true) => least(x, y, Ordering::is_gt),
                (5, false, true) => least(fp::abs(e, x), fp::abs(e, y), Ordering::is_ge),
                (5, true, true) => least(fp::abs(e, x), fp::abs(e, y), Ordering::is_gt),
                (6, false, _) => fp::op(e, Op::Max, x, y),
                (6, true, _) => fp::op(e, Op::Min, x, y),
                (7, false, true) => fp::op(e, Op::Div, x, y),
                _ => return None,
            };
            put(&mut out, e, lane, v);
        }
        return Some(out);
    }
    let e = 8 << size;
    let long_ok = matches!(op, 1 | 5 | 6 | 7 | 8 | 16 | 17 | 23);
    if e == 64 && (width == 64 && !scalar || !long_ok) {
        return None;
    }
    if scalar && (op == 23 || (e != 64 && !matches!(op, 1 | 5))) {
        return None;
    }
    let n = if scalar { 1 } else { width / e };
    let pairwise = matches!(op, 20 | 21 | 23);
    for lane in 0..n {
        let (x, y) = if pairwise {
            let (src, k) = if lane < n / 2 { (a, lane) } else { (b, lane - n / 2) };
            (get(src, e, k * 2), get(src, e, k * 2 + 1))
        } else {
            (get(a, e, lane), get(b, e, lane))
        };
        let (wx, wy, old) = (wide(x, e, u), wide(y, e, u), get(d, e, lane));
        let v = match (op, u) {
            (0, _) => ((wx + wy) >> 1) as u64,
            (1, _) => saturate(wx + wy, e, u),
            (2, _) => ((wx + wy + 1) >> 1) as u64,
            (4, _) => ((wx - wy) >> 1) as u64,
            (5, _) => saturate(wx - wy, e, u),
            (6, _) => mask(wx > wy),
            (7, _) => mask(wx >= wy),
            (8, _) => match y as u8 as i8 {
                s if s as i32 >= e as i32 => 0,
                s if s >= 0 => x << s,
                s => (wx >> (-(s as i32)).min(64)) as u64,
            },
            (12 | 20, _) => wx.max(wy) as u64,
            (13 | 21, _) => wx.min(wy) as u64,
            (14, _) => (wx - wy).unsigned_abs() as u64,
            (15, _) => old.wrapping_add((wx - wy).unsigned_abs() as u64),
            (16, false) | (23, false) => x.wrapping_add(y),
            (16, true) => x.wrapping_sub(y),
            (17, false) => mask(x & y != 0),
            (17, true) => mask(x == y),
            (18, false) => old.wrapping_add(x.wrapping_mul(y)),
            (18, true) => old.wrapping_sub(x.wrapping_mul(y)),
            (19, false) => x.wrapping_mul(y),
            _ => return None,
        };
        put(&mut out, e, lane, v);
    }
    Some(out)
}

fn three_different(i: u32, a: u128, b: u128, d: u128) -> Option<u128> {
    let (q, u, size, op) = (bit(i, 30), bit(i, 29), bits(i, 23, 22), bits(i, 15, 12));
    if size == 3 {
        return None;
    }
    let e = 8 << size;
    let half = |v: u128| if q { v >> 64 } else { v };
    let mut out = 0;
    if op == 4 || op == 6 {
        // (R)ADDHN, (R)SUBHN: alleen de bovenste helft van elke som
        for lane in 0..64 / e {
            let (x, y) = (get(a, e * 2, lane), get(b, e * 2, lane));
            let sum = if op == 4 { x.wrapping_add(y) } else { x.wrapping_sub(y) };
            put(&mut out, e, lane, sum.wrapping_add(if u { 1 << (e - 1) } else { 0 }) >> e);
        }
        return Some(if q { d & u64::MAX as u128 | out << 64 } else { out });
    }
    for lane in 0..64 / e {
        let x = if op == 1 || op == 3 { wide(get(a, e * 2, lane), e * 2, u) } else { wide(get(half(a), e, lane), e, u) };
        let y = wide(get(half(b), e, lane), e, u);
        let old = get(d, e * 2, lane) as i128;
        let v = match op {
            0 | 1 => x + y,
            2 | 3 => x - y,
            5 => old + (x - y).abs(),
            7 => (x - y).abs(),
            8 => old + x * y,
            10 => old - x * y,
            12 => x * y,
            _ => return None,
        };
        put(&mut out, e * 2, lane, v as u64);
    }
    Some(out)
}

fn by_element(cpu: &Cpu, i: u32, scalar: bool, width: u32) -> Option<u128> {
    let (q, u, size, op) = (bit(i, 30), bit(i, 29), bits(i, 23, 22), bits(i, 15, 12));
    let (h, l, m) = (bits(i, 11, 11), bits(i, 21, 21), bits(i, 20, 20));
    let (a, d) = (cpu.q[bits(i, 9, 5) as usize], cpu.q[bits(i, 4, 0) as usize]);
    let mut out = 0;
    if matches!(op, 1 | 5 | 9) {
        if (u && op != 9) || size < 2 || (size == 3 && (l == 1 || (!q && !scalar))) {
            return None;
        }
        let (e, index) = if size == 2 { (32, h << 1 | l) } else { (64, h) };
        let y = get(cpu.q[bits(i, 20, 16) as usize], e, index);
        for lane in 0..if scalar { 1 } else { width / e } {
            let (x, old) = (get(a, e, lane), get(d, e, lane));
            let v = match op {
                1 => fp::fma(e, old, x, y),
                5 => fp::fma(e, old, fp::neg(e, x), y),
                _ if u => fp::mulx(e, x, y),
                _ => fp::op(e, Op::Mul, x, y),
            };
            put(&mut out, e, lane, v);
        }
        return Some(out);
    }
    let (e, index, reg) = match size {
        1 => (16, h << 2 | l << 1 | m, bits(i, 19, 16)),
        2 => (32, h << 1 | l, bits(i, 20, 16)),
        _ => return None,
    };
    if scalar {
        return None;
    }
    let y = get(cpu.q[reg as usize], e, index);
    match (op, u) {
        (8, false) | (0, true) | (4, true) => {
            for lane in 0..width / e {
                let (p, old) = (get(a, e, lane).wrapping_mul(y), get(d, e, lane));
                put(&mut out, e, lane, match op { 8 => p, 0 => old.wrapping_add(p), _ => old.wrapping_sub(p) });
            }
        }
        (2 | 6 | 10, _) => {
            let src = if q { a >> 64 } else { a };
            for lane in 0..64 / e {
                let p = (wide(get(src, e, lane), e, u) * wide(y, e, u)) as u64;
                let old = get(d, e * 2, lane);
                put(&mut out, e * 2, lane, match op { 10 => p, 2 => old.wrapping_add(p), _ => old.wrapping_sub(p) });
            }
        }
        _ => return None,
    }
    Some(out)
}

fn across(i: u32, a: u128, scalar: bool, width: u32) -> Option<u128> {
    let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 16, 12));
    let e = 8 << size;
    if scalar {
        // ADDP d, v.2d en FADDP/FMAXP/... op één paar
        if !u {
            return (op == 0b11011 && size == 3).then(|| get(a, 64, 0).wrapping_add(get(a, 64, 1)) as u128);
        }
        let (e, hi) = (32 << (size & 1), size & 2 != 0);
        let kind = match (op, hi) {
            (0b01101, false) => Op::Add,
            (0b01100, false) => Op::MaxNum,
            (0b01100, true) => Op::MinNum,
            (0b01111, false) => Op::Max,
            (0b01111, true) => Op::Min,
            _ => return None,
        };
        return Some(fp::op(e, kind, get(a, e, 0), get(a, e, 1)) as u128);
    }
    if e == 64 || (e == 32 && width == 64) {
        return None;
    }
    let lanes = (0..width / e).map(|k| wide(get(a, e, k), e, u));
    let (v, e) = match (op, u) {
        (0b11011, false) => (lanes.sum::<i128>(), e),
        (0b00011, _) => (lanes.sum(), e * 2),
        (0b01010, _) => (lanes.max()?, e),
        (0b11010, _) => (lanes.min()?, e),
        _ => return None,
    };
    Some((v as u64 & ones(e)) as u128)
}

fn two_misc(i: u32, a: u128, d: u128, scalar: bool, width: u32) -> Option<u128> {
    let (u, size, op) = (bit(i, 29), bits(i, 23, 22), bits(i, 16, 12));
    let mut out = 0;
    let upper = |out: u128| if width == 128 { d & u64::MAX as u128 | out << 64 } else { out };
    if op >= 0b11000 || (0b01100..=0b01111).contains(&op) {
        let (e, hi) = (32 << (size & 1), size & 2 != 0);
        if e == 64 && width == 64 && !scalar {
            return None;
        }
        let int = |x, mode| fp::to_int(e, x, 0, mode, e, !u);
        // Afronden, FABS, FNEG en FSQRT hebben hun eigen scalaire vorm in scalar_fp.
        if scalar && matches!(op, 0b01111 | 0b11000 | 0b11001 | 0b11111) {
            return None;
        }
        for lane in 0..if scalar { 1 } else { width / e } {
            let x = get(a, e, lane);
            let zero = |ok: fn(Ordering) -> bool| mask(fp::cmp(e, x, 0).is_some_and(ok));
            let v = match (op, hi, u) {
                (0b01100, true, false) => zero(Ordering::is_gt),
                (0b01100, true, true) => zero(Ordering::is_ge),
                (0b01101, true, false) => zero(Ordering::is_eq),
                (0b01101, true, true) => zero(Ordering::is_le),
                (0b01110, true, false) => zero(Ordering::is_lt),
                (0b01111, true, false) => fp::abs(e, x),
                (0b01111, true, true) => fp::neg(e, x),
                (0b11111, true, true) => fp::sqrt(e, x),
                (0b11000, false, false) => fp::round(e, x, Round::Even),
                (0b11001, false, false) => fp::round(e, x, Round::Down),
                (0b11000, true, false) => fp::round(e, x, Round::Up),
                (0b11001, true, false) => fp::round(e, x, Round::Zero),
                (0b11000, false, true) => fp::round(e, x, Round::Away),
                (0b11001, _, true) => fp::round(e, x, Round::Even),
                (0b11010, false, _) => int(x, Round::Even),
                (0b11011, false, _) => int(x, Round::Down),
                (0b11100, false, _) => int(x, Round::Away),
                (0b11010, true, _) => int(x, Round::Up),
                (0b11011, true, _) => int(x, Round::Zero),
                (0b11101, true, _) => fp::estimate(e, x, u),
                (0b11101, false, _) => fp::from_int(e, x, 0, e, !u),
                _ => return None,
            };
            put(&mut out, e, lane, v);
        }
        return Some(out);
    }
    if op == 0b10110 || op == 0b10111 {
        // FCVTN en FCVTL; halve precisie nog niet
        if u || size != 1 || scalar {
            return None;
        }
        for lane in 0..2 {
            if op == 0b10110 {
                put(&mut out, 32, lane, fp::narrow(get(a, 64, lane)));
            } else {
                put(&mut out, 64, lane, fp::widen(get(if width == 128 { a >> 64 } else { a }, 32, lane)));
            }
        }
        return Some(if op == 0b10110 { upper(out) } else { out });
    }
    let e = 8 << size;
    match op {
        0b10010 | 0b10100 => {
            // XTN, SQXTUN, SQXTN, UQXTN
            if size == 3 || (scalar && op == 0b10010 && !u) {
                return None;
            }
            for lane in 0..if scalar { 1 } else { 64 / e } {
                let x = get(a, e * 2, lane);
                let v = match (op, u) {
                    (0b10010, false) => x,
                    (0b10010, true) => saturate(wide(x, e * 2, false), e, true),
                    _ => saturate(wide(x, e * 2, u), e, u),
                };
                put(&mut out, e, lane, v);
            }
            return Some(if scalar { out } else { upper(out) });
        }
        0b10011 if u && size < 3 && !scalar => {
            for lane in 0..64 / e {
                put(&mut out, e * 2, lane, get(if width == 128 { a >> 64 } else { a }, e, lane) << e);
            }
            return Some(out);
        }
        0b00010 | 0b00110 if size < 3 && !scalar => {
            // (S/U)ADDLP, (S/U)ADALP
            for lane in 0..width / e / 2 {
                let sum = wide(get(a, e, lane * 2), e, u) + wide(get(a, e, lane * 2 + 1), e, u);
                put(&mut out, e * 2, lane, (sum + if op == 6 { get(d, e * 2, lane) as i128 } else { 0 }) as u64);
            }
            return Some(out);
        }
        0b00000 | 0b00001 if !scalar => {
            let group = match (op, u) {
                (0, false) => 64,
                (0, true) => 32,
                (1, false) => 16,
                _ => return None,
            };
            if e >= group {
                return None;
            }
            for lane in 0..width / e {
                put(&mut out, e, lane ^ (group / e - 1), get(a, e, lane));
            }
            return Some(out);
        }
        0b00101 if !scalar => {
            for lane in 0..width / 8 {
                let x = get(a, 8, lane);
                let v = match (u, size) {
                    (false, 0) => x.count_ones() as u64,
                    (true, 0) => !x,
                    (true, 1) => (x as u8).reverse_bits() as u64,
                    _ => return None,
                };
                put(&mut out, 8, lane, v);
            }
            return Some(out);
        }
        _ => {}
    }
    if e == 64 && ((width == 64 && !scalar) || op == 0b00100) || (scalar && e != 64) {
        return None;
    }
    for lane in 0..if scalar { 1 } else { width / e } {
        let x = get(a, e, lane);
        let s = sext(x, e) as i64;
        let v = match (op, u) {
            (0b00100, true) => (x.leading_zeros() - (64 - e)) as u64,
            (0b00100, false) => ((s ^ (s >> 63)).leading_zeros() - (64 - e)) as u64 - 1,
            (0b01000, false) => mask(s > 0),
            (0b01000, true) => mask(s >= 0),
            (0b01001, false) => mask(s == 0),
            (0b01001, true) => mask(s <= 0),
            (0b01010, false) => mask(s < 0),
            (0b01011, false) => s.unsigned_abs(),
            (0b01011, true) => s.wrapping_neg() as u64,
            _ => return None,
        };
        put(&mut out, e, lane, v);
    }
    Some(out)
}
