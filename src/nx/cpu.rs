//! ARMv8.0-A (AArch64) interpreter. Dit is de referentie: traag maar controleerbaar. De
//! vertaler naar x86-code (`jit`) moet exact dezelfde uitkomsten geven.

use super::mem::{Fault, Memory};
use super::{fp, simd};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stop {
    /// Systeemaanroep; `pc` staat al op de volgende instructie.
    Svc(u16),
    Breakpoint(u16),
    /// Onbekende of nog niet gebouwde instructie; `pc` wijst ernaar.
    Unknown(u32),
    Memory(Fault),
}

impl From<Fault> for Stop {
    fn from(f: Fault) -> Self {
        Stop::Memory(f)
    }
}

/// Vaste indeling: vertaalde code leest en schrijft deze velden rechtstreeks.
#[repr(C)]
pub struct Cpu {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    pub q: [u128; 32],
    pub fpcr: u32,
    pub fpsr: u32,
    pub tpidr: u64,
    pub tpidrro: u64,
    /// Adres en grootte (0 = geen) van de laatste exclusieve leesactie.
    pub(super) exclusive: u64,
    pub(super) exclusive_size: u32,
    /// Voor vertaalde code: hoeveel instructies er nog mogen, het geheugen en waarom hij stopte.
    pub(super) left: i64,
    pub(super) memory: *mut Memory,
    pub(super) stop: Option<Stop>,
    pub(super) started: std::time::Instant,
}

pub const TICKS_PER_SECOND: u64 = 19_200_000;

impl Default for Cpu {
    fn default() -> Self {
        Self {
            x: [0; 31], sp: 0, pc: 0, n: false, z: false, c: false, v: false, q: [0; 32],
            fpcr: 0, fpsr: 0, tpidr: 0, tpidrro: 0, exclusive: 0, exclusive_size: 0,
            left: 0, memory: std::ptr::null_mut(), stop: None, started: std::time::Instant::now(),
        }
    }
}

#[inline(always)]
pub fn bits(i: u32, hi: u32, lo: u32) -> u32 {
    (i >> lo) & (((1u64 << (hi - lo + 1)) - 1) as u32)
}
#[inline(always)]
pub fn bit(i: u32, n: u32) -> bool {
    i >> n & 1 != 0
}
#[inline(always)]
pub fn sext(v: u64, bits: u32) -> u64 {
    ((v << (64 - bits)) as i64 >> (64 - bits)) as u64
}
#[inline(always)]
pub fn ones(n: u32) -> u64 {
    if n >= 64 { u64::MAX } else { (1 << n) - 1 }
}
fn ror(v: u64, n: u32, size: u32) -> u64 {
    let n = n % size;
    if n == 0 { v & ones(size) } else { ((v & ones(size)) >> n | v << (size - n)) & ones(size) }
}

/// DecodeBitMasks uit de ARM-handleiding: (wmask, tmask).
pub(super) fn bit_masks(n: bool, imms: u32, immr: u32, logical: bool) -> Option<(u64, u64)> {
    let len = 31 - ((n as u32) << 6 | (!imms & 0x3F)).leading_zeros().min(31);
    if len < 1 {
        return None;
    }
    let levels = (1 << len) - 1;
    if logical && imms & levels == levels {
        return None;
    }
    let (s, r, e) = (imms & levels, immr & levels, 1u32 << len);
    let d = s.wrapping_sub(r) & levels;
    let mut w = ror(ones(s + 1), r, e);
    let mut t = ones(d + 1);
    let mut size = e;
    while size < 64 {
        w |= w << size;
        t |= t << size;
        size *= 2;
    }
    Some((w, t))
}

// SAFETY: `memory` wordt alleen gebruikt tijdens `Jit::run`, dat het zelf net heeft ingevuld.
unsafe impl Send for Cpu {}

impl Cpu {
    pub fn clear_exclusive(&mut self) {
        self.exclusive_size = 0;
    }

    /// Register waarbij 31 nul betekent.
    #[inline(always)]
    pub fn r(&self, n: u32) -> u64 {
        if n == 31 { 0 } else { self.x[n as usize] }
    }
    #[inline(always)]
    pub fn set(&mut self, n: u32, v: u64) {
        if n != 31 {
            self.x[n as usize] = v;
        }
    }
    #[inline(always)]
    fn set_sf(&mut self, n: u32, v: u64, sf: bool) {
        self.set(n, if sf { v } else { v as u32 as u64 });
    }
    /// Register waarbij 31 de stackpointer betekent.
    #[inline(always)]
    pub fn r_sp(&self, n: u32) -> u64 {
        if n == 31 { self.sp } else { self.x[n as usize] }
    }
    #[inline(always)]
    pub fn set_sp(&mut self, n: u32, v: u64) {
        if n == 31 { self.sp = v } else { self.x[n as usize] = v }
    }

    fn cond(&self, cond: u32) -> bool {
        let r = match cond >> 1 {
            0 => self.z,
            1 => self.c,
            2 => self.n,
            3 => self.v,
            4 => self.c && !self.z,
            5 => self.n == self.v,
            6 => self.n == self.v && !self.z,
            _ => return true,
        };
        r != (cond & 1 != 0)
    }

    fn set_nzcv(&mut self, f: u32) {
        (self.n, self.z, self.c, self.v) = (bit(f, 3), bit(f, 2), bit(f, 1), bit(f, 0));
    }

    fn add(&mut self, a: u64, b: u64, carry: bool, sf: bool, flags: bool) -> u64 {
        if sf {
            let (s, c1) = a.overflowing_add(b);
            let (s, c2) = s.overflowing_add(carry as u64);
            if flags {
                (self.n, self.z, self.c) = (s >> 63 != 0, s == 0, c1 | c2);
                self.v = ((a ^ s) & (b ^ s)) >> 63 != 0;
            }
            s
        } else {
            let (a, b) = (a as u32, b as u32);
            let wide = a as u64 + b as u64 + carry as u64;
            let s = wide as u32;
            if flags {
                (self.n, self.z, self.c) = (s >> 31 != 0, s == 0, wide >> 32 != 0);
                self.v = ((a ^ s) & (b ^ s)) >> 31 != 0;
            }
            s as u64
        }
    }

    fn logic_flags(&mut self, v: u64, sf: bool) {
        self.n = v >> if sf { 63 } else { 31 } & 1 != 0;
        self.z = v == 0;
        (self.c, self.v) = (false, false);
    }

    fn shifted(&self, m: u32, kind: u32, amount: u32, sf: bool) -> u64 {
        let size = if sf { 64 } else { 32 };
        let v = self.r(m) & ones(size);
        match kind {
            0 => v << amount & ones(size),
            1 => v >> amount,
            2 => (sext(v, size) as i64 >> amount) as u64 & ones(size),
            _ => ror(v, amount, size),
        }
    }

    fn extended(&self, m: u32, option: u32, shift: u32) -> u64 {
        let v = self.r(m);
        let size = 8 << (option & 3);
        (if option & 4 != 0 { sext(v, size) } else { v & ones(size) }) << shift
    }

    /// Voert instructies uit tot er iets te melden is, of tot `budget` op is.
    pub fn run(&mut self, mem: &mut Memory, budget: u64) -> (u64, Option<Stop>) {
        for done in 0..budget {
            if let Err(stop) = self.step(mem) {
                return (done, Some(stop));
            }
        }
        (budget, None)
    }

    #[inline(always)]
    pub fn step(&mut self, mem: &mut Memory) -> Result<(), Stop> {
        let i = u32::from_le_bytes(mem.read(self.pc)?);
        let next = self.pc.wrapping_add(4);
        let target = match bits(i, 28, 25) {
            0b1000 | 0b1001 => self.dp_imm(i).map(|_| next),
            0b1010 | 0b1011 => match self.branch(i, mem) {
                Err(Stop::Svc(n)) => {
                    self.clear_exclusive();
                    self.pc = next;
                    Err(Stop::Svc(n))
                }
                r => r,
            },
            0b0100 | 0b0110 | 0b1100 | 0b1110 => self.load_store(i, mem).map(|_| next),
            0b0101 | 0b1101 => self.dp_reg(i).map(|_| next),
            0b0111 | 0b1111 => simd::execute(self, i).map(|_| next),
            _ => Err(Stop::Unknown(i)),
        }?;
        self.pc = target;
        Ok(())
    }

    fn dp_imm(&mut self, i: u32) -> Result<(), Stop> {
        let (sf, rd, rn) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5));
        let size = if sf { 64 } else { 32 };
        match bits(i, 25, 23) {
            0 | 1 => {
                let imm = sext((bits(i, 23, 5) << 2 | bits(i, 30, 29)) as u64, 21);
                self.set(rd, if sf { (self.pc & !0xFFF).wrapping_add(imm << 12) } else { self.pc.wrapping_add(imm) });
            }
            2 => {
                let imm = (bits(i, 21, 10) as u64) << if bit(i, 22) { 12 } else { 0 };
                let (sub, flags) = (bit(i, 30), bit(i, 29));
                let v = self.add(self.r_sp(rn), if sub { !imm } else { imm }, sub, sf, flags);
                if flags { self.set(rd, v) } else { self.set_sp(rd, v) }
            }
            4 => {
                let (n, immr, imms) = (bit(i, 22), bits(i, 21, 16), bits(i, 15, 10));
                if n && !sf {
                    return Err(Stop::Unknown(i));
                }
                let (mask, _) = bit_masks(n, imms, immr, true).ok_or(Stop::Unknown(i))?;
                let a = self.r(rn);
                let v = match bits(i, 30, 29) {
                    0 | 3 => a & mask,
                    1 => a | mask,
                    _ => a ^ mask,
                } & ones(size);
                if bits(i, 30, 29) == 3 {
                    self.logic_flags(v, sf);
                    self.set(rd, v);
                } else {
                    self.set_sp(rd, v);
                }
            }
            5 => {
                let shift = bits(i, 22, 21) * 16;
                if shift >= size {
                    return Err(Stop::Unknown(i));
                }
                let imm = (bits(i, 20, 5) as u64) << shift;
                let v = match bits(i, 30, 29) {
                    0 => !imm,
                    2 => imm,
                    3 => self.r(rd) & !(0xFFFF << shift) | imm,
                    _ => return Err(Stop::Unknown(i)),
                };
                self.set_sf(rd, v, sf);
            }
            6 => {
                let (n, r, s) = (bit(i, 22), bits(i, 21, 16), bits(i, 15, 10));
                if n != sf || (!sf && (r | s) & 32 != 0) {
                    return Err(Stop::Unknown(i));
                }
                let (w, t) = bit_masks(n, s, r, false).ok_or(Stop::Unknown(i))?;
                let src = self.r(rn);
                let rot = ror(src, r, size);
                let v = match bits(i, 30, 29) {
                    0 => {
                        let top = if src >> s & 1 != 0 { u64::MAX } else { 0 };
                        top & !t | rot & w & t
                    }
                    1 => {
                        let dst = self.r(rd);
                        dst & !t | (dst & !w | rot & w) & t
                    }
                    2 => rot & w & t,
                    _ => return Err(Stop::Unknown(i)),
                };
                self.set_sf(rd, v, sf);
            }
            7 => {
                let lsb = bits(i, 15, 10);
                if bits(i, 30, 29) != 0 || bit(i, 21) || bit(i, 22) != sf || lsb >= size {
                    return Err(Stop::Unknown(i));
                }
                let (hi, lo) = (self.r(rn) & ones(size), self.r(bits(i, 20, 16)) & ones(size));
                let v = if lsb == 0 { lo } else { lo >> lsb | hi << (size - lsb) };
                self.set_sf(rd, v, sf);
            }
            _ => return Err(Stop::Unknown(i)),
        }
        Ok(())
    }

    fn branch(&mut self, i: u32, mem: &mut Memory) -> Result<u64, Stop> {
        let next = self.pc.wrapping_add(4);
        let jump = |yes: bool, off: u32, n: u32| if yes { self.pc.wrapping_add(sext((off as u64) << 2, n)) } else { next };
        Ok(match bits(i, 30, 29) {
            0 => {
                let to = jump(true, bits(i, 25, 0), 28);
                if bit(i, 31) {
                    self.x[30] = next;
                }
                to
            }
            1 if !bit(i, 25) => {
                let v = self.r(bits(i, 4, 0));
                let zero = if bit(i, 31) { v == 0 } else { v as u32 == 0 };
                jump(zero != bit(i, 24), bits(i, 23, 5), 21)
            }
            1 => {
                let n = bits(i, 23, 19) | (i >> 31) << 5;
                jump((self.r(bits(i, 4, 0)) >> n & 1 != 0) == bit(i, 24), bits(i, 18, 5), 16)
            }
            2 if i >> 24 == 0x54 && !bit(i, 4) => jump(self.cond(bits(i, 3, 0)), bits(i, 23, 5), 21),
            2 if i & 0xFFE0_001F == 0xD400_0001 => return Err(Stop::Svc(bits(i, 20, 5) as u16)),
            2 if i & 0xFFE0_001F == 0xD420_0000 => return Err(Stop::Breakpoint(bits(i, 20, 5) as u16)),
            2 if i & 0xFFC0_0000 == 0xD500_0000 => {
                self.system(i, mem)?;
                next
            }
            2 if i & 0xFF9F_FC1F == 0xD61F_0000 && bits(i, 22, 21) != 3 => {
                let to = self.r(bits(i, 9, 5));
                if bits(i, 22, 21) == 1 {
                    self.x[30] = next;
                }
                to
            }
            _ => return Err(Stop::Unknown(i)),
        })
    }

    fn system(&mut self, i: u32, mem: &mut Memory) -> Result<(), Stop> {
        let rt = bits(i, 4, 0);
        if i & 0xFFFF_F01F == 0xD503_201F {
            return Ok(()); // NOP, YIELD, WFE, ...
        }
        if i & 0xFFFF_F01F == 0xD503_301F {
            if bits(i, 7, 5) == 2 {
                self.clear_exclusive();
            }
            return Ok(()); // DSB, DMB, ISB: één thread, dus alles is al op volgorde
        }
        let reg = bits(i, 20, 5);
        const fn sr(op0: u32, op1: u32, crn: u32, crm: u32, op2: u32) -> u32 {
            (op0 & 1) << 14 | 1 << 15 | op1 << 11 | crn << 7 | crm << 3 | op2
        }
        const NZCV: u32 = sr(3, 3, 4, 2, 0);
        const FPCR: u32 = sr(3, 3, 4, 4, 0);
        const FPSR: u32 = sr(3, 3, 4, 4, 1);
        const TPIDR: u32 = sr(3, 3, 13, 0, 2);
        const TPIDRRO: u32 = sr(3, 3, 13, 0, 3);
        const CTR: u32 = sr(3, 3, 0, 0, 1);
        const DCZID: u32 = sr(3, 3, 0, 0, 7);
        const CNTFRQ: u32 = sr(3, 3, 14, 0, 0);
        const CNTPCT: u32 = sr(3, 3, 14, 0, 1);
        const CNTVCT: u32 = sr(3, 3, 14, 0, 2);
        if i >> 20 == 0xD53 {
            let v = match reg {
                NZCV => ((self.n as u64) << 3 | (self.z as u64) << 2 | (self.c as u64) << 1 | self.v as u64) << 28,
                FPCR => self.fpcr as u64,
                FPSR => self.fpsr as u64,
                TPIDR => self.tpidr,
                TPIDRRO => self.tpidrro,
                CTR => 0x8444_C004,
                DCZID => 4,
                CNTFRQ => TICKS_PER_SECOND,
                CNTPCT | CNTVCT => self.ticks(),
                _ => return Err(Stop::Unknown(i)),
            };
            self.set(rt, v);
            return Ok(());
        }
        if i >> 20 == 0xD51 {
            let v = self.r(rt);
            match reg {
                NZCV => self.set_nzcv((v >> 28) as u32),
                // Andere afrondingsmodi of flush-to-zero zouden stil verkeerde uitkomsten geven.
                FPCR if v as u32 & 0x07C0_0000 != 0 => return Err(Stop::Unknown(i)),
                FPCR => self.fpcr = v as u32,
                FPSR => self.fpsr = v as u32,
                TPIDR => self.tpidr = v,
                _ => return Err(Stop::Unknown(i)),
            }
            return Ok(());
        }
        match i & 0xFFFF_FFE0 {
            0xD50B_7420 => mem.write(self.r(rt) & !63, &[0; 64])?, // DC ZVA
            // Cachebeheer: er is geen cache om bij te werken.
            0xD50B_7A20 | 0xD50B_7B20 | 0xD50B_7E20 => {}
            0xD50B_7520 => mem.code_changed(self.r(rt)), // IC IVAU
            _ => return Err(Stop::Unknown(i)),
        }
        Ok(())
    }

    pub fn ticks(&self) -> u64 {
        (self.started.elapsed().as_nanos() * TICKS_PER_SECOND as u128 / 1_000_000_000) as u64
    }

    fn load_store(&mut self, i: u32, mem: &mut Memory) -> Result<(), Stop> {
        let (rt, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        let vector = bit(i, 26);
        match bits(i, 29, 28) {
            0 if vector => return self.load_store_structures(i, mem),
            0 => {
                let size = 1u32 << bits(i, 31, 30);
                let (ordered, load, pair, rs) = (bit(i, 23), bit(i, 22), bit(i, 21), bits(i, 20, 16));
                let addr = self.r_sp(rn);
                if bit(i, 24) {
                    return Err(Stop::Unknown(i));
                }
                if ordered {
                    if pair || !bit(i, 15) {
                        return Err(Stop::Unknown(i));
                    }
                    if load {
                        let v = mem.load(addr, size)? as u64;
                        self.set(rt, v);
                    } else {
                        mem.store(addr, size, self.r(rt) as u128)?;
                    }
                    return Ok(());
                }
                if pair && size < 4 {
                    return Err(Stop::Unknown(i));
                }
                let (rt2, total) = (bits(i, 14, 10), if pair { size * 2 } else { size });
                if load {
                    let v = mem.load(addr, total)?;
                    (self.exclusive, self.exclusive_size) = (addr, total);
                    if pair {
                        self.set(rt, v as u64 & ones(size * 8));
                        self.set(rt2, (v >> (size * 8)) as u64);
                    } else {
                        self.set(rt, v as u64);
                    }
                } else {
                    let ok = (self.exclusive, self.exclusive_size) == (addr, total);
                    self.clear_exclusive();
                    if ok {
                        let mut v = self.r(rt) as u128;
                        if pair {
                            v = (v & ones(size * 8) as u128) | (self.r(rt2) as u128) << (size * 8);
                        }
                        mem.store(addr, total, v)?;
                    }
                    self.set(rs, !ok as u64);
                }
            }
            1 => {
                // LDR (literal)
                if bit(i, 24) {
                    return Err(Stop::Unknown(i));
                }
                let addr = self.pc.wrapping_add(sext((bits(i, 23, 5) as u64) << 2, 21));
                let opc = bits(i, 31, 30);
                if vector {
                    if opc == 3 {
                        return Err(Stop::Unknown(i));
                    }
                    self.q[rt as usize] = mem.load(addr, 4 << opc)?;
                } else {
                    match opc {
                        0 => { let v = mem.load(addr, 4)? as u64; self.set(rt, v) }
                        1 => { let v = mem.load(addr, 8)? as u64; self.set(rt, v) }
                        2 => { let v = mem.load(addr, 4)? as u64; self.set(rt, sext(v, 32)) }
                        _ => {}
                    }
                }
            }
            2 => {
                // LDP/STP
                let (opc, mode, load, rt2) = (bits(i, 31, 30), bits(i, 24, 23), bit(i, 22), bits(i, 14, 10));
                let size = if vector { 4u32 << opc } else { 4 << (opc >> 1) };
                let signed = !vector && opc == 1;
                if opc == 3 || (signed && (!load || mode == 0)) {
                    return Err(Stop::Unknown(i));
                }
                let base = self.r_sp(rn);
                let moved = base.wrapping_add(sext(bits(i, 21, 15) as u64, 7).wrapping_mul(size as u64));
                let addr = if mode == 1 { base } else { moved };
                let second = addr.wrapping_add(size as u64);
                if load {
                    let (a, b) = (mem.load(addr, size)?, mem.load(second, size)?);
                    if vector {
                        self.q[rt as usize] = a;
                        self.q[rt2 as usize] = b;
                    } else {
                        let f = |v: u128| if signed { sext(v as u64, 32) } else { v as u64 };
                        self.set(rt, f(a));
                        self.set(rt2, f(b));
                    }
                } else {
                    let (a, b) = if vector { (self.q[rt as usize], self.q[rt2 as usize]) } else { (self.r(rt) as u128, self.r(rt2) as u128) };
                    mem.store(addr, size, a)?;
                    mem.store(second, size, b)?;
                }
                if mode & 1 != 0 {
                    self.set_sp(rn, moved);
                }
            }
            _ => {
                let (mut scale, opc) = (bits(i, 31, 30), bits(i, 23, 22));
                if vector && opc & 2 != 0 {
                    if scale != 0 {
                        return Err(Stop::Unknown(i));
                    }
                    scale = 4;
                }
                let base = self.r_sp(rn);
                let (mut addr, mut writeback) = (base, None);
                if bit(i, 24) {
                    addr = base.wrapping_add((bits(i, 21, 10) as u64) << scale);
                } else if bit(i, 21) {
                    let option = bits(i, 15, 13);
                    if bits(i, 11, 10) != 2 || option & 2 == 0 {
                        return Err(Stop::Unknown(i));
                    }
                    addr = base.wrapping_add(self.extended(bits(i, 20, 16), option, if bit(i, 12) { scale } else { 0 }));
                } else {
                    let moved = base.wrapping_add(sext(bits(i, 20, 12) as u64, 9));
                    match bits(i, 11, 10) {
                        1 => writeback = Some(moved),
                        3 => (addr, writeback) = (moved, Some(moved)),
                        _ => addr = moved,
                    }
                }
                let size = 1u32 << scale;
                if vector {
                    if opc & 1 != 0 {
                        self.q[rt as usize] = mem.load(addr, size)?;
                    } else {
                        mem.store(addr, size, self.q[rt as usize])?;
                    }
                } else if opc == 0 {
                    mem.store(addr, size, self.r(rt) as u128)?;
                } else if opc == 1 {
                    let v = mem.load(addr, size)? as u64;
                    self.set(rt, v);
                } else if scale == 3 {
                    if opc == 3 || writeback.is_some() {
                        return Err(Stop::Unknown(i));
                    }
                    return Ok(()); // PRFM: alleen een hint
                } else {
                    if scale == 2 && opc == 3 {
                        return Err(Stop::Unknown(i));
                    }
                    let v = sext(mem.load(addr, size)? as u64, size * 8);
                    self.set_sf(rt, v, opc == 2);
                }
                if let Some(v) = writeback {
                    self.set_sp(rn, v);
                }
            }
        }
        Ok(())
    }

    /// LD1..LD4 / ST1..ST4, ook per element en LD1R.
    fn load_store_structures(&mut self, i: u32, mem: &mut Memory) -> Result<(), Stop> {
        let (rt, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (q, single, post, load, size) = (bit(i, 30), bit(i, 24), bit(i, 23), bit(i, 22), bits(i, 11, 10));
        if bit(i, 31) || (!post && rm != 0) || (!single && bit(i, 21)) {
            return Err(Stop::Unknown(i));
        }
        let base = self.r_sp(rn);
        let mut addr = base;
        let reg = |k: u32| ((rt + k) % 32) as usize;
        if !single {
            let (repeat, elems) = match bits(i, 15, 12) {
                0b0000 => (1, 4),
                0b0010 => (4, 1),
                0b0100 => (1, 3),
                0b0110 => (3, 1),
                0b0111 => (1, 1),
                0b1000 => (1, 2),
                0b1010 => (2, 1),
                _ => return Err(Stop::Unknown(i)),
            };
            if size == 3 && !q && elems > 1 {
                return Err(Stop::Unknown(i));
            }
            let (bytes, lanes) = (1u32 << size, (if q { 16 } else { 8 }) >> size);
            if load {
                for k in 0..repeat * elems {
                    self.q[reg(k)] = 0;
                }
            }
            for r in 0..repeat {
                for lane in 0..lanes {
                    for s in 0..elems {
                        let (reg, shift) = (reg(r + s), lane * bytes * 8);
                        if load {
                            self.q[reg] |= mem.load(addr, bytes)? << shift;
                        } else {
                            mem.store(addr, bytes, self.q[reg] >> shift)?;
                        }
                        addr = addr.wrapping_add(bytes as u64);
                    }
                }
            }
        } else {
            let (scale, s) = (bits(i, 15, 14), bit(i, 12));
            let elems = (bits(i, 13, 13) << 1 | bits(i, 21, 21)) + 1;
            let index = (q as u32) << 3 | (s as u32) << 2 | size;
            if scale == 3 {
                if !load || s {
                    return Err(Stop::Unknown(i));
                }
                let bytes = 1u32 << size;
                for k in 0..elems {
                    let v = mem.load(addr, bytes)?;
                    let mut out = 0;
                    for lane in 0..(if q { 16 } else { 8 }) / bytes {
                        out |= v << (lane * bytes * 8);
                    }
                    self.q[reg(k)] = out;
                    addr = addr.wrapping_add(bytes as u64);
                }
            } else {
                let (bytes, lane) = match scale {
                    0 => (1u32, index),
                    1 if size & 1 == 0 => (2, index >> 1),
                    2 if size == 0 => (4, index >> 2),
                    2 if size == 1 && !s => (8, index >> 3),
                    _ => return Err(Stop::Unknown(i)),
                };
                let shift = lane * bytes * 8;
                for k in 0..elems {
                    let r = reg(k);
                    if load {
                        let v = mem.load(addr, bytes)?;
                        self.q[r] = self.q[r] & !((ones(bytes * 8) as u128) << shift) | v << shift;
                    } else {
                        mem.store(addr, bytes, self.q[r] >> shift)?;
                    }
                    addr = addr.wrapping_add(bytes as u64);
                }
            }
        }
        if post {
            self.set_sp(rn, if rm == 31 { addr } else { base.wrapping_add(self.r(rm)) });
        }
        Ok(())
    }

    fn dp_reg(&mut self, i: u32) -> Result<(), Stop> {
        let (sf, rd, rn, rm) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let size = if sf { 64 } else { 32 };
        let amount = bits(i, 15, 10);
        if !bit(i, 28) {
            if !bit(i, 24) {
                if !sf && amount >= 32 {
                    return Err(Stop::Unknown(i));
                }
                let mut b = self.shifted(rm, bits(i, 23, 22), amount, sf);
                if bit(i, 21) {
                    b = !b;
                }
                let a = self.r(rn);
                let v = match bits(i, 30, 29) {
                    0 | 3 => a & b,
                    1 => a | b,
                    _ => a ^ b,
                } & ones(size);
                if bits(i, 30, 29) == 3 {
                    self.logic_flags(v, sf);
                }
                self.set(rd, v);
                return Ok(());
            }
            let (sub, flags) = (bit(i, 30), bit(i, 29));
            let (a, b) = if bit(i, 21) {
                if bits(i, 23, 22) != 0 || bits(i, 12, 10) > 4 {
                    return Err(Stop::Unknown(i));
                }
                (self.r_sp(rn), self.extended(rm, bits(i, 15, 13), bits(i, 12, 10)))
            } else {
                if bits(i, 23, 22) == 3 || (!sf && amount >= 32) {
                    return Err(Stop::Unknown(i));
                }
                (self.r(rn), self.shifted(rm, bits(i, 23, 22), amount, sf))
            };
            let v = self.add(a, if sub { !b } else { b }, sub, sf, flags);
            if bit(i, 21) && !flags { self.set_sp(rd, v) } else { self.set(rd, v) }
            return Ok(());
        }
        if bit(i, 24) {
            return self.multiply(i);
        }
        let (op, s) = (bit(i, 30), bit(i, 29));
        match bits(i, 23, 21) {
            0 if amount == 0 => {
                let b = self.r(rm);
                let v = self.add(self.r(rn), if op { !b } else { b }, self.c, sf, s);
                self.set(rd, v);
            }
            2 if s && !bit(i, 10) && !bit(i, 4) => {
                if self.cond(bits(i, 15, 12)) {
                    let b = if bit(i, 11) { rm as u64 } else { self.r(rm) };
                    self.add(self.r(rn), if op { !b } else { b }, op, sf, true);
                } else {
                    self.set_nzcv(bits(i, 3, 0));
                }
            }
            4 if !s && !bit(i, 11) => {
                let v = if self.cond(bits(i, 15, 12)) {
                    self.r(rn)
                } else {
                    let b = self.r(rm);
                    let b = if op { !b } else { b };
                    b.wrapping_add(bit(i, 10) as u64)
                };
                self.set_sf(rd, v, sf);
            }
            6 if !s && op => {
                if rm != 0 {
                    return Err(Stop::Unknown(i));
                }
                let a = self.r(rn) & ones(size);
                let v = match (amount, sf) {
                    (0, _) => a.reverse_bits() >> (64 - size),
                    (1, _) => (a & 0x00FF_00FF_00FF_00FF) << 8 | a >> 8 & 0x00FF_00FF_00FF_00FF,
                    (2, _) => (a as u32).swap_bytes() as u64 | (((a >> 32) as u32).swap_bytes() as u64) << 32,
                    (3, true) => a.swap_bytes(),
                    (4, _) => (a.leading_zeros() - (64 - size)) as u64,
                    (5, _) => {
                        let s = sext(a, size);
                        ((s ^ (s as i64 >> 63) as u64).leading_zeros() - (64 - size)) as u64 - 1
                    }
                    _ => return Err(Stop::Unknown(i)),
                };
                self.set(rd, v);
            }
            6 if !s => {
                let (a, b) = (self.r(rn) & ones(size), self.r(rm) & ones(size));
                let by = (b % size as u64) as u32;
                let v = match amount {
                    2 => a.checked_div(b).unwrap_or(0),
                    3 if b == 0 => 0,
                    3 => (sext(a, size) as i64).wrapping_div(sext(b, size) as i64) as u64,
                    8 => a << by,
                    9 => a >> by,
                    10 => (sext(a, size) as i64 >> by) as u64,
                    11 => ror(a, by, size),
                    16..=23 if sf == (amount & 3 == 3) => {
                        let poly = if amount & 4 != 0 { 0x82F6_3B78 } else { 0xEDB8_8320 };
                        let mut crc = a as u32;
                        for byte in &self.r(rm).to_le_bytes()[..1 << (amount & 3)] {
                            crc ^= *byte as u32;
                            for _ in 0..8 {
                                crc = crc >> 1 ^ if crc & 1 != 0 { poly } else { 0 };
                            }
                        }
                        crc as u64
                    }
                    _ => return Err(Stop::Unknown(i)),
                };
                self.set_sf(rd, v, sf);
            }
            _ => return Err(Stop::Unknown(i)),
        }
        Ok(())
    }

    fn multiply(&mut self, i: u32) -> Result<(), Stop> {
        let (sf, sub) = (bit(i, 31), bit(i, 15));
        let (a, b, c) = (self.r(bits(i, 9, 5)), self.r(bits(i, 20, 16)), self.r(bits(i, 14, 10)));
        let acc = |p: u64| if sub { c.wrapping_sub(p) } else { c.wrapping_add(p) };
        let v = match (bits(i, 30, 29), bits(i, 23, 21), sf) {
            (0, 0, _) => acc(a.wrapping_mul(b)),
            (0, 1, true) => acc((a as i32 as i64).wrapping_mul(b as i32 as i64) as u64),
            (0, 5, true) => acc((a as u32 as u64).wrapping_mul(b as u32 as u64)),
            (0, 2, true) if !sub => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
            (0, 6, true) if !sub => ((a as u128 * b as u128) >> 64) as u64,
            _ => return Err(Stop::Unknown(i)),
        };
        self.set_sf(bits(i, 4, 0), v, sf);
        Ok(())
    }

    pub(super) fn check(&self, cond: u32) -> bool {
        self.cond(cond)
    }

    pub(super) fn float_flags(&mut self, e: u32, a: u64, b: u64) {
        use std::cmp::Ordering::*;
        self.set_nzcv(match fp::cmp(e, a, b) {
            None => 0b0011,
            Some(Equal) => 0b0110,
            Some(Less) => 0b1000,
            Some(Greater) => 0b0010,
        });
    }

    pub(super) fn flags_from(&mut self, nzcv: u32) {
        self.set_nzcv(nzcv);
    }
}
