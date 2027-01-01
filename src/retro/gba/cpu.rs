//! De processor (ARM7TDMI): gewone ARM-code van 32 bits en compacte Thumb-code van 16 bits.

use super::Gba;

const N: u32 = 1 << 31;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;
const V: u32 = 1 << 28;
pub const IRQ_OFF: u32 = 0x80;
const THUMB: u32 = 0x20;

pub struct Cpu {
    /// r15 loopt twee instructies voor, net als in het echt.
    pub r: [u32; 16],
    pub cpsr: u32,
    /// r13 en r14 van de andere standen, op volgorde van `bank`.
    sp_lr: [[u32; 2]; 6],
    /// r8 tot r12, gewoon en in FIQ.
    high: [[u32; 5]; 2],
    spsr: [u32; 6],
    pub pipe: [u32; 2],
    /// Volgt de volgende instructie in het geheugen direct op de vorige toegang?
    seq: bool,
}

fn bank(mode: u32) -> usize {
    match mode & 31 {
        0x11 => 1,
        0x12 => 2,
        0x13 => 3,
        0x17 => 4,
        0x1B => 5,
        _ => 0,
    }
}

impl Cpu {
    /// Zoals het opstartprogramma hem achterlaat.
    pub fn new() -> Self {
        let mut sp_lr = [[0; 2]; 6];
        sp_lr[2][0] = 0x0300_7FA0;
        sp_lr[3][0] = 0x0300_7FE0;
        let mut r = [0; 16];
        r[13] = 0x0300_7F00;
        Self { r, cpsr: 0x1F, sp_lr, high: [[0; 5]; 2], spsr: [0x10; 6], pipe: [0; 2], seq: false }
    }

    pub fn thumb(&self) -> bool {
        self.cpsr & THUMB != 0
    }

    fn set_mode(&mut self, mode: u32) {
        let (old, new) = (bank(self.cpsr), bank(mode));
        if old != new {
            self.sp_lr[old] = [self.r[13], self.r[14]];
            [self.r[13], self.r[14]] = self.sp_lr[new];
            if (old == 1) != (new == 1) {
                self.high[(old == 1) as usize].copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.high[(new == 1) as usize]);
            }
        }
    }

    fn set_cpsr(&mut self, value: u32) {
        self.set_mode(value);
        self.cpsr = value | 0x10;
    }

    fn restore(&mut self) {
        let bank = bank(self.cpsr);
        if bank != 0 {
            self.set_cpsr(self.spsr[bank]);
        }
    }

    fn nz(&mut self, v: u32) {
        self.cpsr = self.cpsr & !(N | Z) | v & N | if v == 0 { Z } else { 0 };
    }

    fn set_flag(&mut self, flag: u32, on: bool) {
        self.cpsr = if on { self.cpsr | flag } else { self.cpsr & !flag };
    }

    fn carry(&self) -> u32 {
        self.cpsr >> 29 & 1
    }

    fn add(&mut self, a: u32, b: u32, carry: u32, flags: bool) -> u32 {
        let wide = a as u64 + b as u64 + carry as u64;
        let r = wide as u32;
        if flags {
            self.nz(r);
            self.set_flag(C, wide >> 32 != 0);
            self.set_flag(V, (a ^ r) & (b ^ r) & N != 0);
        }
        r
    }

    fn condition(&self, cond: u32) -> bool {
        let f = self.cpsr;
        let (n, z, c, v) = (f & N != 0, f & Z != 0, f & C != 0, f & V != 0);
        let yes = match cond >> 1 {
            0 => z,
            1 => c,
            2 => n,
            3 => v,
            4 => c && !z,
            5 => n == v,
            6 => n == v && !z,
            _ => return cond == 14,
        };
        yes != (cond & 1 != 0)
    }

    /// Schuift zoals bij een waarde in de instructie zelf; nul heeft dan een bijzondere betekenis.
    fn shift_fixed(&self, kind: u32, v: u32, n: u32) -> (u32, bool) {
        let carry = self.carry() != 0;
        match (kind, n) {
            (0, 0) => (v, carry),
            (0, _) => (v << n, v >> (32 - n) & 1 != 0),
            (1, 0) => (0, v & N != 0),
            (1, _) => (v >> n, v >> (n - 1) & 1 != 0),
            (2, 0) => ((v as i32 >> 31) as u32, v & N != 0),
            (2, _) => ((v as i32 >> n) as u32, v >> (n - 1) & 1 != 0),
            (_, 0) => (v >> 1 | self.carry() << 31, v & 1 != 0),
            _ => (v.rotate_right(n), v >> (n - 1) & 1 != 0),
        }
    }

    /// Schuift zo ver als een register zegt.
    fn shift_by(&self, kind: u32, v: u32, n: u32) -> (u32, bool) {
        match (kind, n) {
            (_, 0) => (v, self.carry() != 0),
            (3, n) if n & 31 == 0 => (v, v & N != 0),
            (3, n) => self.shift_fixed(3, v, n & 31),
            (_, 1..=31) => self.shift_fixed(kind, v, n),
            (0, 32) => (0, v & 1 != 0),
            (1, 32) => (0, v & N != 0),
            (2, _) => ((v as i32 >> 31) as u32, v & N != 0),
            _ => (0, false),
        }
    }
}

/// Hoeveel stappen de vermenigvuldiger nodig heeft.
fn mul_cycles(v: u32, signed: bool) -> u32 {
    let v = if signed && v & N != 0 { !v } else { v };
    match v {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFF_FFFF => 3,
        _ => 4,
    }
}

impl Gba {
    /// Gaat verder op een ander adres en vult de twee instructies vooruit.
    pub fn jump(&mut self, to: u32) {
        self.jumping = true;
        if self.cpu.thumb() {
            let to = to & !1;
            self.cpu.pipe = [self.fetch(to, 2, false), self.fetch(to + 2, 2, true)];
            self.cpu.r[15] = to + 2;
        } else {
            let to = to & !3;
            self.cpu.pipe = [self.fetch(to, 4, false), self.fetch(to + 4, 4, true)];
            self.cpu.r[15] = to + 4;
        }
        self.cpu.seq = true;
        self.jumping = false;
    }

    fn set_reg(&mut self, i: usize, v: u32) {
        self.cpu.r[i] = v;
        if i == 15 {
            self.jump(v);
        }
    }

    fn interrupt(&mut self) {
        let (cpsr, lr) = (self.cpu.cpsr, self.cpu.r[15] + if self.cpu.thumb() { 2 } else { 0 });
        self.cpu.set_cpsr(cpsr & !0x3F | 0x12 | IRQ_OFF);
        self.cpu.spsr[2] = cpsr;
        self.cpu.r[14] = lr;
        self.jump(0x18);
    }

    pub fn step(&mut self) {
        if self.irq_ready && self.cpu.cpsr & IRQ_OFF == 0 {
            return self.interrupt();
        }
        let op = self.cpu.pipe[0];
        self.cpu.pipe[0] = self.cpu.pipe[1];
        let seq = std::mem::replace(&mut self.cpu.seq, true);
        if self.cpu.thumb() {
            self.cpu.r[15] = self.cpu.r[15].wrapping_add(2);
            self.cpu.pipe[1] = self.fetch(self.cpu.r[15], 2, seq);
            self.thumb(op);
        } else {
            self.cpu.r[15] = self.cpu.r[15].wrapping_add(4);
            self.cpu.pipe[1] = self.fetch(self.cpu.r[15], 4, seq);
            if op >> 28 == 14 || self.cpu.condition(op >> 28) {
                self.arm(op);
            }
        }
    }

    // ---- geheugen ----

    fn load(&mut self, at: u32) -> u32 {
        self.cpu.seq = false;
        let v = self.read32(at, false).rotate_right((at & 3) * 8);
        self.idle(1);
        v
    }

    fn load_half(&mut self, at: u32) -> u32 {
        self.cpu.seq = false;
        let v = (self.read16(at, false) as u32).rotate_right((at & 1) * 8);
        self.idle(1);
        v
    }

    fn load_byte(&mut self, at: u32) -> u32 {
        self.cpu.seq = false;
        let v = self.read8(at) as u32;
        self.idle(1);
        v
    }

    fn load_signed(&mut self, at: u32, half: bool) -> u32 {
        if half && at & 1 == 0 {
            self.load_half(at) as i16 as u32
        } else {
            self.load_byte(at) as i8 as u32
        }
    }

    fn store(&mut self, at: u32, v: u32) {
        self.cpu.seq = false;
        self.write32(at, v, false);
    }

    fn store_half(&mut self, at: u32, v: u32) {
        self.cpu.seq = false;
        self.write16(at, v as u16, false);
    }

    fn store_byte(&mut self, at: u32, v: u32) {
        self.cpu.seq = false;
        self.write8(at, v as u8);
    }

    // ---- ARM ----

    fn arm(&mut self, op: u32) {
        let rn = (op >> 16 & 15) as usize;
        match op >> 25 & 7 {
            0 if op & 0x0FFF_FFF0 == 0x012F_FF10 => {
                let to = self.cpu.r[op as usize & 15];
                self.cpu.set_flag(THUMB, to & 1 != 0);
                self.jump(to);
            }
            0 if op & 0x90 == 0x90 => match op >> 5 & 3 {
                0 if op & 0x0FC0_0000 == 0 => self.multiply(op),
                0 if op & 0x0F80_0000 == 0x0080_0000 => self.multiply_long(op),
                0 => {
                    let (at, v) = (self.cpu.r[rn], self.cpu.r[op as usize & 15]);
                    let old = if op & 1 << 22 != 0 {
                        let old = self.load_byte(at);
                        self.store_byte(at, v);
                        old
                    } else {
                        let old = self.load(at);
                        self.store(at, v);
                        old
                    };
                    self.set_reg((op >> 12 & 15) as usize, old);
                }
                _ => {
                    let offset = if op & 1 << 22 != 0 { op >> 4 & 0xF0 | op & 15 } else { self.cpu.r[op as usize & 15] };
                    self.transfer(op, offset, |gba, at, rd| match (op >> 20 & 1, op >> 5 & 3) {
                        (0, _) => {
                            let v = gba.stored(rd);
                            gba.store_half(at, v);
                            None
                        }
                        (_, 1) => Some(gba.load_half(at)),
                        (_, kind) => Some(gba.load_signed(at, kind == 3)),
                    });
                }
            },
            0 | 1 if op & 0x0190_0000 == 0x0100_0000 => self.status(op),
            0 | 1 => self.data(op),
            2 | 3 => {
                let offset = if op & 1 << 25 != 0 {
                    self.cpu.shift_fixed(op >> 5 & 3, self.cpu.r[op as usize & 15], op >> 7 & 31).0
                } else {
                    op & 0xFFF
                };
                self.transfer(op, offset, |gba, at, rd| match (op >> 20 & 1 != 0, op >> 22 & 1 != 0) {
                    (true, true) => Some(gba.load_byte(at)),
                    (true, false) => Some(gba.load(at)),
                    (false, byte) => {
                        let v = gba.stored(rd);
                        if byte { gba.store_byte(at, v) } else { gba.store(at, v) }
                        None
                    }
                });
            }
            4 => self.block(op),
            5 => {
                let to = self.cpu.r[15].wrapping_add(((op << 8) as i32 >> 6) as u32);
                if op & 1 << 24 != 0 {
                    self.cpu.r[14] = self.cpu.r[15] - 4;
                }
                self.jump(to);
            }
            7 if op & 1 << 24 != 0 => self.bios_call((op >> 16) as u8),
            _ => {}
        }
    }

    /// r15 is bij opslaan nog een instructie verder.
    fn stored(&self, i: usize) -> u32 {
        self.cpu.r[i].wrapping_add(if i != 15 { 0 } else if self.cpu.thumb() { 2 } else { 4 })
    }

    fn transfer(&mut self, op: u32, offset: u32, access: impl FnOnce(&mut Self, u32, usize) -> Option<u32>) {
        let (rn, rd) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let base = self.cpu.r[rn];
        let moved = if op & 1 << 23 != 0 { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let before = op & 1 << 24 != 0;
        let loaded = access(self, if before { moved } else { base }, rd);
        if (!before || op & 1 << 21 != 0) && !(loaded.is_some() && rn == rd) {
            self.set_reg(rn, moved);
        }
        if let Some(v) = loaded {
            self.set_reg(rd, v);
        }
    }

    fn multiply(&mut self, op: u32) {
        let r = &self.cpu.r;
        let (rd, by) = ((op >> 16 & 15) as usize, r[(op >> 8 & 15) as usize]);
        let (mut v, mut time) = (r[op as usize & 15].wrapping_mul(by), mul_cycles(by, true));
        if op & 1 << 21 != 0 {
            v = v.wrapping_add(r[(op >> 12 & 15) as usize]);
            time += 1;
        }
        self.idle(time);
        self.cpu.seq = false;
        if op & 1 << 20 != 0 {
            self.cpu.nz(v);
        }
        self.set_reg(rd, v);
    }

    fn multiply_long(&mut self, op: u32) {
        let r = &self.cpu.r;
        let (hi, lo) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize);
        let (a, b, signed) = (r[op as usize & 15], r[(op >> 8 & 15) as usize], op & 1 << 22 != 0);
        let mut v = if signed { (a as i32 as i64 * b as i32 as i64) as u64 } else { a as u64 * b as u64 };
        let mut time = mul_cycles(b, signed) + 1;
        if op & 1 << 21 != 0 {
            v = v.wrapping_add((r[hi] as u64) << 32 | r[lo] as u64);
            time += 1;
        }
        self.idle(time);
        self.cpu.seq = false;
        if op & 1 << 20 != 0 {
            self.cpu.nz((v >> 32) as u32 | (v as u32 != 0) as u32);
            self.cpu.set_flag(N, v >> 63 != 0);
        }
        self.set_reg(lo, v as u32);
        self.set_reg(hi, (v >> 32) as u32);
    }

    /// MRS en MSR: de vlaggen en de stand van de processor lezen en schrijven.
    fn status(&mut self, op: u32) {
        let saved = op & 1 << 22 != 0;
        let bank = bank(self.cpu.cpsr);
        if op & 1 << 21 == 0 {
            let v = if saved && bank != 0 { self.cpu.spsr[bank] } else { self.cpu.cpsr };
            return self.set_reg((op >> 12 & 15) as usize, v);
        }
        let v = if op & 1 << 25 != 0 { (op & 0xFF).rotate_right(op >> 7 & 30) } else { self.cpu.r[op as usize & 15] };
        let mut mask = (0..4).filter(|i| op >> (16 + i) & 1 != 0).fold(0, |m, i| m | 0xFF << (i * 8));
        if saved {
            if bank != 0 {
                self.cpu.spsr[bank] = self.cpu.spsr[bank] & !mask | v & mask;
            }
            return;
        }
        if self.cpu.cpsr & 31 == 0x10 {
            mask &= 0xF000_0000;
        }
        // De T-bit wisselt alleen met BX.
        mask &= !THUMB;
        self.cpu.set_cpsr(self.cpu.cpsr & !mask | v & mask);
    }

    fn data(&mut self, op: u32) {
        let (rn, rd, flags) = ((op >> 16 & 15) as usize, (op >> 12 & 15) as usize, op & 1 << 20 != 0);
        let mut a = self.cpu.r[rn];
        let (b, out) = if op & 1 << 25 != 0 {
            let turn = op >> 7 & 30;
            let v = (op & 0xFF).rotate_right(turn);
            (v, if turn == 0 { self.cpu.carry() != 0 } else { v & N != 0 })
        } else {
            let rm = op as usize & 15;
            let mut v = self.cpu.r[rm];
            if op & 16 != 0 {
                // Dit kost een tik extra, en dan is r15 alweer een instructie verder.
                self.idle(1);
                v = v.wrapping_add(if rm == 15 { 4 } else { 0 });
                a = a.wrapping_add(if rn == 15 { 4 } else { 0 });
                self.cpu.shift_by(op >> 5 & 3, v, self.cpu.r[(op >> 8 & 15) as usize] & 0xFF)
            } else {
                self.cpu.shift_fixed(op >> 5 & 3, v, op >> 7 & 31)
            }
        };
        let kind = op >> 21 & 15;
        let carry = self.cpu.carry();
        let c = &mut self.cpu;
        let v = match kind {
            0 | 8 => a & b,
            1 | 9 => a ^ b,
            2 | 10 => c.add(a, !b, 1, flags),
            3 => c.add(b, !a, 1, flags),
            4 | 11 => c.add(a, b, 0, flags),
            5 => c.add(a, b, carry, flags),
            6 => c.add(a, !b, carry, flags),
            7 => c.add(b, !a, carry, flags),
            12 => a | b,
            13 => b,
            14 => a & !b,
            _ => !b,
        };
        if flags && matches!(kind, 0 | 1 | 8 | 9 | 12..=15) {
            c.nz(v);
            c.set_flag(C, out);
        }
        if flags && rd == 15 {
            c.restore();
        }
        if !(8..12).contains(&kind) {
            self.set_reg(rd, v);
        }
    }

    fn block(&mut self, op: u32) {
        let (rn, mut list) = ((op >> 16 & 15) as usize, op & 0xFFFF);
        let (load, back, user, up, before) = (op & 1 << 20 != 0, op & 1 << 21 != 0, op & 1 << 22 != 0, op & 1 << 23 != 0, op & 1 << 24 != 0);
        let base = self.cpu.r[rn];
        let mut size = list.count_ones() * 4;
        if list == 0 {
            (list, size) = (1 << 15, 0x40);
        }
        let end = if up { base.wrapping_add(size) } else { base.wrapping_sub(size) };
        let mut at = if up { base } else { end };
        if before == up {
            at = at.wrapping_add(4);
        }
        let cpsr = self.cpu.cpsr;
        // Met ^ gaat het om de gewone registers, behalve als r15 wordt geladen.
        let swap = user && !(load && list & 1 << 15 != 0);
        if swap {
            self.cpu.set_cpsr(cpsr | 0x1F);
        }
        self.cpu.seq = false;
        let mut first = true;
        let mut jump = None;
        for i in (0..16).filter(|i| list >> i & 1 != 0) {
            if load {
                let v = self.read32(at, !first);
                if first && back {
                    self.cpu.r[rn] = end;
                }
                if i == 15 { jump = Some(v) } else { self.cpu.r[i] = v }
            } else {
                let v = self.stored(i);
                self.write32(at, v, !first);
                if first && back {
                    self.cpu.r[rn] = end;
                }
            }
            first = false;
            at = at.wrapping_add(4);
        }
        if load {
            self.idle(1);
        }
        if swap {
            self.cpu.set_cpsr(cpsr);
        }
        if let Some(to) = jump {
            if user {
                self.cpu.restore();
            }
            self.set_reg(15, to);
        }
    }

    // ---- Thumb ----

    fn thumb(&mut self, op: u32) {
        let (rd, rs, rn) = ((op & 7) as usize, (op >> 3 & 7) as usize, (op >> 6 & 7) as usize);
        let wide = (op >> 8 & 7) as usize;
        match op >> 11 {
            kind @ 0..=2 => {
                let (v, out) = self.cpu.shift_fixed(kind, self.cpu.r[rs], op >> 6 & 31);
                self.cpu.r[rd] = v;
                self.cpu.nz(v);
                self.cpu.set_flag(C, out);
            }
            3 => {
                let b = if op & 1 << 10 != 0 { rn as u32 } else { self.cpu.r[rn] };
                let a = self.cpu.r[rs];
                self.cpu.r[rd] = if op & 1 << 9 != 0 { self.cpu.add(a, !b, 1, true) } else { self.cpu.add(a, b, 0, true) };
            }
            kind @ 4..=7 => {
                let (a, b) = (self.cpu.r[wide], op & 0xFF);
                match kind {
                    4 => {
                        self.cpu.r[wide] = b;
                        self.cpu.nz(b);
                    }
                    5 => drop(self.cpu.add(a, !b, 1, true)),
                    6 => self.cpu.r[wide] = self.cpu.add(a, b, 0, true),
                    _ => self.cpu.r[wide] = self.cpu.add(a, !b, 1, true),
                }
            }
            8 if op & 1 << 10 == 0 => self.thumb_alu(op),
            8 => {
                let (rd, rs) = (rd | (op >> 4 & 8) as usize, (op >> 3 & 15) as usize);
                let (a, b) = (self.cpu.r[rd], self.cpu.r[rs]);
                match op >> 8 & 3 {
                    0 => self.set_reg(rd, a.wrapping_add(b)),
                    1 => drop(self.cpu.add(a, !b, 1, true)),
                    2 => self.set_reg(rd, b),
                    _ => {
                        self.cpu.set_flag(THUMB, b & 1 != 0);
                        self.jump(b);
                    }
                }
            }
            9 => self.cpu.r[wide] = self.load((self.cpu.r[15] & !2).wrapping_add((op & 0xFF) * 4)),
            10 | 11 => {
                let (at, v) = (self.cpu.r[rs].wrapping_add(self.cpu.r[rn]), self.cpu.r[rd]);
                match op >> 9 & 7 {
                    0 => self.store(at, v),
                    1 => self.store_half(at, v),
                    2 => self.store_byte(at, v),
                    3 => self.cpu.r[rd] = self.load_signed(at, false),
                    4 => self.cpu.r[rd] = self.load(at),
                    5 => self.cpu.r[rd] = self.load_half(at),
                    6 => self.cpu.r[rd] = self.load_byte(at),
                    _ => self.cpu.r[rd] = self.load_signed(at, true),
                }
            }
            kind @ 12..=17 => {
                let (base, offset, v) = (self.cpu.r[rs], op >> 6 & 31, self.cpu.r[rd]);
                match kind {
                    12 => self.store(base.wrapping_add(offset * 4), v),
                    13 => self.cpu.r[rd] = self.load(base.wrapping_add(offset * 4)),
                    14 => self.store_byte(base.wrapping_add(offset), v),
                    15 => self.cpu.r[rd] = self.load_byte(base.wrapping_add(offset)),
                    16 => self.store_half(base.wrapping_add(offset * 2), v),
                    _ => self.cpu.r[rd] = self.load_half(base.wrapping_add(offset * 2)),
                }
            }
            18 => self.store(self.cpu.r[13].wrapping_add((op & 0xFF) * 4), self.cpu.r[wide]),
            19 => self.cpu.r[wide] = self.load(self.cpu.r[13].wrapping_add((op & 0xFF) * 4)),
            20 => self.cpu.r[wide] = (self.cpu.r[15] & !2).wrapping_add((op & 0xFF) * 4),
            21 => self.cpu.r[wide] = self.cpu.r[13].wrapping_add((op & 0xFF) * 4),
            22 | 23 if op >> 8 & 15 == 0 => {
                let n = (op & 0x7F) * 4;
                let sp = self.cpu.r[13];
                self.cpu.r[13] = if op & 0x80 != 0 { sp.wrapping_sub(n) } else { sp.wrapping_add(n) };
            }
            // PUSH en POP zijn een blok met r13 als basis.
            22 if op >> 9 & 3 == 2 => self.block(0x0920_0000 | 13 << 16 | op & 0xFF | (op >> 8 & 1) << 14),
            23 if op >> 9 & 3 == 2 => self.block(0x08B0_0000 | 13 << 16 | op & 0xFF | (op >> 8 & 1) << 15),
            24 => self.block(0x08A0_0000 | (wide as u32) << 16 | op & 0xFF),
            25 => self.block(0x08B0_0000 | (wide as u32) << 16 | op & 0xFF),
            26 | 27 => match op >> 8 & 15 {
                15 => self.bios_call(op as u8),
                14 => {}
                cond => {
                    if self.cpu.condition(cond) {
                        self.jump(self.cpu.r[15].wrapping_add((op as i8 as i32 * 2) as u32));
                    }
                }
            },
            28 => self.jump(self.cpu.r[15].wrapping_add(((op << 21) as i32 >> 20) as u32)),
            30 => self.cpu.r[14] = self.cpu.r[15].wrapping_add(((op << 21) as i32 >> 9) as u32),
            31 => {
                let to = self.cpu.r[14].wrapping_add((op & 0x7FF) * 2);
                self.cpu.r[14] = (self.cpu.r[15] - 2) | 1;
                self.jump(to);
            }
            _ => {}
        }
    }

    fn thumb_alu(&mut self, op: u32) {
        let (rd, rs) = ((op & 7) as usize, (op >> 3 & 7) as usize);
        let (a, b, carry) = (self.cpu.r[rd], self.cpu.r[rs], self.cpu.carry());
        let kind = op >> 6 & 15;
        let c = &mut self.cpu;
        let v = match kind {
            0 | 8 => a & b,
            1 => a ^ b,
            2 | 3 | 4 | 7 => {
                let (v, out) = c.shift_by([0, 0, 0, 1, 2, 0, 0, 3][kind as usize], a, b & 0xFF);
                c.set_flag(C, out);
                self.idle(1);
                v
            }
            5 => c.add(a, b, carry, true),
            6 => c.add(a, !b, carry, true),
            9 => c.add(0, !b, 1, true),
            10 => c.add(a, !b, 1, true),
            11 => c.add(a, b, 0, true),
            12 => a | b,
            13 => {
                self.idle(mul_cycles(a, true));
                self.cpu.seq = false;
                a.wrapping_mul(b)
            }
            14 => a & !b,
            _ => !b,
        };
        self.cpu.nz(v);
        if !matches!(kind, 8 | 10 | 11) {
            self.cpu.r[rd] = v;
        }
    }
}
