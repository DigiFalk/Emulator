//! Cassettes: welke bank er zichtbaar is, het opslaggeheugen en de klok.

use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Chip {
    None,
    Mbc1,
    Mbc2,
    Mbc3,
    Mbc5,
    HuC1,
}

/// Klok van bijvoorbeeld Pokémon Gold en Silver. Loopt door als het spel uit staat.
struct Clock {
    /// Moment (in seconden sinds 1970) waarop de klok op nul stond.
    zero: u64,
    /// Stand toen hij werd stilgezet.
    halted: Option<u64>,
    carry: bool,
    latched: [u8; 5],
}

pub struct Cart {
    rom: Vec<u8>,
    ram: Vec<u8>,
    chip: Chip,
    battery: bool,
    clock: Option<Clock>,
    ram_on: bool,
    low: usize,
    high: usize,
    /// Bank van het opslaggeheugen, alleen MBC5.
    ram_bank: usize,
    mode: bool,
    latch: u8,
    pub changed: bool,
    pub color: bool,
}

const DAY: u64 = 86400;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

impl Clock {
    fn seconds(&self) -> u64 {
        self.halted.unwrap_or_else(|| now().saturating_sub(self.zero))
    }
    fn set(&mut self, seconds: u64) {
        match &mut self.halted {
            Some(at) => *at = seconds,
            None => self.zero = now().saturating_sub(seconds),
        }
    }
    fn regs(&mut self) -> [u8; 5] {
        let mut s = self.seconds();
        if s >= 512 * DAY {
            s %= 512 * DAY;
            self.carry = true;
            self.set(s);
        }
        let days = s / DAY;
        let flags = (days >> 8) as u8 & 1 | (self.halted.is_some() as u8) << 6 | (self.carry as u8) << 7;
        [(s % 60) as u8, (s / 60 % 60) as u8, (s / 3600 % 24) as u8, days as u8, flags]
    }
    fn write(&mut self, reg: usize, value: u8) {
        let mut r = self.regs();
        r[reg] = value;
        let days = r[3] as u64 | (r[4] as u64 & 1) << 8;
        let seconds = r[0] as u64 + r[1] as u64 * 60 + r[2] as u64 * 3600 + days * DAY;
        self.carry = r[4] & 0x80 != 0;
        self.halted = (r[4] & 0x40 != 0).then_some(seconds);
        self.set(seconds);
    }
}

impl Cart {
    pub fn new(mut rom: Vec<u8>, save: Option<&[u8]>) -> Result<Self, String> {
        if rom.len() < 0x150 {
            return Err("Dit is geen geldig Game Boy-spel".into());
        }
        let kind = rom[0x147];
        let chip = match kind {
            0x00 | 0x08 | 0x09 => Chip::None,
            0x01..=0x03 => Chip::Mbc1,
            0x05 | 0x06 => Chip::Mbc2,
            0x0F..=0x13 => Chip::Mbc3,
            0x19..=0x1E => Chip::Mbc5,
            0xFF => Chip::HuC1,
            _ => return Err(format!("Deze cassette heeft een bijzondere chip (type {kind:02X}) die onze kern nog niet kent")),
        };
        let size = match (chip, rom[0x149]) {
            (Chip::Mbc2, _) => 512,
            (_, 1) => 0x800,
            (_, 2) => 0x2000,
            (_, 3) => 0x8000,
            (_, 4) => 0x20000,
            (_, 5) => 0x10000,
            _ => 0,
        };
        // Zo klopt elke bank, ook bij een te kort bestand.
        rom.resize(rom.len().next_power_of_two().max(0x8000), 0xFF);
        let battery = matches!(kind, 0x03 | 0x06 | 0x09 | 0x0F | 0x10 | 0x13 | 0x1B | 0x1E | 0xFF);
        let clock = matches!(kind, 0x0F | 0x10).then(|| Clock { zero: now(), halted: None, carry: false, latched: [0; 5] });
        let color = rom[0x143] & 0x80 != 0;
        let mut cart = Self { rom, ram: vec![0xFF; size], chip, battery, clock, ram_on: false, low: 1, high: 0, ram_bank: 0, mode: false, latch: 0xFF, changed: false, color };
        if let Some(save) = save {
            cart.load(save);
        }
        Ok(cart)
    }

    /// Hetzelfde bestand als andere emulators: het geheugen, en daarachter eventueel de klok.
    fn load(&mut self, save: &[u8]) {
        let n = self.ram.len().min(save.len());
        self.ram[..n].copy_from_slice(&save[..n]);
        let Some((clock, tail)) = self.clock.as_mut().zip(save.get(self.ram.len()..)).filter(|(_, t)| t.len() >= 44) else { return };
        let word = |i: usize| u32::from_le_bytes(tail[i * 4..][..4].try_into().unwrap());
        let r: [u64; 5] = std::array::from_fn(|i| word(i) as u64);
        clock.latched = std::array::from_fn(|i| word(5 + i) as u8);
        let seconds = r[0] + r[1] * 60 + r[2] * 3600 + (r[3] | (r[4] & 1) << 8) * DAY;
        clock.carry = r[4] & 0x80 != 0;
        if r[4] & 0x40 != 0 {
            clock.halted = Some(seconds);
        } else {
            let high = tail.get(44..48).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
            let saved = word(10) as u64 | (high as u64) << 32;
            clock.zero = saved.min(now()).saturating_sub(seconds);
        }
    }

    pub fn save(&mut self) -> Option<Vec<u8>> {
        if !self.battery {
            return None;
        }
        let mut out = self.ram.clone();
        if let Some(clock) = &mut self.clock {
            let regs = clock.regs();
            regs.iter().chain(&clock.latched).for_each(|r| out.extend((*r as u32).to_le_bytes()));
            out.extend(now().to_le_bytes());
        }
        Some(out)
    }

    pub fn read(&self, addr: u16) -> u8 {
        let bank = match (self.chip, addr < 0x4000) {
            (Chip::Mbc1, true) => if self.mode { self.high << 5 } else { 0 },
            (_, true) => 0,
            (Chip::None, _) => 1,
            (Chip::Mbc1, _) => self.high << 5 | self.low,
            (Chip::Mbc5, _) => self.high << 8 | self.low,
            _ => self.low,
        };
        self.rom[(bank * 0x4000 + (addr as usize & 0x3FFF)) & (self.rom.len() - 1)]
    }

    pub fn write(&mut self, addr: u16, value: u8) {
        let v = value as usize;
        match (self.chip, addr >> 12) {
            (Chip::None, _) => {}
            (Chip::Mbc2, 0..=3) => {
                if addr & 0x100 == 0 {
                    self.ram_on = value & 15 == 10;
                } else {
                    self.low = (v & 15).max(1);
                }
            }
            (Chip::Mbc2, _) => {}
            (Chip::HuC1, 0 | 1) => self.ram_on = value & 15 != 14,
            (_, 0 | 1) => self.ram_on = value & 15 == 10,
            (Chip::Mbc1, 2 | 3) => self.low = (v & 31).max(1),
            (Chip::Mbc1, 4 | 5) => self.high = v & 3,
            (Chip::Mbc1, _) => self.mode = v & 1 != 0,
            (Chip::Mbc3, 2 | 3) => self.low = v.max(1),
            (Chip::Mbc3, 4 | 5) => self.high = v,
            (Chip::Mbc3, _) => {
                if std::mem::replace(&mut self.latch, value) == 0 && value == 1 {
                    if let Some(clock) = &mut self.clock {
                        clock.latched = clock.regs();
                    }
                }
            }
            (Chip::Mbc5, 2) => self.low = v,
            (Chip::Mbc5, 3) => self.high = v & 1,
            (Chip::Mbc5, 4 | 5) => self.ram_bank = v & 15,
            (Chip::Mbc5, _) => {}
            (Chip::HuC1, 2 | 3) => self.low = (v & 63).max(1),
            (Chip::HuC1, 4 | 5) => self.high = v & 3,
            (Chip::HuC1, _) => {}
        }
    }

    fn ram_at(&self, addr: u16) -> Option<usize> {
        if self.ram.is_empty() || !self.ram_on {
            return None;
        }
        let bank = match self.chip {
            Chip::Mbc1 if self.mode => self.high,
            Chip::Mbc3 | Chip::HuC1 => self.high,
            Chip::Mbc5 => self.ram_bank,
            _ => 0,
        };
        Some((bank * 0x2000 + (addr as usize & 0x1FFF)) % self.ram.len())
    }

    pub fn read_ram(&self, addr: u16) -> u8 {
        if self.chip == Chip::Mbc3 && self.high >= 8 {
            return match &self.clock {
                Some(clock) if self.ram_on && self.high <= 12 => clock.latched[self.high - 8],
                _ => 0xFF,
            };
        }
        let high = if self.chip == Chip::Mbc2 { 0xF0 } else { 0 };
        self.ram_at(addr).map_or(0xFF, |at| self.ram[at] | high)
    }

    pub fn write_ram(&mut self, addr: u16, value: u8) {
        if self.chip == Chip::Mbc3 && self.high >= 8 {
            if let Some(clock) = self.clock.as_mut().filter(|_| self.ram_on && self.high <= 12) {
                clock.write(self.high - 8, value);
                self.changed = true;
            }
            return;
        }
        if let Some(at) = self.ram_at(addr) {
            self.changed |= self.ram[at] != value;
            self.ram[at] = value;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(kind: u8, banks: usize, ram: u8) -> Vec<u8> {
        let mut rom = vec![0; banks * 0x4000];
        (0..banks).for_each(|b| (rom[b * 0x4000], rom[b * 0x4000 + 1]) = (b as u8, (b >> 8) as u8));
        (rom[0x147], rom[0x149]) = (kind, ram);
        rom
    }

    #[test]
    fn banks_switch() {
        let mut c = Cart::new(rom(0x03, 128, 3), None).unwrap();
        c.write(0x2000, 0);
        assert_eq!(c.read(0x4000), 1);
        c.write(0x2000, 0x12);
        c.write(0x4000, 2);
        assert_eq!((c.read(0x4000), c.read(0)), (0x52, 0));
        c.write(0x6000, 1);
        assert_eq!(c.read(0), 0x40);
        let mut c = Cart::new(rom(0x1B, 512, 4), None).unwrap();
        c.write(0x2000, 0x05);
        c.write(0x3000, 1);
        assert_eq!([c.read(0x4000), c.read(0x4001)], [5, 1]);
        c.write(0x0000, 0x0A);
        for bank in 0..16 {
            c.write(0x4000, bank);
            c.write_ram(0xA000, bank);
        }
        c.write(0x4000, 3);
        assert_eq!(c.read_ram(0xA000), 3);
    }

    #[test]
    fn save_and_clock_survive() {
        let mut c = Cart::new(rom(0x10, 128, 3), None).unwrap();
        c.write(0x0000, 0x0A);
        c.write_ram(0xA123, 77);
        for (reg, value) in [(8, 5), (9, 6), (10, 7), (11, 44), (12, 1)] {
            c.write(0x4000, reg);
            c.write_ram(0xA000, value);
        }
        assert!(c.changed);
        let save = c.save().unwrap();
        assert_eq!(save.len(), 0x8000 + 48);
        let mut c = Cart::new(rom(0x10, 128, 3), Some(&save)).unwrap();
        c.write(0x0000, 0x0A);
        c.write(0x6000, 0);
        c.write(0x6000, 1);
        assert_eq!(c.read_ram(0xA123), 77);
        let clock: Vec<u8> = (9..13).map(|r| { c.write(0x4000, r); c.read_ram(0xA000) }).collect();
        assert_eq!(clock, [6, 7, 44, 1]);
    }

    #[test]
    fn unknown_chips_say_so() {
        assert!(Cart::new(rom(0x22, 2, 0), None).is_err());
        assert!(Cart::new(vec![0; 10], None).is_err());
    }
}
