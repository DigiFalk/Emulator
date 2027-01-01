//! Opslag in de cassette: SRAM, flash of EEPROM. Welke het is staat als tekst in het spel.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Nog niet bekend; wordt SRAM zodra een spel er iets in zet.
    None,
    Sram,
    Flash64,
    Flash128,
    Eeprom,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Flash {
    Ready,
    Step1,
    Step2,
    Program,
    Bank,
}

pub struct Save {
    pub kind: Kind,
    pub data: Vec<u8>,
    pub changed: bool,
    flash: Flash,
    id: bool,
    erase: bool,
    bank: usize,
    /// Bits die binnenkomen bij EEPROM.
    bits: Vec<bool>,
    /// Zoveel bits heeft een adres: 6 bij 512 bytes, 14 bij 8 kB. Nul is nog onbekend.
    address_bits: usize,
    out: u64,
    out_left: u32,
}

pub fn detect(rom: &[u8]) -> Kind {
    let has = |text: &[u8]| rom.windows(text.len()).step_by(4).any(|w| w == text);
    if has(b"FLASH1M_V") {
        Kind::Flash128
    } else if has(b"FLASH_V") || has(b"FLASH512_V") {
        Kind::Flash64
    } else if has(b"EEPROM_V") {
        Kind::Eeprom
    } else if has(b"SRAM_V") || has(b"SRAM_F_V") {
        Kind::Sram
    } else {
        Kind::None
    }
}

impl Save {
    pub fn new(mut kind: Kind, save: Option<&[u8]>) -> Self {
        if kind == Kind::None && save.is_some_and(|s| !s.is_empty()) {
            kind = Kind::Sram;
        }
        let size = match kind {
            Kind::None => 0,
            Kind::Sram => 0x8000,
            Kind::Flash64 => 0x10000,
            Kind::Flash128 => 0x20000,
            Kind::Eeprom => 0x2000,
        };
        let mut data = vec![0xFF; size];
        let mut address_bits = 0;
        if let Some(save) = save {
            let n = size.min(save.len());
            data[..n].copy_from_slice(&save[..n]);
            if kind == Kind::Eeprom && !save.is_empty() {
                address_bits = if save.len() <= 512 { 6 } else { 14 };
            }
        }
        Self { kind, data, changed: false, flash: Flash::Ready, id: false, erase: false, bank: 0, bits: Vec::new(), address_bits, out: 0, out_left: 0 }
    }

    /// Wat er in het bestand hoort.
    pub fn file(&self) -> Option<Vec<u8>> {
        match self.kind {
            Kind::None => None,
            Kind::Eeprom if self.address_bits == 6 => Some(self.data[..512].to_vec()),
            _ => Some(self.data.clone()),
        }
    }

    pub fn read(&self, at: u32) -> u8 {
        let at = at as usize & 0xFFFF;
        match self.kind {
            Kind::Sram => self.data[at & 0x7FFF],
            Kind::Flash64 | Kind::Flash128 if self.id && at < 2 => match self.kind {
                Kind::Flash128 => [0x62, 0x13][at],
                _ => [0x32, 0x1B][at],
            },
            Kind::Flash64 | Kind::Flash128 => self.data[self.bank * 0x10000 + at],
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, at: u32, v: u8) {
        let at = at as usize & 0xFFFF;
        match self.kind {
            Kind::None => {
                (self.kind, self.data) = (Kind::Sram, vec![0xFF; 0x8000]);
                self.write(at as u32, v);
            }
            Kind::Sram => {
                self.changed |= self.data[at & 0x7FFF] != v;
                self.data[at & 0x7FFF] = v;
            }
            Kind::Eeprom => {}
            _ => self.write_flash(at, v),
        }
    }

    fn write_flash(&mut self, at: usize, v: u8) {
        let base = self.bank * 0x10000;
        let old = std::mem::replace(&mut self.flash, Flash::Ready);
        match old {
            Flash::Program => {
                self.data[base + at] &= v;
                self.changed = true;
            }
            Flash::Bank => {
                if at == 0 && self.kind == Kind::Flash128 {
                    self.bank = v as usize & 1;
                }
            }
            Flash::Ready if (at, v) == (0x5555, 0xAA) => self.flash = Flash::Step1,
            Flash::Ready if v == 0xF0 => self.id = false,
            Flash::Step1 if (at, v) == (0x2AAA, 0x55) => self.flash = Flash::Step2,
            Flash::Step2 if v == 0x30 && self.erase => {
                self.data[base + (at & 0xF000)..][..0x1000].fill(0xFF);
                (self.erase, self.changed) = (false, true);
            }
            Flash::Step2 if at == 0x5555 => match v {
                0x10 if self.erase => {
                    self.data.fill(0xFF);
                    (self.erase, self.changed) = (false, true);
                }
                0x80 => self.erase = true,
                0x90 => self.id = true,
                0xA0 => self.flash = Flash::Program,
                0xB0 => self.flash = Flash::Bank,
                _ => (self.id, self.erase) = (false, false),
            },
            _ => {}
        }
    }

    /// Een kopie naar EEPROM van `count` bits verraadt hoe groot hij is.
    pub fn eeprom_length(&mut self, count: u32) {
        match count {
            9 | 73 => self.address_bits = 6,
            17 | 81 => self.address_bits = 14,
            _ => {}
        }
    }

    pub fn read_bit(&mut self) -> u16 {
        if self.out_left == 0 {
            // Klaar met schrijven.
            return 1;
        }
        self.out_left -= 1;
        // Eerst vier loze bits, dan 64 echte.
        if self.out_left >= 64 { 0 } else { (self.out >> self.out_left & 1) as u16 }
    }

    pub fn write_bit(&mut self, bit: bool) {
        self.bits.push(bit);
        if !self.bits[0] {
            return self.bits.clear();
        }
        let n = if self.address_bits == 0 { 14 } else { self.address_bits };
        let number = |bits: &[bool]| bits.iter().fold(0u64, |v, b| v << 1 | *b as u64);
        let read = self.bits.get(1).copied().unwrap_or(false);
        let want = if read { 2 + n + 1 } else { 2 + n + 64 + 1 };
        if self.bits.len() < 2 || self.bits.len() < want {
            return;
        }
        let at = (number(&self.bits[2..2 + n]) as usize & 0x3FF) * 8;
        if read {
            self.out = u64::from_be_bytes(self.data[at..at + 8].try_into().unwrap());
            self.out_left = 68;
        } else {
            self.data[at..at + 8].copy_from_slice(&number(&self.bits[2 + n..2 + n + 64]).to_be_bytes());
            self.changed = true;
        }
        self.bits.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(save: &mut Save, text: &str) {
        text.chars().for_each(|c| save.write_bit(c == '1'));
    }

    #[test]
    fn eeprom_keeps_what_was_written() {
        for (count, bits, size) in [(9, 6, 512), (17, 14, 8192)] {
            let mut save = Save::new(Kind::Eeprom, None);
            save.eeprom_length(count);
            send(&mut save, &format!("10{:0bits$b}{:064b}0", 5, 0x0123_4567_89AB_CDEFu64));
            assert_eq!(save.read_bit(), 1);
            send(&mut save, &format!("11{:0bits$b}0", 5));
            let got = (0..68).fold(0u128, |v, _| v << 1 | save.read_bit() as u128);
            assert_eq!(got, 0x0123_4567_89AB_CDEF);
            let file = save.file().unwrap();
            assert_eq!((file.len(), file[40]), (size, 0x01));
            // Ook na opnieuw laden klopt de maat.
            let mut save = Save::new(Kind::Eeprom, Some(&file));
            send(&mut save, &format!("11{:0bits$b}0", 5));
            assert_eq!((0..68).fold(0u128, |v, _| v << 1 | save.read_bit() as u128), 0x0123_4567_89AB_CDEF);
        }
    }
}
