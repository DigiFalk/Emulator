//! De vier geluidskanalen van de Game Boy; de Game Boy Advance heeft ze ook.

/// Zoveel geluidsmonsters per seconde leveren de kernen af.
pub const RATE: u32 = 65536;
/// Kloktikken (4,19 MHz) per monster.
pub const TICKS: u32 = 4194304 / RATE;

#[derive(Default, Clone)]
struct Channel {
    on: bool,
    /// Staat er stroom op de uitgang van dit kanaal?
    dac: bool,
    length: u32,
    use_length: bool,
    volume: u8,
    envelope: u8,
    envelope_timer: u8,
    freq: u32,
    timer: u32,
    /// Plek in de golfvorm.
    phase: u8,
    /// Wat er nu uit komt, 0 tot 15.
    out: u8,
}

#[derive(PartialEq, Clone, Copy)]
pub enum Model {
    Dmg,
    Cgb,
    Gba,
}

pub struct Psg {
    model: Model,
    pub on: bool,
    ch: [Channel; 4],
    regs: [u8; 0x17],
    wave: [[u8; 16]; 2],
    /// Welke helft van het golfgeheugen speelt (alleen Game Boy Advance).
    bank: usize,
    /// Volgende stap van de klok die lengte, volume en toonhoogte bijwerkt.
    step: u8,
    sweep_freq: u32,
    sweep_timer: u8,
    sweep_on: bool,
    sweep_down_used: bool,
    noise: u16,
    /// Som van het geluid links en rechts over het lopende monster.
    sum: [i32; 2],
    left: u32,
    pub samples: Vec<[i16; 2]>,
}

const DUTY: [u8; 4] = [0b1000_0000, 0b1000_0001, 0b1110_0001, 0b0111_1110];
const READ_MASK: [u8; 0x17] = [
    0x80, 0x3F, 0x00, 0xFF, 0xBF, 0xFF, 0x3F, 0x00, 0xFF, 0xBF, 0x7F, 0xFF, 0x9F, 0xFF, 0xBF, 0xFF, 0xFF, 0x00, 0x00, 0xBF, 0x00, 0x00, 0x70,
];

impl Psg {
    pub fn new(model: Model) -> Self {
        Self {
            model,
            on: false,
            ch: Default::default(),
            regs: [0; 0x17],
            wave: [[0; 16]; 2],
            bank: 0,
            step: 0,
            sweep_freq: 0,
            sweep_timer: 0,
            sweep_on: false,
            sweep_down_used: false,
            noise: 0,
            sum: [0; 2],
            left: TICKS,
            samples: Vec::new(),
        }
    }

    /// `reg` is het laatste deel van het adres op de Game Boy: 0x10 tot 0x3F.
    pub fn read(&self, reg: u8) -> u8 {
        match reg {
            0x1A if self.model == Model::Gba => self.regs[0x0A],
            0x26 => {
                let on = self.ch.iter().enumerate().fold(0, |all, (i, c)| all | (c.on as u8) << i);
                (self.on as u8) << 7 | if self.model == Model::Gba { 0 } else { 0x70 } | on
            }
            // Op de Game Boy Advance lezen lege bits als nul, niet als één.
            0x10..=0x25 if self.model == Model::Gba => self.regs[reg as usize - 0x10] & !READ_MASK[reg as usize - 0x10],
            0x10..=0x25 => self.regs[reg as usize - 0x10] | READ_MASK[reg as usize - 0x10],
            0x30..=0x3F => match self.model {
                Model::Gba => self.wave[self.bank ^ 1][reg as usize & 15],
                // Terwijl hij speelt zie je alleen de byte die nu klinkt.
                Model::Cgb if self.ch[2].on => self.wave[0][self.ch[2].phase as usize / 2],
                Model::Dmg if self.ch[2].on => 0xFF,
                _ => self.wave[0][reg as usize & 15],
            },
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        if let 0x30..=0x3F = reg {
            let at = reg as usize & 15;
            match self.model {
                Model::Gba => self.wave[self.bank ^ 1][at] = value,
                Model::Cgb if self.ch[2].on => self.wave[0][self.ch[2].phase as usize / 2] = value,
                Model::Dmg if self.ch[2].on => {}
                _ => self.wave[0][at] = value,
            }
            return;
        }
        if reg == 0x26 {
            let on = value & 0x80 != 0;
            if self.on && !on {
                let lengths = [0, 1, 2, 3].map(|i| self.ch[i].length);
                let bank = self.bank;
                self.regs = [0; 0x17];
                self.ch = Default::default();
                self.bank = bank;
                if self.model == Model::Dmg {
                    (0..4).for_each(|i| self.ch[i].length = lengths[i]);
                }
            } else if !self.on && on {
                self.step = 0;
            }
            self.on = on;
            return;
        }
        if !(0x10..=0x25).contains(&reg) {
            return;
        }
        if !self.on {
            // Op de eerste Game Boy kun je de lengte ook zetten als het geluid uit staat.
            if self.model == Model::Dmg {
                match reg {
                    0x11 | 0x16 | 0x20 => self.ch[(reg as usize - 0x10) / 5].length = 64 - (value & 63) as u32,
                    0x1B => self.ch[2].length = 256 - value as u32,
                    _ => {}
                }
            }
            return;
        }
        let old = std::mem::replace(&mut self.regs[reg as usize - 0x10], value);
        if reg >= 0x24 {
            return;
        }
        let i = (reg as usize - 0x10) / 5;
        match ((reg - 0x10) % 5, i) {
            (0, 0) => {
                if old & 8 != 0 && value & 8 == 0 && self.sweep_down_used {
                    self.ch[0].on = false;
                }
            }
            (0, 2) => {
                self.ch[2].dac = value & 0x80 != 0;
                self.ch[2].on &= self.ch[2].dac;
                if self.model == Model::Gba {
                    self.bank = (value >> 6) as usize & 1;
                }
            }
            (1, 2) => self.ch[2].length = 256 - value as u32,
            (1, _) => self.ch[i].length = 64 - (value & 63) as u32,
            (2, 2) => {}
            (2, _) => {
                self.ch[i].dac = value & 0xF8 != 0;
                self.ch[i].on &= self.ch[i].dac;
            }
            (3, 3) => {}
            (3, _) => self.ch[i].freq = self.ch[i].freq & 0x700 | value as u32,
            (4, _) => {
                if i != 3 {
                    self.ch[i].freq = self.ch[i].freq & 0xFF | (value as u32 & 7) << 8;
                }
                self.control(i, value);
            }
            _ => {}
        }
    }

    fn control(&mut self, i: usize, value: u8) {
        // In de eerste helft van een lengtestap telt aanzetten meteen een tik mee.
        let extra = self.step & 1 == 1;
        let trigger = value & 0x80 != 0;
        let c = &mut self.ch[i];
        let was = std::mem::replace(&mut c.use_length, value & 0x40 != 0);
        if !was && c.use_length && extra && c.length > 0 {
            c.length -= 1;
            if c.length == 0 && !trigger {
                c.on = false;
            }
        }
        if !trigger {
            return;
        }
        c.on = c.dac;
        if c.length == 0 {
            c.length = if i == 2 { 256 } else { 64 };
            if c.use_length && extra {
                c.length -= 1;
            }
        }
        if i != 2 {
            c.envelope = self.regs[i * 5 + 2];
            c.volume = c.envelope >> 4;
            c.envelope_timer = if c.envelope & 7 == 0 { 8 } else { c.envelope & 7 };
        }
        self.ch[i].timer = self.period(i);
        match i {
            0 => {
                self.sweep_freq = self.ch[0].freq;
                let sweep = self.regs[0];
                self.sweep_timer = if sweep >> 4 & 7 == 0 { 8 } else { sweep >> 4 & 7 };
                self.sweep_on = sweep & 0x77 != 0;
                self.sweep_down_used = false;
                if sweep & 7 != 0 {
                    self.sweep();
                }
            }
            2 => {
                self.ch[2].phase = 0;
                self.ch[2].timer += 6;
            }
            3 => self.noise = 0x7FFF,
            _ => {}
        }
        self.update(i);
    }

    fn period(&self, i: usize) -> u32 {
        match i {
            2 => (2048 - self.ch[2].freq) * 2,
            3 => {
                let reg = self.regs[0x12];
                let base = if reg & 7 == 0 { 8 } else { (reg as u32 & 7) * 16 };
                base << (reg >> 4)
            }
            _ => (2048 - self.ch[i].freq) * 4,
        }
    }

    /// Nieuwe toonhoogte; te hoog zet het kanaal uit.
    fn sweep(&mut self) -> u32 {
        let change = self.sweep_freq >> (self.regs[0] & 7);
        let new = if self.regs[0] & 8 != 0 {
            self.sweep_down_used = true;
            self.sweep_freq - change
        } else {
            self.sweep_freq + change
        };
        if new > 2047 {
            self.ch[0].on = false;
        }
        new
    }

    /// Roep dit 512 keer per seconde aan.
    pub fn clock(&mut self) {
        if !self.on {
            return;
        }
        let step = self.step;
        self.step = (step + 1) & 7;
        if step & 1 == 0 {
            for c in &mut self.ch {
                if c.use_length && c.length > 0 {
                    c.length -= 1;
                    c.on &= c.length > 0;
                }
            }
        }
        if step == 2 || step == 6 {
            self.sweep_timer = self.sweep_timer.saturating_sub(1);
            if self.sweep_timer == 0 {
                let pace = self.regs[0] >> 4 & 7;
                self.sweep_timer = if pace == 0 { 8 } else { pace };
                if self.sweep_on && pace != 0 {
                    let new = self.sweep();
                    if new <= 2047 && self.regs[0] & 7 != 0 {
                        (self.sweep_freq, self.ch[0].freq) = (new, new);
                        self.sweep();
                    }
                }
            }
        }
        if step == 7 {
            for i in [0, 1, 3] {
                let c = &mut self.ch[i];
                if c.envelope & 7 == 0 {
                    continue;
                }
                c.envelope_timer = c.envelope_timer.saturating_sub(1);
                if c.envelope_timer == 0 {
                    c.envelope_timer = c.envelope & 7;
                    if c.envelope & 8 != 0 && c.volume < 15 {
                        c.volume += 1;
                    } else if c.envelope & 8 == 0 && c.volume > 0 {
                        c.volume -= 1;
                    }
                }
            }
        }
        (0..4).for_each(|i| self.update(i));
    }

    fn update(&mut self, i: usize) {
        let c = &self.ch[i];
        let out = match i {
            _ if !c.on => 0,
            2 => {
                let byte = self.wave[self.bank][c.phase as usize / 2];
                let nibble = if c.phase & 1 == 0 { byte >> 4 } else { byte & 15 };
                match self.regs[0x0C] >> 5 {
                    v if v & 4 != 0 && self.model == Model::Gba => nibble * 3 / 4,
                    v => [0, nibble, nibble >> 1, nibble >> 2][v as usize & 3],
                }
            }
            3 => (!self.noise as u8 & 1) * c.volume,
            _ => (DUTY[self.regs[i * 5 + 1] as usize >> 6] >> (c.phase & 7) & 1) * c.volume,
        };
        self.ch[i].out = out;
    }

    fn advance(&mut self, i: usize) {
        match i {
            2 => {
                self.ch[2].phase += 1;
                if self.ch[2].phase == 32 {
                    self.ch[2].phase = 0;
                    // Beide helften achter elkaar.
                    if self.model == Model::Gba && self.regs[0x0A] & 0x20 != 0 {
                        self.bank ^= 1;
                    }
                }
            }
            3 => {
                let bit = (self.noise ^ self.noise >> 1) & 1;
                self.noise = self.noise >> 1 | bit << 14;
                if self.regs[0x12] & 8 != 0 {
                    self.noise = self.noise & !0x40 | bit << 6;
                }
            }
            _ => self.ch[i].phase = (self.ch[i].phase + 1) & 7,
        }
        self.update(i);
    }

    /// Laat de klok `ticks` tikken van 4,19 MHz lopen; volle monsters komen in `samples`.
    pub fn run(&mut self, mut ticks: u32) {
        while ticks > 0 {
            let mut n = ticks.min(self.left);
            for c in self.ch.iter().filter(|c| c.on) {
                n = n.min(c.timer);
            }
            let (pan, volume) = (self.regs[0x15], self.regs[0x14]);
            for side in 0..2 {
                let mut level = 0;
                for (i, c) in self.ch.iter().enumerate() {
                    if c.dac && pan >> (i + side * 4) & 1 != 0 {
                        level += 2 * c.out as i32 - 15;
                    }
                }
                self.sum[side] += level * ((volume >> (side * 4) & 7) as i32 + 1) * n as i32;
            }
            for i in 0..4 {
                if self.ch[i].on {
                    self.ch[i].timer -= n;
                    if self.ch[i].timer == 0 {
                        self.ch[i].timer = self.period(i);
                        self.advance(i);
                    }
                }
            }
            (ticks, self.left) = (ticks - n, self.left - n);
            if self.left == 0 {
                self.left = TICKS;
                // Hooguit 4 x 15 x 8 = 480. Bit 0-3 is rechts, dus kant 1 is links.
                let [right, left] = self.sum.map(|s| (s / TICKS as i32) as i16);
                self.sum = [0; 2];
                self.samples.push([left, right]);
            }
        }
    }
}
