//! De processor (SM83). Elke geheugentoegang laat de rest van het apparaat vier tikken meelopen.

use super::Gb;

#[derive(Default)]
pub struct Regs {
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub sp: u16,
    pub pc: u16,
    pub ime: bool,
    /// EI werkt pas na de volgende instructie.
    pub ei: bool,
    pub halted: bool,
    pub halt_bug: bool,
    /// Vastgelopen op een instructie die niet bestaat.
    pub locked: bool,
}

const Z: u8 = 0x80;
const N: u8 = 0x40;
const H: u8 = 0x20;
const C: u8 = 0x10;

fn flag(on: bool, bit: u8) -> u8 {
    if on { bit } else { 0 }
}

impl Gb {
    fn fetch(&mut self) -> u8 {
        let v = self.read(self.r.pc);
        if !std::mem::take(&mut self.r.halt_bug) {
            self.r.pc = self.r.pc.wrapping_add(1);
        }
        v
    }

    fn fetch16(&mut self) -> u16 {
        u16::from_le_bytes([self.fetch(), self.fetch()])
    }

    fn hl(&self) -> u16 {
        u16::from_be_bytes([self.r.h, self.r.l])
    }
    fn set_hl(&mut self, v: u16) {
        [self.r.h, self.r.l] = v.to_be_bytes();
    }

    fn get(&mut self, i: u8) -> u8 {
        match i {
            0 => self.r.b,
            1 => self.r.c,
            2 => self.r.d,
            3 => self.r.e,
            4 => self.r.h,
            5 => self.r.l,
            6 => self.read(self.hl()),
            _ => self.r.a,
        }
    }

    fn set(&mut self, i: u8, v: u8) {
        match i {
            0 => self.r.b = v,
            1 => self.r.c = v,
            2 => self.r.d = v,
            3 => self.r.e = v,
            4 => self.r.h = v,
            5 => self.r.l = v,
            6 => self.write(self.hl(), v),
            _ => self.r.a = v,
        }
    }

    /// BC, DE, HL, SP
    fn get16(&self, i: u8) -> u16 {
        match i {
            0 => u16::from_be_bytes([self.r.b, self.r.c]),
            1 => u16::from_be_bytes([self.r.d, self.r.e]),
            2 => self.hl(),
            _ => self.r.sp,
        }
    }

    fn set16(&mut self, i: u8, v: u16) {
        let [h, l] = v.to_be_bytes();
        match i {
            0 => (self.r.b, self.r.c) = (h, l),
            1 => (self.r.d, self.r.e) = (h, l),
            2 => (self.r.h, self.r.l) = (h, l),
            _ => self.r.sp = v,
        }
    }

    fn push(&mut self, v: u16) {
        let [h, l] = v.to_be_bytes();
        self.r.sp = self.r.sp.wrapping_sub(1);
        self.write(self.r.sp, h);
        self.r.sp = self.r.sp.wrapping_sub(1);
        self.write(self.r.sp, l);
    }

    fn pop(&mut self) -> u16 {
        let l = self.read(self.r.sp);
        let h = self.read(self.r.sp.wrapping_add(1));
        self.r.sp = self.r.sp.wrapping_add(2);
        u16::from_be_bytes([h, l])
    }

    fn cond(&self, i: u8) -> bool {
        let bit = if i & 2 == 0 { Z } else { C };
        (self.r.f & bit != 0) == (i & 1 != 0)
    }

    fn alu(&mut self, op: u8, v: u8) {
        let (a, carry) = (self.r.a, self.r.f >> 4 & 1);
        let (result, f) = match op {
            0 | 1 => {
                let c = if op == 1 { carry } else { 0 };
                let sum = a as u16 + v as u16 + c as u16;
                (sum as u8, flag((a & 15) + (v & 15) + c > 15, H) | flag(sum > 255, C))
            }
            2 | 3 | 7 => {
                let c = if op == 3 { carry } else { 0 };
                let r = a.wrapping_sub(v).wrapping_sub(c);
                (r, N | flag((a & 15) < (v & 15) + c, H) | flag((a as u16) < v as u16 + c as u16, C))
            }
            4 => (a & v, H),
            5 => (a ^ v, 0),
            _ => (a | v, 0),
        };
        self.r.f = f | flag(result == 0, Z);
        if op != 7 {
            self.r.a = result;
        }
    }

    /// Schuiven en draaien; geeft het resultaat en zet de vlaggen.
    fn shift(&mut self, op: u8, v: u8) -> u8 {
        let carry = self.r.f >> 4 & 1;
        let (r, out) = match op {
            0 => (v.rotate_left(1), v >> 7),
            1 => (v.rotate_right(1), v & 1),
            2 => (v << 1 | carry, v >> 7),
            3 => (v >> 1 | carry << 7, v & 1),
            4 => (v << 1, v >> 7),
            5 => (v >> 1 | v & 0x80, v & 1),
            6 => (v.rotate_left(4), 0),
            _ => (v >> 1, v & 1),
        };
        self.r.f = flag(r == 0, Z) | flag(out != 0, C);
        r
    }

    fn prefixed(&mut self) {
        let op = self.fetch();
        let (y, z) = (op >> 3 & 7, op & 7);
        let v = self.get(z);
        match op >> 6 {
            0 => {
                let v = self.shift(y, v);
                self.set(z, v);
            }
            1 => self.r.f = self.r.f & C | H | flag(v >> y & 1 == 0, Z),
            2 => self.set(z, v & !(1 << y)),
            _ => self.set(z, v | 1 << y),
        }
    }

    fn sp_offset(&mut self) -> u16 {
        let (v, sp) = (self.fetch(), self.r.sp);
        self.r.f = flag((sp & 15) + (v as u16 & 15) > 15, H) | flag((sp & 255) + v as u16 > 255, C);
        sp.wrapping_add(v as i8 as u16)
    }

    fn interrupt(&mut self) {
        self.r.ime = false;
        self.tick();
        self.tick();
        let [h, l] = self.r.pc.to_be_bytes();
        self.r.sp = self.r.sp.wrapping_sub(1);
        self.write(self.r.sp, h);
        // Pas hier kiest de processor welke het wordt; de stapel kan IE net hebben overschreven.
        let pending = self.ie & self.irq & 31;
        self.r.sp = self.r.sp.wrapping_sub(1);
        self.write(self.r.sp, l);
        self.tick();
        self.r.pc = if pending == 0 {
            0
        } else {
            let n = pending.trailing_zeros() as u16;
            self.irq &= !(1 << n);
            0x40 + n * 8
        };
    }

    pub fn step(&mut self) {
        if self.r.locked {
            return self.tick();
        }
        let pending = self.ie & self.irq & 31 != 0;
        if self.r.halted {
            if !pending {
                return self.tick();
            }
            self.r.halted = false;
        }
        if pending && self.r.ime {
            return self.interrupt();
        }
        self.r.ime |= std::mem::take(&mut self.r.ei);
        let op = self.fetch();
        let (y, z) = (op >> 3 & 7, op & 7);
        match (op >> 6, z) {
            (1, _) if op == 0x76 => {
                if !self.r.ime && self.ie & self.irq & 31 != 0 {
                    self.r.halt_bug = true;
                } else {
                    self.r.halted = true;
                }
            }
            (1, _) => {
                let v = self.get(z);
                self.set(y, v);
            }
            (2, _) => {
                let v = self.get(z);
                self.alu(y, v);
            }
            (0, 0) => match y {
                0 => {}
                1 => {
                    let at = self.fetch16();
                    let [h, l] = self.r.sp.to_be_bytes();
                    self.write(at, l);
                    self.write(at.wrapping_add(1), h);
                }
                2 => self.stop(),
                _ => {
                    let to = self.fetch() as i8;
                    if y == 3 || self.cond(y - 4) {
                        self.tick();
                        self.r.pc = self.r.pc.wrapping_add(to as u16);
                    }
                }
            },
            (0, 1) if y & 1 == 0 => {
                let v = self.fetch16();
                self.set16(y >> 1, v);
            }
            (0, 1) => {
                let (a, b) = (self.hl(), self.get16(y >> 1));
                self.r.f = self.r.f & Z | flag((a & 0xFFF) + (b & 0xFFF) > 0xFFF, H) | flag(a as u32 + b as u32 > 0xFFFF, C);
                self.set_hl(a.wrapping_add(b));
                self.tick();
            }
            (0, 2) => {
                let at = match y >> 1 {
                    i @ (0 | 1) => self.get16(i),
                    i => {
                        let hl = self.hl();
                        self.set_hl(if i == 2 { hl.wrapping_add(1) } else { hl.wrapping_sub(1) });
                        hl
                    }
                };
                if y & 1 == 0 {
                    self.write(at, self.r.a);
                } else {
                    self.r.a = self.read(at);
                }
            }
            (0, 3) => {
                let v = self.get16(y >> 1);
                self.set16(y >> 1, if y & 1 == 0 { v.wrapping_add(1) } else { v.wrapping_sub(1) });
                self.tick();
            }
            (0, 4) => {
                let v = self.get(y).wrapping_add(1);
                self.r.f = self.r.f & C | flag(v == 0, Z) | flag(v & 15 == 0, H);
                self.set(y, v);
            }
            (0, 5) => {
                let v = self.get(y).wrapping_sub(1);
                self.r.f = self.r.f & C | N | flag(v == 0, Z) | flag(v & 15 == 15, H);
                self.set(y, v);
            }
            (0, 6) => {
                let v = self.fetch();
                self.set(y, v);
            }
            (0, _) => match y {
                0..=3 => {
                    self.r.a = self.shift(y, self.r.a);
                    self.r.f &= C;
                }
                4 => self.daa(),
                5 => {
                    self.r.a = !self.r.a;
                    self.r.f |= N | H;
                }
                6 => self.r.f = self.r.f & Z | C,
                _ => self.r.f = self.r.f & Z | !self.r.f & C,
            },
            (_, 0) => match y {
                0..=3 => {
                    self.tick();
                    if self.cond(y) {
                        self.r.pc = self.pop();
                        self.tick();
                    }
                }
                4 => {
                    let at = 0xFF00 | self.fetch() as u16;
                    self.write(at, self.r.a);
                }
                5 => {
                    self.r.sp = self.sp_offset();
                    self.tick();
                    self.tick();
                }
                6 => {
                    let at = 0xFF00 | self.fetch() as u16;
                    self.r.a = self.read(at);
                }
                _ => {
                    let v = self.sp_offset();
                    self.set_hl(v);
                    self.tick();
                }
            },
            (_, 1) => match y {
                0 | 2 | 4 => {
                    let v = self.pop();
                    self.set16(y >> 1, v);
                }
                6 => {
                    [self.r.a, self.r.f] = self.pop().to_be_bytes();
                    self.r.f &= 0xF0;
                }
                1 | 3 => {
                    self.r.pc = self.pop();
                    self.tick();
                    self.r.ime |= y == 3;
                }
                5 => self.r.pc = self.hl(),
                _ => {
                    self.r.sp = self.hl();
                    self.tick();
                }
            },
            (_, 2) => match y {
                0..=3 => {
                    let to = self.fetch16();
                    if self.cond(y) {
                        self.tick();
                        self.r.pc = to;
                    }
                }
                4 => self.write(0xFF00 | self.r.c as u16, self.r.a),
                6 => self.r.a = self.read(0xFF00 | self.r.c as u16),
                _ => {
                    let at = self.fetch16();
                    if y == 5 {
                        self.write(at, self.r.a);
                    } else {
                        self.r.a = self.read(at);
                    }
                }
            },
            (_, 3) => match y {
                0 => {
                    let to = self.fetch16();
                    self.tick();
                    self.r.pc = to;
                }
                1 => self.prefixed(),
                6 => (self.r.ime, self.r.ei) = (false, false),
                7 => self.r.ei = true,
                _ => self.r.locked = true,
            },
            (_, 4) if y < 4 => {
                let to = self.fetch16();
                if self.cond(y) {
                    self.call(to);
                }
            }
            (_, 5) if y & 1 == 0 => {
                let v = match y >> 1 {
                    3 => u16::from_be_bytes([self.r.a, self.r.f]),
                    i => self.get16(i),
                };
                self.tick();
                self.push(v);
            }
            (_, 5) if y == 1 => {
                let to = self.fetch16();
                self.call(to);
            }
            (_, 4 | 5) => self.r.locked = true,
            (_, 6) => {
                let v = self.fetch();
                self.alu(y, v);
            }
            _ => self.call(y as u16 * 8),
        }
    }

    fn call(&mut self, to: u16) {
        self.tick();
        self.push(self.r.pc);
        self.r.pc = to;
    }

    fn daa(&mut self) {
        let (mut fix, mut carry) = (0, self.r.f & C != 0);
        if self.r.f & N != 0 {
            fix += if self.r.f & H != 0 { 6 } else { 0 } + if carry { 0x60 } else { 0 };
            self.r.a = self.r.a.wrapping_sub(fix);
        } else {
            if self.r.f & H != 0 || self.r.a & 15 > 9 {
                fix |= 6;
            }
            if carry || self.r.a > 0x99 {
                fix |= 0x60;
                carry = true;
            }
            self.r.a = self.r.a.wrapping_add(fix);
        }
        self.r.f = self.r.f & N | flag(self.r.a == 0, Z) | flag(carry, C);
    }
}
