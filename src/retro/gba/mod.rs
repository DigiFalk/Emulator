//! Game Boy Advance. Het ingebouwde programma (BIOS) is nagemaakt, dus daar is geen bestand voor nodig.

mod bios;
mod clock;
mod cpu;
mod ppu;
mod save;

use super::psg::{Model, Psg, RATE};
use super::{Core, Keys};
use clock::Clock;
use cpu::Cpu;
use save::{Kind, Save};
use std::collections::VecDeque;

pub const WIDTH: usize = 240;
pub const HEIGHT: usize = 160;

const LINE: u64 = 1232;
const HBLANK: u64 = 1006;
/// Processortikken per geluidsmonster.
const SAMPLE: u64 = (1 << 24) / RATE as u64;

#[derive(Default, Clone, Copy)]
struct Timer {
    reload: u16,
    control: u16,
    /// Stand op tijdstip `since`.
    count: u16,
    since: u64,
}

impl Timer {
    fn shift(&self) -> u32 {
        [0, 6, 8, 10][self.control as usize & 3]
    }
    /// Loopt op de klok, en niet op de timer ervoor.
    fn running(&self) -> bool {
        self.control & 0x84 == 0x80
    }
    fn overflow(&self) -> u64 {
        if self.running() { self.since + ((0x10000 - self.count as u64) << self.shift()) } else { u64::MAX }
    }
    fn now(&self, clock: u64) -> u16 {
        if self.running() { self.count.wrapping_add((clock.saturating_sub(self.since) >> self.shift()) as u16) } else { self.count }
    }
}

#[derive(Default, Clone, Copy)]
struct Dma {
    from: u32,
    to: u32,
    left: u32,
    active: bool,
    first: bool,
    /// Vult een geluidsbuffer: altijd vier woorden naar hetzelfde adres.
    sound: bool,
}

pub struct Gba {
    cpu: Cpu,
    rom: Vec<u8>,
    bios: Vec<u8>,
    ewram: Vec<u8>,
    iwram: Vec<u8>,
    pal: [u8; 0x400],
    vram: Vec<u8>,
    oam: [u8; 0x400],
    io: [u16; 0x200],
    save: Save,
    rtc: Option<Clock>,
    clock: u64,
    next: u64,
    /// Begin van de lopende beeldlijn, en of daarvan het einde al getekend is.
    line_at: u64,
    in_hblank: bool,
    line: u16,
    frame_done: bool,
    turn: [[i32; 2]; 2],
    drawing: Vec<u16>,
    screen: Vec<u16>,
    timers: [Timer; 4],
    dma: [Dma; 4],
    dma_busy: bool,
    dma_last: u32,
    halted: bool,
    waiting: bool,
    irq_ready: bool,
    /// Wat je leest waar niets is: de laatst opgehaalde instructie.
    open: u32,
    bios_open: u32,
    /// Kosten van een toegang per gebied: los en aansluitend, voor 16 en 32 bits.
    cost: [[[u64; 16]; 2]; 2],
    prefetch: bool,
    /// Voorsprong van het vooruitlezen uit de cassette, in tikken.
    ahead: u64,
    jumping: bool,
    psg: Psg,
    sound_at: u64,
    sequencer: u32,
    fifo: [VecDeque<i8>; 2],
    level: [i32; 2],
    sum: [i32; 2],
    sum_at: u64,
    sound: Vec<[f32; 2]>,
}

impl Gba {
    pub fn new(mut rom: Vec<u8>, save: Option<&[u8]>) -> Result<Self, String> {
        if rom.len() < 0xC0 || rom.len() > 32 << 20 {
            return Err("Dit is geen geldig Game Boy Advance-spel".into());
        }
        let kind = save::detect(&rom);
        let rtc = rom.windows(8).step_by(4).any(|w| w == b"SIIRTC_V").then(Clock::new);
        rom.resize(rom.len().next_multiple_of(4), 0xFF);
        let mut gba = Self {
            cpu: Cpu::new(),
            rom,
            bios: bios::code(),
            ewram: vec![0; 0x40000],
            iwram: vec![0; 0x8000],
            pal: [0; 0x400],
            vram: vec![0; 0x18000],
            oam: [0; 0x400],
            io: [0; 0x200],
            save: Save::new(kind, save),
            rtc,
            clock: 0,
            next: 0,
            line_at: 0,
            in_hblank: false,
            line: 0,
            frame_done: false,
            turn: [[0; 2]; 2],
            drawing: vec![0; WIDTH * HEIGHT],
            screen: vec![0; WIDTH * HEIGHT],
            timers: Default::default(),
            dma: Default::default(),
            dma_busy: false,
            dma_last: 0,
            halted: false,
            waiting: false,
            irq_ready: false,
            open: 0,
            bios_open: 0xE129_F000,
            cost: [[[1; 16]; 2]; 2],
            prefetch: false,
            ahead: 0,
            jumping: false,
            psg: Psg::new(Model::Gba),
            sound_at: SAMPLE,
            sequencer: 0,
            fifo: Default::default(),
            level: [0; 2],
            sum: [0; 2],
            sum_at: 0,
            sound: Vec::new(),
        };
        for (at, value) in [(0x00, 0x80), (0x20, 0x100), (0x26, 0x100), (0x30, 0x100), (0x36, 0x100), (0x88, 0x200), (0x130, 0x3FF), (0x134, 0x8000), (0x300, 1)] {
            gba.io[at / 2] = value;
        }
        gba.set_costs(0);
        gba.schedule();
        gba.jump(0x0800_0000);
        Ok(gba)
    }

    fn io16(&self, at: u32) -> u16 {
        self.io[at as usize / 2]
    }

    fn set_costs(&mut self, control: u16) {
        const FIRST: [u64; 4] = [5, 4, 3, 9];
        let c = control as usize;
        for (region, n, s) in [(2, 3, 3), (5, 1, 1), (6, 1, 1)] {
            self.cost[0][0][region] = n;
            self.cost[0][1][region] = s;
            self.cost[1][0][region] = n + s;
            self.cost[1][1][region] = s * 2;
        }
        for (i, slow) in [3u64, 5, 9].into_iter().enumerate() {
            let (n, s) = (FIRST[c >> (2 + i * 3) & 3], if c >> (4 + i * 3) & 1 != 0 { 2 } else { slow });
            for region in [8 + i * 2, 9 + i * 2] {
                self.cost[0][0][region] = n;
                self.cost[0][1][region] = s;
                self.cost[1][0][region] = n + s;
                self.cost[1][1][region] = s * 2;
            }
        }
        for region in [14, 15] {
            for (wide, seq) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                self.cost[wide][seq][region] = FIRST[c & 3];
            }
        }
        self.prefetch = c & 0x4000 != 0;
    }

    fn idle(&mut self, cycles: u32) {
        self.clock += cycles as u64;
        self.ahead += cycles as u64;
    }

    fn pay(&mut self, at: u32, wide: bool, seq: bool) {
        let region = (at >> 24 & 15) as usize;
        let cost = self.cost[wide as usize][seq as usize][region];
        self.clock += cost;
        // Terwijl de processor elders bezig is leest de cassette vast vooruit.
        self.ahead = if region >= 8 { 0 } else { self.ahead + cost };
    }

    /// Haalt een instructie op.
    fn fetch(&mut self, at: u32, size: u32, seq: bool) -> u32 {
        let region = (at >> 24) as usize;
        let wide = size == 4;
        if (8..14).contains(&region) {
            let s = self.cost[0][1][region];
            // Na een geheugentoegang gaat het vooruitlezen gewoon door, maar na een sprong niet.
            if self.prefetch && !self.jumping {
                let need = s * (size as u64 / 2);
                let have = self.ahead.min(s * 8);
                let cost = need.saturating_sub(have).max(1);
                self.ahead = (have + cost).saturating_sub(need);
                self.clock += cost;
            } else {
                self.ahead = 0;
                self.clock += self.cost[wide as usize][seq as usize][region];
            }
            let i = (at & 0x1FF_FFFF) as usize;
            let v = match (self.rom.get(i..i + size as usize), wide) {
                (Some(b), true) => u32::from_le_bytes(b.try_into().unwrap()),
                (Some(b), false) => u16::from_le_bytes(b.try_into().unwrap()) as u32,
                _ => self.peek32(at & !3) >> if wide { 0 } else { (at & 2) * 8 } & if wide { !0 } else { 0xFFFF },
            };
            self.open = if wide { v } else { v | v << 16 };
            return v;
        }
        self.pay(at, wide, seq);
        let v = match region {
            0 if at < 0x4000 => {
                let b = &self.bios[at as usize & !3..][..4];
                self.bios_open = u32::from_le_bytes(b.try_into().unwrap());
                self.bios_open
            }
            3 => {
                let b = &self.iwram[at as usize & 0x7FFC..][..4];
                u32::from_le_bytes(b.try_into().unwrap())
            }
            _ => self.peek32(at & !3),
        };
        let v = if wide { v } else { v >> ((at & 2) * 8) & 0xFFFF };
        self.open = if wide { v } else { v | v << 16 };
        v
    }

    fn vram_at(at: u32) -> usize {
        let at = at as usize & 0x1FFFF;
        if at >= 0x18000 { at - 0x8000 } else { at }
    }

    /// Leest zonder dat het tijd kost.
    fn peek32(&mut self, at: u32) -> u32 {
        let word = |m: &[u8], i: usize| u32::from_le_bytes(m[i..i + 4].try_into().unwrap());
        let i = at as usize & !3;
        match at >> 24 {
            0 if at < 0x4000 => {
                if self.cpu.r[15] < 0x4000 { word(&self.bios, i) } else { self.bios_open }
            }
            2 => word(&self.ewram, i & 0x3FFFF),
            3 => word(&self.iwram, i & 0x7FFF),
            4 if at & 0xFF_FFFF < 0x400 => self.read_io(at & 0x3FC) as u32 | (self.read_io(at & 0x3FC | 2) as u32) << 16,
            5 => word(&self.pal, i & 0x3FF),
            6 => word(&self.vram, Self::vram_at(at & !3)),
            7 => word(&self.oam, i & 0x3FF),
            8..=13 => self.peek_rom(at & !3) as u32 | (self.peek_rom(at & !3 | 2) as u32) << 16,
            14 | 15 => self.save.read(at) as u32 * 0x0101_0101,
            _ => if self.dma_busy { self.dma_last } else { self.open },
        }
    }

    fn peek_rom(&mut self, at: u32) -> u16 {
        if at >> 24 == 13 && self.is_eeprom(at) {
            return self.save.read_bit();
        }
        if let Some(v) = self.rtc.as_ref().filter(|_| at & 0x1FF_FFF0 == 0xC0).and_then(|c| c.read(at)) {
            return v;
        }
        let i = at as usize & 0x1FF_FFFE;
        self.rom.get(i..i + 2).map_or((at >> 1) as u16, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn is_eeprom(&self, at: u32) -> bool {
        self.save.kind == Kind::Eeprom && (self.rom.len() <= 16 << 20 || at & 0xFF_FFFF >= 0xFF_FF00)
    }

    fn read32(&mut self, at: u32, seq: bool) -> u32 {
        self.pay(at, true, seq);
        // Alles behalve de opslag negeert de laagste bits; die herhaalt de byte.
        self.peek32(if at >> 25 == 7 { at } else { at & !3 })
    }

    fn read16(&mut self, at: u32, seq: bool) -> u16 {
        self.pay(at, false, seq);
        self.peek16(at)
    }

    fn peek16(&mut self, at: u32) -> u16 {
        match at >> 24 {
            4 if at & 0xFF_FFFF < 0x400 => self.read_io(at & 0x3FE),
            8..=13 => self.peek_rom(at & !1),
            14 | 15 => self.save.read(at) as u16 * 0x101,
            _ => (self.peek32(at & !3) >> ((at & 2) * 8)) as u16,
        }
    }

    fn read8(&mut self, at: u32) -> u8 {
        self.pay(at, false, false);
        if at >> 25 == 7 { self.save.read(at) } else { (self.peek16(at & !1) >> ((at & 1) * 8)) as u8 }
    }

    fn write32(&mut self, at: u32, v: u32, seq: bool) {
        self.pay(at, true, seq);
        let i = at as usize & !3;
        let bytes = v.to_le_bytes();
        match at >> 24 {
            2 => self.ewram[i & 0x3FFFF..][..4].copy_from_slice(&bytes),
            3 => self.iwram[i & 0x7FFF..][..4].copy_from_slice(&bytes),
            14 | 15 => self.save.write(at, bytes[at as usize & 3]),
            _ => {
                self.poke16(at & !3, v as u16);
                self.poke16(at & !3 | 2, (v >> 16) as u16);
            }
        }
    }

    fn write16(&mut self, at: u32, v: u16, seq: bool) {
        self.pay(at, false, seq);
        if at >> 25 == 7 { self.save.write(at, v.to_le_bytes()[at as usize & 1]) } else { self.poke16(at & !1, v) }
    }

    fn poke16(&mut self, at: u32, v: u16) {
        let (i, bytes) = (at as usize, v.to_le_bytes());
        match at >> 24 {
            2 => self.ewram[i & 0x3FFFF..][..2].copy_from_slice(&bytes),
            3 => self.iwram[i & 0x7FFF..][..2].copy_from_slice(&bytes),
            4 if at & 0xFF_FFFF < 0x400 => self.write_io(at & 0x3FE, v),
            5 => self.pal[i & 0x3FF..][..2].copy_from_slice(&bytes),
            6 => self.vram[Self::vram_at(at)..][..2].copy_from_slice(&bytes),
            7 => self.oam[i & 0x3FF..][..2].copy_from_slice(&bytes),
            8 if at & 0x1FF_FFF0 == 0xC0 => {
                if let Some(clock) = &mut self.rtc {
                    clock.write(at, v);
                }
            }
            13 if self.is_eeprom(at) => self.save.write_bit(v & 1 != 0),
            _ => {}
        }
    }

    fn write8(&mut self, at: u32, v: u8) {
        self.pay(at, false, false);
        let i = at as usize;
        match at >> 24 {
            2 => self.ewram[i & 0x3FFFF] = v,
            3 => self.iwram[i & 0x7FFF] = v,
            4 if at & 0xFF_FFFF < 0x400 => self.write_io8(at & 0x3FF, v),
            // Het beeldgeheugen kent geen losse bytes: je krijgt hem dubbel, of helemaal niet.
            5 => self.poke16(at & !1, v as u16 * 0x101),
            6 => {
                let limit = if self.io16(0) & 7 >= 3 { 0x14000 } else { 0x10000 };
                if Self::vram_at(at) < limit {
                    self.poke16(at & !1, v as u16 * 0x101);
                }
            }
            14 | 15 => self.save.write(at, v),
            _ => {}
        }
    }

    // ---- registers ----

    fn read_io(&mut self, at: u32) -> u16 {
        let value = self.io16(at);
        match at {
            0x04 => value & 0xFFF8 | (self.line >= 160 && self.line < 227) as u16 | (self.in_hblank as u16) << 1 | ((self.line == value >> 8) as u16) << 2,
            0x06 => self.line,
            0x00 | 0x02 | 0x0C | 0x0E | 0x50 | 0x52 => value,
            0x08 | 0x0A => value & 0xDFFF,
            0x48 | 0x4A => value & 0x3F3F,
            0x60..=0x81 | 0x84 | 0x90..=0x9F => {
                self.sync_sound();
                let read = |reg: Option<u8>| reg.map_or(0, |r| self.psg.read(r) as u16);
                match at {
                    0x84 => self.psg.read(0x26) as u16,
                    _ => read(psg_reg(at)) | read(psg_reg(at + 1)) << 8,
                }
            }
            0x82 => value & 0x770F,
            0x88 => value,
            0x86 | 0x8A => 0,
            0xB8 | 0xC4 | 0xD0 | 0xDC => 0,
            0xBA | 0xC6 | 0xD2 => value & 0xF7E0,
            0xDE => value & 0xFFE0,
            0x100 | 0x104 | 0x108 | 0x10C => self.timers[(at as usize - 0x100) / 4].now(self.clock),
            0x102 | 0x106 | 0x10A | 0x10E => self.timers[(at as usize - 0x100) / 4].control,
            0x120..=0x12B | 0x130 | 0x132 | 0x134 | 0x140 | 0x150..=0x159 | 0x200..=0x209 | 0x300 => value,
            0x136 | 0x142 | 0x15A | 0x20A | 0x302 => 0,
            _ => if self.dma_busy { self.dma_last as u16 } else { (self.open >> ((at & 2) * 8)) as u16 },
        }
    }

    fn write_io8(&mut self, at: u32, v: u8) {
        let (even, shift) = (at & !1, (at & 1) * 8);
        match at {
            0x60..=0x81 | 0x84 | 0x90..=0x9F => {
                self.sync_sound();
                self.write_sound(at, v);
            }
            0xA0..=0xA7 => self.fifo[(at as usize - 0xA0) / 4].push_back(v as i8),
            // Een byte hier wist alleen zijn eigen acht.
            0x202 | 0x203 => self.write_io(0x202, (v as u16) << shift),
            0x301 if v & 0x80 == 0 => self.halt(),
            0x301 => {}
            _ => {
                let old = match at {
                    0x100..=0x10F if at & 2 == 0 => self.timers[(at as usize - 0x100) / 4].reload,
                    _ => self.io16(even),
                };
                self.write_io(even, old & !(0xFF << shift) | (v as u16) << shift);
            }
        }
    }

    fn write_sound(&mut self, at: u32, v: u8) {
        if let Some(reg) = psg_reg(at) {
            self.psg.write(reg, v);
        } else if at == 0x84 {
            self.psg.write(0x26, v);
            if v & 0x80 == 0 {
                self.fifo.iter_mut().for_each(VecDeque::clear);
                self.level = [0; 2];
            }
        }
    }

    fn write_io(&mut self, at: u32, v: u16) {
        let i = at as usize / 2;
        match at {
            0x04 => self.io[i] = v & 0xFF38,
            0x06 | 0x130 => {}
            0x28..=0x2F | 0x38..=0x3F => {
                self.io[i] = v;
                let (bg, axis, low) = ((at as usize - 0x28) / 16, at as usize >> 2 & 1, at as usize & !3);
                let full = self.io[low / 2] as u32 | (self.io[low / 2 + 1] as u32) << 16;
                self.turn[bg][axis] = (full << 4) as i32 >> 4;
            }
            0x60..=0x81 | 0x84 | 0x90..=0x9F => {
                self.sync_sound();
                let [low, high] = v.to_le_bytes();
                self.write_sound(at, low);
                self.write_sound(at + 1, high);
            }
            0x82 => {
                self.sync_sound();
                self.io[i] = v;
                for (f, fifo) in self.fifo.iter_mut().enumerate() {
                    if v >> (11 + f * 4) & 1 != 0 {
                        fifo.clear();
                    }
                }
            }
            0xA0..=0xA7 => v.to_le_bytes().iter().for_each(|b| {
                let fifo = &mut self.fifo[(at as usize - 0xA0) / 4];
                if fifo.len() < 32 {
                    fifo.push_back(*b as i8);
                }
            }),
            0xBA | 0xC6 | 0xD2 | 0xDE => {
                let n = (at as usize - 0xBA) / 12;
                let old = std::mem::replace(&mut self.io[i], v);
                if v & 0x8000 == 0 {
                    self.dma[n].active = false;
                    self.update_dma();
                } else if old & 0x8000 == 0 {
                    self.start_dma(n);
                }
            }
            0x100 | 0x104 | 0x108 | 0x10C => self.timers[(at as usize - 0x100) / 4].reload = v,
            0x102 | 0x106 | 0x10A | 0x10E => {
                let t = &mut self.timers[(at as usize - 0x100) / 4];
                t.count = t.now(self.clock);
                let old = std::mem::replace(&mut t.control, v & if at == 0x102 { 0xC3 } else { 0xC7 });
                t.since = self.clock;
                if old & 0x80 == 0 && v & 0x80 != 0 {
                    t.count = t.reload;
                    // Hij begint twee tikken later te lopen.
                    t.since += 2;
                }
                self.schedule();
            }
            0x128 => {
                // Er hangt geen tweede console aan de kabel: de overdracht is meteen klaar, zonder antwoord.
                self.io[i] = v & !0x80;
                if v & 0x80 != 0 {
                    self.io[0x120 / 2..0x128 / 2].fill(0xFFFF);
                    if v & 0x4000 != 0 {
                        self.raise(7);
                    }
                }
            }
            0x200 | 0x208 => {
                self.io[i] = v;
                self.check_irq();
            }
            0x202 => {
                self.io[i] &= !v;
                self.check_irq();
            }
            0x204 => {
                self.io[i] = v & 0x5FFF;
                self.set_costs(v);
            }
            0x300 => {
                self.io[i] |= v & 1;
            }
            _ => self.io[i] = v,
        }
    }

    fn raise(&mut self, irq: u32) {
        self.io[0x202 / 2] |= 1 << irq;
        self.check_irq();
    }

    /// Slaapt tot de volgende onderbreking; was die er al, dan gaan we meteen door.
    fn halt(&mut self) {
        self.halted = true;
        self.check_irq();
    }

    fn check_irq(&mut self) {
        let hit = self.io[0x200 / 2] & self.io[0x202 / 2] & 0x3FFF != 0;
        self.irq_ready = hit && self.io[0x208 / 2] & 1 != 0;
        if hit {
            self.halted = false;
        }
    }

    // ---- kopiëren ----

    fn start_dma(&mut self, n: usize) {
        let base = 0xB0 / 2 + n * 6;
        let long = |i: usize| self.io[i] as u32 | (self.io[i + 1] as u32) << 16;
        let (from, to) = (long(base) & if n == 0 { 0x07FF_FFFF } else { 0x0FFF_FFFF }, long(base + 2) & if n == 3 { 0x0FFF_FFFF } else { 0x07FF_FFFF });
        let control = self.io[base + 5];
        self.dma[n] = Dma { from, to, left: self.dma_count(n), ..Default::default() };
        if n == 3 && to >> 24 == 13 && self.is_eeprom(to) {
            self.save.eeprom_length(self.dma[n].left);
        }
        if control >> 12 & 3 == 0 {
            self.trigger(n);
        }
    }

    fn dma_count(&self, n: usize) -> u32 {
        let max = if n == 3 { 0x10000 } else { 0x4000 };
        match self.io[0xB8 / 2 + n * 6] as u32 & (max - 1) {
            0 => max,
            count => count,
        }
    }

    fn trigger(&mut self, n: usize) {
        let control = self.io[0xBA / 2 + n * 6];
        let d = &mut self.dma[n];
        (d.active, d.first) = (true, true);
        d.sound = control >> 12 & 3 == 3 && (1..3).contains(&n);
        if d.sound {
            d.left = 4;
        }
        self.dma_busy = true;
    }

    /// Start alle kanalen die op dit moment wachten: 1 is het eind van het beeld, 2 van een lijn.
    fn trigger_at(&mut self, timing: u16) {
        for n in 0..4 {
            let control = self.io[0xBA / 2 + n * 6];
            if control & 0x8000 != 0 && control >> 12 & 3 == timing {
                self.trigger(n);
            }
        }
    }

    fn update_dma(&mut self) {
        self.dma_busy = self.dma.iter().any(|d| d.active);
    }

    /// Kopieert één stukje; het laagste kanaal gaat voor.
    fn dma_step(&mut self) {
        let Some(n) = self.dma.iter().position(|d| d.active) else { return self.dma_busy = false };
        let d = self.dma[n];
        let control = self.io[0xBA / 2 + n * 6];
        let wide = d.sound || control & 0x400 != 0;
        let size = if wide { 4 } else { 2 };
        if d.first {
            self.clock += 2;
        }
        let readable = d.from >= 0x0200_0000;
        if wide {
            if readable {
                self.dma_last = self.read32(d.from & !3, !d.first);
            }
            self.write32(d.to & !3, self.dma_last, !d.first);
        } else {
            if readable {
                self.dma_last = self.read16(d.from & !1, !d.first) as u32 * 0x1_0001;
            }
            self.write16(d.to & !1, self.dma_last as u16, !d.first);
        }
        let step = |kind: u16, at: u32| match kind & 3 {
            0 | 3 => at.wrapping_add(size),
            1 => at.wrapping_sub(size),
            _ => at,
        };
        let d = &mut self.dma[n];
        d.first = false;
        // Uit de cassette lezen gaat altijd vooruit.
        d.from = step(if (8..14).contains(&(d.from >> 24)) { 0 } else { control >> 7 }, d.from);
        if !d.sound {
            d.to = step(control >> 5, d.to);
        }
        d.left -= 1;
        if d.left > 0 {
            return;
        }
        d.active = false;
        if control & 0x200 != 0 && control >> 12 & 3 != 0 {
            let left = self.dma_count(n);
            self.dma[n].left = left;
            if control >> 5 & 3 == 3 {
                let base = 0xB4 / 2 + n * 6;
                self.dma[n].to = self.io[base] as u32 | (self.io[base + 1] as u32) << 16;
            }
        } else {
            self.io[0xBA / 2 + n * 6] &= !0x8000;
        }
        if control & 0x4000 != 0 {
            self.raise(8 + n as u32);
        }
        self.update_dma();
    }

    // ---- tijd ----

    fn schedule(&mut self) {
        let video = self.line_at + if self.in_hblank { LINE } else { HBLANK };
        self.next = self.timers.iter().map(Timer::overflow).fold(video, u64::min);
    }

    /// Verwerkt alles wat tot nu toe had moeten gebeuren, op volgorde.
    fn events(&mut self) {
        while self.clock >= self.next {
            let at = self.next;
            let video = self.line_at + if self.in_hblank { LINE } else { HBLANK };
            if at == video {
                self.video();
            } else if let Some(n) = self.timers.iter().position(|t| t.overflow() == at) {
                self.timers[n].since = at;
                self.timer_overflow(n, at);
            }
            self.schedule();
        }
    }

    /// Voor lange taken van de BIOS: laat de rest van het apparaat intussen doorlopen.
    fn catch_up(&mut self) {
        if self.clock >= self.next {
            self.events();
            while self.dma_busy {
                self.dma_step();
            }
        }
    }

    fn timer_overflow(&mut self, n: usize, at: u64) {
        self.timers[n].count = self.timers[n].reload;
        if self.timers[n].control & 0x40 != 0 {
            self.raise(3 + n as u32);
        }
        if n < 2 {
            self.feed_sound(n, at);
        }
        if let Some(next) = self.timers.get_mut(n + 1).filter(|t| t.control & 0x84 == 0x84) {
            next.count = next.count.wrapping_add(1);
            if next.count == 0 {
                self.timer_overflow(n + 1, at);
            }
        }
    }

    fn video(&mut self) {
        let status = self.io[2];
        if !self.in_hblank {
            self.in_hblank = true;
            if self.line < 160 {
                self.draw_line(self.line as usize);
                self.trigger_at(2);
            }
            // Kanaal 3 kan ook meelopen met het tekenen.
            if (2..162).contains(&self.line) && self.io[0xDE / 2] & 0xB000 == 0xB000 {
                self.trigger(3);
            }
            if status & 0x10 != 0 {
                self.raise(1);
            }
            return;
        }
        self.in_hblank = false;
        self.line_at += LINE;
        self.line = (self.line + 1) % 228;
        if self.line == 160 {
            self.frame_done = true;
            for bg in 0..2 {
                for axis in 0..2 {
                    let i = 0x28 / 2 + bg * 8 + axis * 2;
                    self.turn[bg][axis] = ((self.io[i] as u32 | (self.io[i + 1] as u32) << 16) << 4) as i32 >> 4;
                }
            }
            self.trigger_at(1);
            if status & 8 != 0 {
                self.raise(0);
            }
        }
        if self.line == status >> 8 && status & 0x20 != 0 {
            self.raise(2);
        }
    }

    // ---- geluid ----

    /// Timer `n` liep over: de buffers die erop lopen geven hun volgende monster.
    fn feed_sound(&mut self, n: usize, at: u64) {
        let control = self.io[0x82 / 2];
        if !self.psg.on {
            return;
        }
        for f in 0..2 {
            if control >> (10 + f * 4) & 1 != n as u16 {
                continue;
            }
            self.sound_to(at);
            if let Some(v) = self.fifo[f].pop_front() {
                self.level[f] = v as i32;
            }
            if self.fifo[f].len() <= 16 {
                for d in 1..3 {
                    let regs = 0xB0 / 2 + d * 6;
                    if self.io[regs + 5] & 0xB000 == 0xB000 && self.dma[d].to & 0x0FFF_FFFC == 0x0400_00A0 + f as u32 * 4 {
                        self.trigger(d);
                    }
                }
            }
        }
    }

    fn sync_sound(&mut self) {
        self.sound_to(self.clock);
    }

    fn sound_to(&mut self, clock: u64) {
        while self.sum_at < clock {
            let to = clock.min(self.sound_at);
            let n = (to - self.sum_at) as i32;
            (0..2).for_each(|f| self.sum[f] += self.level[f] * n);
            self.sum_at = to;
            if to == self.sound_at {
                self.sound_at += SAMPLE;
                self.mix();
            }
        }
    }

    fn mix(&mut self) {
        self.psg.run(super::psg::TICKS);
        self.sequencer += 1;
        if self.sequencer.is_multiple_of(RATE / 512) {
            self.psg.clock();
        }
        let psg = self.psg.samples.pop().unwrap_or_default();
        let control = self.io[0x82 / 2];
        let direct = [0, 1].map(|f| self.sum[f] as f32 / SAMPLE as f32 * if control >> (2 + f) & 1 != 0 { 4.0 } else { 2.0 });
        self.sum = [0; 2];
        let part = [0.25, 0.5, 1.0, 0.0][control as usize & 3];
        let on = self.psg.on;
        self.sound.push([0, 1].map(|side| {
            let mut v = psg[side] as f32 * (512.0 / 480.0) * part;
            for (f, direct) in direct.iter().enumerate() {
                // Bit 9 is links en bit 8 rechts.
                if control >> (9 - side + f * 4) & 1 != 0 {
                    v += direct;
                }
            }
            if on { (v / 512.0).clamp(-1.0, 1.0) } else { 0.0 }
        }));
    }
}

/// Waar een geluidsregister op de gewone Game Boy zat.
fn psg_reg(at: u32) -> Option<u8> {
    Some(match at {
        0x60 => 0x10,
        0x62..=0x63 => at as u8 - 0x62 + 0x11,
        0x64..=0x65 => at as u8 - 0x64 + 0x13,
        0x68..=0x69 => at as u8 - 0x68 + 0x16,
        0x6C..=0x6D => at as u8 - 0x6C + 0x18,
        0x70 => 0x1A,
        0x72..=0x73 => at as u8 - 0x72 + 0x1B,
        0x74..=0x75 => at as u8 - 0x74 + 0x1D,
        0x78..=0x79 => at as u8 - 0x78 + 0x20,
        0x7C..=0x7D => at as u8 - 0x7C + 0x22,
        0x80..=0x81 => at as u8 - 0x80 + 0x24,
        0x90..=0x9F => at as u8 - 0x90 + 0x30,
        _ => return None,
    })
}

impl Core for Gba {
    fn frame(&mut self, keys: Keys) {
        self.io[0x130 / 2] = !keys.0 & 0x3FF;
        let watch = self.io[0x132 / 2];
        let (held, wanted) = (keys.0 & 0x3FF, watch & 0x3FF);
        if watch & 0x4000 != 0 && if watch & 0x8000 != 0 { held & wanted == wanted } else { held & wanted != 0 } {
            self.raise(12);
        }
        self.frame_done = false;
        while !self.frame_done {
            if self.dma_busy {
                self.dma_step();
            } else if self.halted {
                self.clock = self.clock.max(self.next);
            } else {
                self.step();
            }
            if self.clock >= self.next {
                self.events();
            }
        }
        self.sync_sound();
    }

    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn screen(&self) -> &[u16] {
        &self.screen
    }

    fn take_sound(&mut self, out: &mut Vec<[f32; 2]>) {
        out.append(&mut self.sound);
    }

    fn take_save(&mut self, force: bool) -> Option<Vec<u8>> {
        (std::mem::take(&mut self.save.changed) || force).then(|| self.save.file()).flatten()
    }
}
