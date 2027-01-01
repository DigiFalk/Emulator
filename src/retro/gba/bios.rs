//! Wat spellen aan het ingebouwde programma (BIOS) van de Game Boy Advance vragen, zelf gemaakt.
//! Zo is er geen BIOS-bestand nodig.

use super::cpu::IRQ_OFF;
use super::Gba;
use std::f64::consts::PI;

/// Begin van een onderbreking: bewaar de registers, spring naar het spel (adres op 03007FFC) en ga terug.
pub fn code() -> Vec<u8> {
    let mut bios = vec![0; 0x4000];
    let mut put = |at: usize, words: &[u32]| words.iter().enumerate().for_each(|(i, w)| bios[at + i * 4..][..4].copy_from_slice(&w.to_le_bytes()));
    put(0x18, &[0xEA00_0042]); // b 0x128
    put(0x128, &[
        0xE92D_500F, // stmfd sp!, {r0-r3, r12, lr}
        0xE3A0_0301, // mov r0, #0x04000000
        0xE28F_E000, // add lr, pc, #0
        0xE510_F004, // ldr pc, [r0, #-4]
        0xE8BD_500F, // ldmfd sp!, {r0-r3, r12, lr}
        0xE25E_F004, // subs pc, lr, #4
    ]);
    // Dit blijft na een onderbreking op de geheugenlijnen staan; sommige spellen lezen dat.
    put(0x144, &[0xE55E_C002]);
    bios
}

impl Gba {
    pub fn bios_call(&mut self, number: u8) {
        self.bios_open = 0xE3A0_2004;
        self.idle(30);
        let [r0, r1, r2, r3] = [0, 1, 2, 3].map(|i| self.cpu.r[i]);
        match number {
            0x00 => self.soft_reset(),
            0x01 => self.clear_memory(r0),
            0x02 | 0x03 => self.halt(),
            0x04 => self.wait_irq(r0 != 0, r1 as u16),
            0x05 => self.wait_irq(true, 1),
            0x06 => self.divide(r0 as i32, r1 as i32),
            0x07 => self.divide(r1 as i32, r0 as i32),
            0x08 => self.cpu.r[0] = (r0 as f64).sqrt() as u32,
            0x09 => self.cpu.r[0] = arctan(r0 as i16 as i32) as u32,
            0x0A => self.cpu.r[0] = arctan2(r0 as i16, r1 as i16) as u32,
            0x0B => self.cpu_set(r0, r1, r2),
            0x0C => self.cpu_fast_set(r0, r1, r2),
            0x0D => self.cpu.r[0] = 0xBAAE_187F,
            0x0E => (0..r2).for_each(|i| self.bg_affine(r0 + i * 20, r1 + i * 16)),
            0x0F => (0..r2).for_each(|i| self.obj_affine(r0 + i * 8, r1 + i * 4 * r3, r3)),
            0x10 => self.unpack_bits(r0, r1, r2),
            0x11 | 0x12 => {
                let data = self.lz77(r0);
                self.put(r1, &data, number == 0x12);
            }
            0x13 => {
                let data = self.huffman(r0);
                self.put(r1, &data, true);
            }
            0x14 | 0x15 => {
                let data = self.run_length(r0);
                self.put(r1, &data, number == 0x15);
            }
            0x16..=0x18 => {
                let data = self.differences(r0, number == 0x18);
                self.put(r1, &data, number != 0x16);
            }
            0x19 => {
                let bias = self.io16(0x88);
                self.write_io(0x88, bias & 0xFC00 | if r0 != 0 { 0x200 } else { 0 });
            }
            0x1F => {
                let freq = self.read32(r0 + 4, false) as f64;
                self.cpu.r[0] = (freq / 2f64.powf((180.0 - r1 as f64 - r2 as f64 / 256.0) / 12.0)) as u32;
            }
            _ => {}
        }
    }

    fn soft_reset(&mut self) {
        let flag = self.iwram[0x7FFA];
        self.iwram[0x7E00..].fill(0);
        self.cpu = super::cpu::Cpu::new();
        self.jump(if flag != 0 { 0x0200_0000 } else { 0x0800_0000 });
    }

    fn clear_memory(&mut self, flags: u32) {
        let on = |bit: u32| flags >> bit & 1 != 0;
        if on(0) {
            self.ewram.fill(0);
        }
        if on(1) {
            self.iwram[..0x7E00].fill(0);
        }
        if on(2) {
            self.pal.fill(0);
        }
        if on(3) {
            self.vram.fill(0);
        }
        if on(4) {
            self.oam.fill(0);
        }
        if on(5) {
            (0x120..0x130).chain(0x134..0x15A).step_by(2).for_each(|at| self.write_io(at, 0));
        }
        if on(6) {
            (0x60..0x86).step_by(2).for_each(|at| self.write_io(at, 0));
        }
        if on(7) {
            self.write_io(0, 0x80);
            (4..0x56).chain(0xB0..0xE0).chain(0x100..0x110).chain([0x200, 0x204, 0x208]).step_by(2).for_each(|at| self.write_io(at, 0));
            for at in [0x20, 0x26, 0x30, 0x36] {
                self.write_io(at, 0x100);
            }
        }
    }

    /// Slaapt tot het spel zelf heeft gemeld dat een van deze onderbrekingen er was.
    fn wait_irq(&mut self, fresh: bool, mask: u16) {
        const FLAGS: usize = 0x7FF8;
        let seen = u16::from_le_bytes([self.iwram[FLAGS], self.iwram[FLAGS + 1]]);
        let resumed = std::mem::take(&mut self.waiting);
        self.write_io(0x208, 1);
        let hit = seen & mask;
        if hit != 0 {
            [self.iwram[FLAGS], self.iwram[FLAGS + 1]] = (seen & !mask).to_le_bytes();
            if !fresh || resumed {
                return;
            }
        }
        // Na het wakker worden voeren we deze instructie nog eens uit.
        self.waiting = true;
        self.halt();
        self.cpu.cpsr &= !IRQ_OFF;
        let size = if self.cpu.thumb() { 2 } else { 4 };
        self.jump(self.cpu.r[15] - 2 * size);
    }

    fn divide(&mut self, a: i32, b: i32) {
        let (q, rest) = if b == 0 { (if a < 0 { -1 } else { 1 }, a) } else { (a.wrapping_div(b), a.wrapping_rem(b)) };
        (self.cpu.r[0], self.cpu.r[1], self.cpu.r[3]) = (q as u32, rest as u32, q.unsigned_abs());
        self.idle(60);
    }

    fn cpu_set(&mut self, mut from: u32, mut to: u32, control: u32) {
        let (fill, wide) = (control & 1 << 24 != 0, control & 1 << 26 != 0);
        let size = if wide { 4 } else { 2 };
        (from, to) = (from & !(size - 1), to & !(size - 1));
        for _ in 0..control & 0x1F_FFFF {
            if wide {
                let v = self.read32(from, true);
                self.write32(to, v, true);
            } else {
                let v = self.read16(from, true);
                self.write16(to, v, true);
            }
            from = if fill { from } else { from + size };
            to += size;
            self.idle(4);
            self.catch_up();
        }
    }

    fn cpu_fast_set(&mut self, from: u32, to: u32, control: u32) {
        let (mut from, mut to) = (from & !3, to & !3);
        for _ in 0..(control & 0x1F_FFFF).next_multiple_of(8) {
            let v = self.read32(from, true);
            self.write32(to, v, true);
            from = if control & 1 << 24 != 0 { from } else { from + 4 };
            to += 4;
            self.catch_up();
        }
    }

    fn half(&mut self, at: u32) -> i32 {
        self.read16(at, true) as i16 as i32
    }

    fn bg_affine(&mut self, from: u32, to: u32) {
        let (ox, oy) = (self.read32(from, true) as i32 as f64, self.read32(from + 4, true) as i32 as f64);
        let (cx, cy) = (self.half(from + 8) as f64, self.half(from + 10) as f64);
        let (sx, sy) = (self.half(from + 12), self.half(from + 14));
        let angle = self.half(from + 16);
        let m = matrix(sx, sy, angle);
        m.iter().enumerate().for_each(|(i, v)| self.write16(to + i as u32 * 2, *v as u16, true));
        let x = ox - (m[0] as f64 * cx + m[1] as f64 * cy);
        let y = oy - (m[2] as f64 * cx + m[3] as f64 * cy);
        self.write32(to + 8, x as i32 as u32, true);
        self.write32(to + 12, y as i32 as u32, true);
    }

    fn obj_affine(&mut self, from: u32, to: u32, step: u32) {
        let (sx, sy, angle) = (self.half(from), self.half(from + 2), self.half(from + 4));
        for (i, v) in matrix(sx, sy, angle).iter().enumerate() {
            self.write16(to + i as u32 * step, *v as u16, true);
        }
    }

    fn unpack_bits(&mut self, from: u32, to: u32, info: u32) {
        let length = self.read16(info, true) as u32;
        let (width, wide) = (self.read8(info + 2) as u32, self.read8(info + 3) as u32);
        let offset = self.read32(info + 4, true);
        if width == 0 || wide == 0 {
            return;
        }
        let (mut word, mut filled, mut to) = (0u32, 0, to);
        for i in 0..length {
            let byte = self.read8(from + i) as u32;
            for shift in (0..8).step_by(width as usize) {
                let mut v = byte >> shift & ((1 << width) - 1);
                if v != 0 || offset >> 31 != 0 {
                    v = v.wrapping_add(offset & 0x7FFF_FFFF);
                }
                word |= v << filled;
                filled += wide;
                if filled >= 32 {
                    self.write32(to, word, true);
                    (word, filled, to) = (0, 0, to + 4);
                }
            }
        }
    }

    /// Schrijft uitgepakte gegevens; het beeldgeheugen wil ze per twee bytes.
    fn put(&mut self, to: u32, data: &[u8], halves: bool) {
        if halves {
            for (i, pair) in data.chunks(2).enumerate() {
                self.write16(to + i as u32 * 2, u16::from_le_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]), true);
                self.catch_up();
            }
        } else {
            for (i, byte) in data.iter().enumerate() {
                self.write8(to + i as u32, *byte);
                self.catch_up();
            }
        }
    }

    fn lz77(&mut self, mut from: u32) -> Vec<u8> {
        let size = (self.read32(from, true) >> 8) as usize;
        from += 4;
        let mut out = Vec::with_capacity(size);
        while out.len() < size {
            let flags = self.read8(from);
            from += 1;
            for bit in (0..8).rev() {
                if out.len() >= size {
                    break;
                }
                let a = self.read8(from);
                from += 1;
                if flags >> bit & 1 == 0 {
                    out.push(a);
                    continue;
                }
                let b = self.read8(from) as usize;
                from += 1;
                let back = ((a as usize & 15) << 8 | b) + 1;
                for _ in 0..(a >> 4) + 3 {
                    out.push(out.len().checked_sub(back).map_or(0, |i| out[i]));
                }
            }
        }
        out.truncate(size);
        out
    }

    fn run_length(&mut self, mut from: u32) -> Vec<u8> {
        let size = (self.read32(from, true) >> 8) as usize;
        from += 4;
        let mut out = Vec::with_capacity(size);
        while out.len() < size {
            let flag = self.read8(from);
            from += 1;
            if flag & 0x80 != 0 {
                let v = self.read8(from);
                from += 1;
                out.resize(out.len() + (flag & 0x7F) as usize + 3, v);
            } else {
                for _ in 0..=flag {
                    out.push(self.read8(from));
                    from += 1;
                }
            }
        }
        out.truncate(size);
        out
    }

    fn huffman(&mut self, from: u32) -> Vec<u8> {
        let head = self.read32(from, true);
        let (bits, size) = (head & 15, (head >> 8) as usize);
        let tree = from + 4;
        let mut at = tree + (self.read8(tree) as u32 + 1) * 2;
        let root = tree + 1;
        let (mut out, mut node) = (Vec::with_capacity(size + 4), root);
        let (mut word, mut filled) = (0u32, 0);
        // Een kapot spel mag ons niet eeuwig laten zoeken.
        let mut budget = size * 64 + 64;
        while out.len() < size && budget > 0 && matches!(bits, 1 | 2 | 4 | 8) {
            let data = self.read32(at, true);
            at += 4;
            for bit in (0..32).rev() {
                budget = budget.saturating_sub(1);
                let v = self.read8(node);
                let right = data >> bit & 1;
                let next = (node & !1) + (v as u32 & 63) * 2 + 2 + right;
                if v >> (7 - right) & 1 == 0 {
                    node = next;
                    continue;
                }
                word |= (self.read8(next) as u32 & ((1 << bits) - 1)) << filled;
                filled += bits;
                node = root;
                if filled == 32 {
                    out.extend(word.to_le_bytes());
                    (word, filled) = (0, 0);
                    if out.len() >= size {
                        break;
                    }
                }
            }
        }
        out.truncate(size);
        out
    }

    fn differences(&mut self, from: u32, wide: bool) -> Vec<u8> {
        let size = self.read32(from, true) >> 8;
        if wide {
            let mut sum = 0u16;
            return (0..size / 2)
                .flat_map(|i| {
                    sum = sum.wrapping_add(self.read16(from + 4 + i * 2, true));
                    sum.to_le_bytes()
                })
                .collect();
        }
        let mut sum = 0u8;
        (0..size)
            .map(|i| {
                sum = sum.wrapping_add(self.read8(from + 4 + i));
                sum
            })
            .collect()
    }
}

/// Draaien en schalen; de BIOS kent 256 hoeken.
fn matrix(sx: i32, sy: i32, angle: i32) -> [i32; 4] {
    let turn = (angle as u16 >> 8) as f64 / 128.0 * PI;
    let (sin, cos) = ((turn.sin() * 16384.0).round() as i32, (turn.cos() * 16384.0).round() as i32);
    [(sx * cos) >> 14, -((sx * sin) >> 14), (sy * sin) >> 14, (sy * cos) >> 14]
}

fn arctan(x: i32) -> i32 {
    let a = -((x.wrapping_mul(x)) >> 14);
    let b = [0x390, 0x91C, 0xFB6, 0x16AA, 0x2081, 0x3651, 0xA2F9].iter().fold(0xA9, |b: i32, n| (b.wrapping_mul(a) >> 14) + n);
    x.wrapping_mul(b) >> 16
}

fn arctan2(x: i16, y: i16) -> u16 {
    let (x, y) = (x as i32, y as i32);
    if y == 0 {
        return if x >= 0 { 0 } else { 0x8000 };
    }
    if x == 0 {
        return if y >= 0 { 0x4000 } else { 0xC000 };
    }
    let div = |a: i32, b: i32| (a << 14).wrapping_div(b);
    let v = if y >= 0 {
        if x >= 0 && x >= y {
            arctan(div(y, x))
        } else if x < 0 && -x >= y {
            arctan(div(y, x)) + 0x8000
        } else {
            0x4000 - arctan(div(x, y))
        }
    } else if x <= 0 && -x > -y {
        arctan(div(y, x)) + 0x8000
    } else if x > 0 && x >= -y {
        arctan(div(y, x)) + 0x10000
    } else {
        0xC000 - arctan(div(x, y))
    };
    v as u16
}
