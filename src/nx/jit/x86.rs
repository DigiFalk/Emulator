//! Schrijft x86-64-code. Alleen de instructies die de vertaler gebruikt; vectoren in VEX-vorm.

pub type Reg = u8;
pub const RAX: Reg = 0;
pub const RCX: Reg = 1;
pub const RDX: Reg = 2;
pub const RBX: Reg = 3;
pub const RSP: Reg = 4;
pub const RBP: Reg = 5;
pub const RSI: Reg = 6;
pub const RDI: Reg = 7;
pub const R12: Reg = 12;
pub const R13: Reg = 13;
pub const R14: Reg = 14;
pub const R15: Reg = 15;

/// Voorwaarden met hun x86-nummer.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cc(pub u8);
pub const O: Cc = Cc(0);
pub const B: Cc = Cc(2);
pub const AE: Cc = Cc(3);
pub const E: Cc = Cc(4);
pub const NE: Cc = Cc(5);
pub const BE: Cc = Cc(6);
pub const A: Cc = Cc(7);
pub const S: Cc = Cc(8);
pub const P: Cc = Cc(10);
pub const NP: Cc = Cc(11);
pub const GE: Cc = Cc(13);
pub const LE: Cc = Cc(14);
pub const G: Cc = Cc(15);

impl Cc {
    pub fn not(self) -> Cc {
        Cc(self.0 ^ 1)
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Rm {
    R(Reg),
    M(Reg, i32),
    /// basis + index << schaal + afstand
    X(Reg, Reg, u8, i32),
    /// Constante achter de code.
    C(u128),
}

#[derive(Clone, Copy)]
pub enum Alu { Add = 0, Or = 1, Adc = 2, Sbb = 3, And = 4, Sub = 5, Xor = 6, Cmp = 7 }

#[derive(Clone, Copy)]
pub enum Shift { Ror = 1, Shl = 4, Shr = 5, Sar = 7 }

/// Nog in te vullen sprong: positie van de 32-bits afstand.
#[derive(Clone, Copy)]
pub struct Jump(pub usize);

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u8>,
    /// Adres waar de code komt te staan.
    pub base: u64,
    /// De rekenvlaggen van de host zijn overschreven sinds de vertaler dit op `false` zette.
    pub clobbered: bool,
    pub literals: Vec<(usize, u128)>,
}

impl Asm {
    pub fn u32(&mut self, v: u32) {
        self.code.extend(v.to_le_bytes());
    }

    fn modrm(&mut self, reg: u8, rm: Rm) {
        let reg = (reg & 7) << 3;
        let (base, disp) = match rm {
            Rm::R(r) => return self.code.push(0xC0 | reg | r & 7),
            Rm::C(v) => {
                self.code.push(reg | 5);
                self.literals.push((self.code.len(), v));
                return self.u32(0);
            }
            Rm::M(b, d) | Rm::X(b, _, _, d) => (b, d),
        };
        let mode = match disp {
            0 if base & 7 != 5 => 0,
            -128..=127 => 0x40,
            _ => 0x80,
        };
        match rm {
            Rm::X(_, index, scale, _) => {
                debug_assert!(index != RSP);
                self.code.extend([mode | reg | 4, scale << 6 | (index & 7) << 3 | base & 7]);
            }
            _ if base & 7 == 4 => self.code.extend([mode | reg | 4, 0x24]),
            _ => self.code.push(mode | reg | base & 7),
        }
        match mode {
            0x40 => self.code.push(disp as u8),
            0x80 => self.u32(disp as u32),
            _ => {}
        }
    }

    /// Bovenste bit van index en basis, zoals REX en VEX ze willen.
    fn high(rm: Rm) -> (u8, u8) {
        match rm {
            Rm::R(r) => (0, r >> 3),
            Rm::M(b, _) => (0, b >> 3),
            Rm::X(b, x, ..) => (x >> 3, b >> 3),
            Rm::C(_) => (0, 0),
        }
    }

    /// Gewone instructie. `byte`: er doet een 8-bits register mee, dat heeft soms een REX nodig.
    fn op(&mut self, prefix: u8, w: bool, opcode: &[u8], reg: u8, rm: Rm, byte: bool) {
        if prefix != 0 {
            self.code.push(prefix);
        }
        let (x, b) = Self::high(rm);
        let rex = (w as u8) << 3 | (reg >> 3) << 2 | x << 1 | b;
        if rex != 0 || byte {
            self.code.push(0x40 | rex);
        }
        self.code.extend(opcode);
        self.modrm(reg, rm);
    }

    pub fn mov(&mut self, w: bool, d: Reg, rm: Rm) {
        // Een 32-bits verplaatsing naar zichzelf wist de bovenste helft en moet dus blijven.
        if !(w && matches!(rm, Rm::R(s) if s == d)) {
            self.op(0, w, &[0x8B], d, rm, false);
        }
    }
    pub fn mov_imm(&mut self, d: Reg, v: u64) {
        if v <= u32::MAX as u64 {
            if d >= 8 {
                self.code.push(0x41);
            }
            self.code.push(0xB8 | d & 7);
            self.u32(v as u32);
        } else if v as i64 as i32 as i64 == v as i64 {
            self.op(0, true, &[0xC7], 0, Rm::R(d), false);
            self.u32(v as u32);
        } else {
            self.code.extend([0x48 | d >> 3, 0xB8 | d & 7]);
            self.code.extend(v.to_le_bytes());
        }
    }
    /// Schrijft 1, 2, 4 of 8 bytes.
    pub fn store(&mut self, bytes: u32, to: Rm, s: Reg) {
        match bytes {
            1 => self.op(0, false, &[0x88], s, to, true),
            2 => self.op(0x66, false, &[0x89], s, to, false),
            _ => self.op(0, bytes == 8, &[0x89], s, to, false),
        }
    }
    pub fn store_imm8(&mut self, to: Rm, v: u8) {
        self.op(0, false, &[0xC6], 0, to, false);
        self.code.push(v);
    }
    pub fn store_imm32(&mut self, to: Rm, v: u32) {
        self.op(0, false, &[0xC7], 0, to, false);
        self.u32(v);
    }
    /// Leest 1, 2, 4 of 8 bytes met nullen ervoor.
    pub fn zero_extend(&mut self, bytes: u32, d: Reg, rm: Rm) {
        match bytes {
            1 => self.op(0, false, &[0x0F, 0xB6], d, rm, true),
            2 => self.op(0, false, &[0x0F, 0xB7], d, rm, false),
            _ => self.mov(bytes == 8, d, rm),
        }
    }
    /// Leest 1, 2 of 4 bytes met teken, naar 32 of 64 bits.
    pub fn sign_extend(&mut self, w: bool, bytes: u32, d: Reg, rm: Rm) {
        match bytes {
            1 => self.op(0, w, &[0x0F, 0xBE], d, rm, true),
            2 => self.op(0, w, &[0x0F, 0xBF], d, rm, false),
            4 if w => self.op(0, true, &[0x63], d, rm, false),
            _ => self.mov(w, d, rm),
        }
    }
    pub fn lea(&mut self, w: bool, d: Reg, rm: Rm) {
        self.op(0, w, &[0x8D], d, rm, false);
    }
    pub fn alu(&mut self, op: Alu, w: bool, d: Reg, rm: Rm) {
        self.clobbered = true;
        self.op(0, w, &[(op as u8) << 3 | 3], d, rm, false);
    }
    pub fn alu8(&mut self, op: Alu, d: Reg, rm: Rm) {
        self.clobbered = true;
        self.op(0, false, &[(op as u8) << 3 | 2], d, rm, true);
    }
    pub fn alu_imm(&mut self, op: Alu, w: bool, d: Rm, v: i32) {
        self.clobbered = true;
        let short = v as i8 as i32 == v;
        self.op(0, w, &[if short { 0x83 } else { 0x81 }], op as u8, d, false);
        if short { self.code.push(v as u8) } else { self.u32(v as u32) }
    }
    pub fn alu8_imm(&mut self, op: Alu, d: Rm, v: u8) {
        self.clobbered = true;
        self.op(0, false, &[0x80], op as u8, d, true);
        self.code.push(v);
    }
    pub fn test(&mut self, w: bool, a: Reg, b: Reg) {
        self.clobbered = true;
        self.op(0, w, &[0x85], b, Rm::R(a), false);
    }
    pub fn test_imm(&mut self, w: bool, a: Reg, v: u32) {
        self.clobbered = true;
        if v < 128 {
            self.op(0, false, &[0xF6], 0, Rm::R(a), true);
            return self.code.push(v as u8);
        }
        self.op(0, w, &[0xF7], 0, Rm::R(a), false);
        self.u32(v);
    }
    pub fn bt(&mut self, a: Reg, n: u8) {
        self.clobbered = true;
        self.op(0, true, &[0x0F, 0xBA], 4, Rm::R(a), false);
        self.code.push(n);
    }
    pub fn shift(&mut self, op: Shift, w: bool, d: Reg, n: u32) {
        if n > 0 {
            self.clobbered = true;
            self.op(0, w, &[0xC1], op as u8, Rm::R(d), false);
            self.code.push(n as u8);
        }
    }
    /// Draait rechtsom over CL.
    pub fn ror_cl(&mut self, w: bool, d: Reg) {
        self.clobbered = true;
        self.op(0, w, &[0xD3], 1, Rm::R(d), false);
    }
    pub fn shrd(&mut self, w: bool, d: Reg, high: Reg, n: u8) {
        self.clobbered = true;
        self.op(0, w, &[0x0F, 0xAC], high, Rm::R(d), false);
        self.code.push(n);
    }
    /// Omdraaien van alle bits; laat de vlaggen met rust.
    pub fn not(&mut self, w: bool, d: Reg) {
        self.op(0, w, &[0xF7], 2, Rm::R(d), false);
    }
    pub fn neg(&mut self, w: bool, d: Reg) {
        self.clobbered = true;
        self.op(0, w, &[0xF7], 3, Rm::R(d), false);
    }
    /// RDX:RAX = RAX × `s`.
    pub fn mul_wide(&mut self, signed: bool, s: Reg) {
        self.clobbered = true;
        self.op(0, true, &[0xF7], 4 + signed as u8, Rm::R(s), false);
    }
    /// RAX = RDX:RAX / `s`; zet eerst RDX goed.
    pub fn div(&mut self, w: bool, signed: bool, s: Reg) {
        self.clobbered = true;
        self.op(0, w, &[0xF7], 6 + signed as u8, Rm::R(s), false);
    }
    /// Vult RDX met het teken van RAX.
    pub fn sign_rdx(&mut self, w: bool) {
        if w {
            self.code.push(0x48);
        }
        self.code.push(0x99);
    }
    pub fn imul(&mut self, w: bool, d: Reg, rm: Rm) {
        self.clobbered = true;
        self.op(0, w, &[0x0F, 0xAF], d, rm, false);
    }
    pub fn bswap(&mut self, w: bool, d: Reg) {
        let rex = (w as u8) << 3 | d >> 3;
        if rex != 0 {
            self.code.push(0x40 | rex);
        }
        self.code.extend([0x0F, 0xC8 | d & 7]);
    }
    pub fn lzcnt(&mut self, w: bool, d: Reg, s: Reg) {
        self.clobbered = true;
        self.op(0xF3, w, &[0x0F, 0xBD], d, Rm::R(s), false);
    }
    pub fn crc32c(&mut self, bytes: u32, d: Reg, s: Reg) {
        let prefix = if bytes == 2 { self.code.push(0x66); 0xF2 } else { 0xF2 };
        self.op(prefix, bytes == 8, &[0x0F, 0x38, if bytes == 1 { 0xF0 } else { 0xF1 }], d, Rm::R(s), bytes == 1);
    }
    pub fn setcc(&mut self, cc: Cc, d: Rm) {
        self.op(0, false, &[0x0F, 0x90 | cc.0], 0, d, true);
    }
    pub fn cmov(&mut self, cc: Cc, w: bool, d: Reg, s: Reg) {
        self.op(0, w, &[0x0F, 0x40 | cc.0], d, Rm::R(s), false);
    }
    /// Verschuiven over een register: 1 = links, 3 = rechts, 2 = rechts met teken.
    pub fn shift_by(&mut self, kind: u8, w: bool, d: Reg, s: Reg, by: Reg) {
        self.vex(kind, 2, w, 0xF7, d, by, Rm::R(s));
    }

    pub fn push(&mut self, r: Reg) {
        self.op(0, false, &[0xFF], 6, Rm::R(r), false);
    }
    pub fn pop(&mut self, r: Reg) {
        self.op(0, false, &[0x8F], 0, Rm::R(r), false);
    }
    pub fn ret(&mut self) {
        self.code.push(0xC3);
    }
    pub fn call(&mut self, r: Reg) {
        self.op(0, false, &[0xFF], 2, Rm::R(r), false);
    }
    pub fn jmp_rm(&mut self, rm: Rm) {
        self.op(0, false, &[0xFF], 4, rm, false);
    }
    pub fn jmp(&mut self) -> Jump {
        self.code.push(0xE9);
        self.u32(0);
        Jump(self.code.len() - 4)
    }
    pub fn jcc(&mut self, cc: Cc) -> Jump {
        self.code.extend([0x0F, 0x80 | cc.0]);
        self.u32(0);
        Jump(self.code.len() - 4)
    }
    /// Laat de sprong naar `to` (positie in deze code) gaan.
    pub fn land_at(&mut self, j: Jump, to: usize) {
        let d = to as i64 - (j.0 as i64 + 4);
        self.code[j.0..j.0 + 4].copy_from_slice(&(d as i32).to_le_bytes());
    }
    pub fn land(&mut self, j: Jump) {
        self.land_at(j, self.code.len());
    }
    pub fn jmp_to(&mut self, address: u64) {
        let j = self.jmp();
        self.land_at(j, address.wrapping_sub(self.base) as usize);
    }

    /// VEX-instructie, 128 bits. `pp`: 0 geen, 1 = 66, 2 = F3, 3 = F2. `map`: 1 = 0F, 2 = 0F38, 3 = 0F3A.
    #[allow(clippy::too_many_arguments)]
    pub fn vex(&mut self, pp: u8, map: u8, w: bool, opcode: u8, reg: u8, v: u8, rm: Rm) {
        let (x, b) = Self::high(rm);
        let tail = (!v & 15) << 3 | pp;
        if map == 1 && !w && x | b == 0 {
            self.code.extend([0xC5, (!(reg >> 3) & 1) << 7 | tail]);
        } else {
            self.code.extend([0xC4, (!(reg >> 3) & 1) << 7 | (x ^ 1) << 6 | (b ^ 1) << 5 | map, (w as u8) << 7 | tail]);
        }
        self.code.push(opcode);
        self.modrm(reg, rm);
    }
    /// Als `vex`, met een getal erachter. Dat kan niet samen met een constante uit het geheugen.
    #[allow(clippy::too_many_arguments)]
    pub fn vexi(&mut self, pp: u8, map: u8, w: bool, opcode: u8, reg: u8, v: u8, rm: Rm, imm: u8) {
        debug_assert!(!matches!(rm, Rm::C(_)));
        self.vex(pp, map, w, opcode, reg, v, rm);
        self.code.push(imm);
    }
    pub fn vmov(&mut self, d: u8, rm: Rm) {
        if !matches!(rm, Rm::R(s) if s == d) {
            self.vex(0, 1, false, 0x10 + 0x18 * matches!(rm, Rm::R(_)) as u8, d, 0, rm);
        }
    }
    pub fn vstore(&mut self, to: Rm, s: u8) {
        self.vex(0, 1, false, 0x11, s, 0, to);
    }
    /// Houdt de onderste 64 bits en wist de rest.
    pub fn vmovq(&mut self, d: u8, rm: Rm) {
        self.vex(2, 1, false, 0x7E, d, 0, rm);
    }

    /// Zet de constanten achter de code en vult de verwijzingen in.
    pub fn finish(&mut self) {
        let mut placed: Vec<(u128, usize)> = Vec::new();
        for (at, v) in std::mem::take(&mut self.literals) {
            let to = match placed.iter().find(|(p, _)| *p == v) {
                Some((_, to)) => *to,
                None => {
                    while !(self.base as usize + self.code.len()).is_multiple_of(16) {
                        self.code.push(0xCC);
                    }
                    placed.push((v, self.code.len()));
                    self.code.extend(v.to_le_bytes());
                    self.code.len() - 16
                }
            };
            self.land_at(Jump(at), to);
        }
    }
}
