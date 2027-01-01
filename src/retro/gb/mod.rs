//! Game Boy en Game Boy Color, zonder opstartprogramma van Nintendo: we beginnen waar dat ophoudt.

mod cart;
mod cpu;
mod ppu;

use super::psg::{Model, Psg};
use super::{Core, Keys};
use cart::Cart;
use cpu::Regs;
use ppu::Ppu;
pub use ppu::{HEIGHT, WIDTH};

const TIMER: u8 = 4;
const SERIAL: u8 = 8;
const JOYPAD: u8 = 16;
/// Tikken per beeld.
const FRAME: u32 = 70224;

pub struct Gb {
    r: Regs,
    ie: u8,
    irq: u8,
    cart: Cart,
    ppu: Ppu,
    psg: Psg,
    cgb: bool,
    wram: [u8; 0x8000],
    hram: [u8; 0x80],
    wram_bank: usize,
    vram_bank: usize,
    /// Dubbele snelheid (alleen Color).
    fast: bool,
    speed_switch: bool,
    /// Loopt elke tik; de bovenste acht bits zijn het DIV-register.
    div: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    /// TIMA is net overgelopen en wordt na vier tikken opnieuw gevuld.
    reload: bool,
    sound_ticks: u32,
    /// Tikken sinds het begin van dit beeld.
    elapsed: u32,
    buttons: u8,
    joyp: u8,
    serial: u8,
    serial_on: bool,
    serial_left: u32,
    /// Wat het spel over de linkkabel stuurt; handig voor testprogramma's.
    pub sent: Vec<u8>,
    dma: u16,
    dma_left: u8,
    dma_reg: u8,
    hdma_from: u16,
    hdma_to: u16,
    hdma_left: u8,
    hdma_on: bool,
    color_at: [u8; 2],
    infrared: u8,
}

impl Gb {
    pub fn new(rom: Vec<u8>, save: Option<&[u8]>) -> Result<Self, String> {
        let cart = Cart::new(rom, save)?;
        let cgb = cart.color;
        let r = if cgb {
            Regs { a: 0x11, f: 0x80, d: 0xFF, e: 0x56, l: 0x0D, sp: 0xFFFE, pc: 0x100, ..Default::default() }
        } else {
            Regs { a: 0x01, f: 0xB0, c: 0x13, e: 0xD8, h: 0x01, l: 0x4D, sp: 0xFFFE, pc: 0x100, ..Default::default() }
        };
        let mut psg = Psg::new(if cgb { Model::Cgb } else { Model::Dmg });
        for (reg, value) in [(0x26, 0x80), (0x11, 0x80), (0x12, 0xF3), (0x25, 0xF3), (0x24, 0x77)] {
            psg.write(reg, value);
        }
        Ok(Self {
            r,
            ie: 0,
            irq: 1,
            cart,
            ppu: Ppu::new(cgb),
            psg,
            cgb,
            wram: [0; 0x8000],
            hram: [0; 0x80],
            wram_bank: 1,
            vram_bank: 0,
            fast: false,
            speed_switch: false,
            div: if cgb { 0x1EA0 } else { 0xABCC },
            tima: 0,
            tma: 0,
            tac: 0,
            reload: false,
            sound_ticks: 0,
            elapsed: 0,
            buttons: 0,
            joyp: 0x30,
            serial: 0,
            serial_on: false,
            serial_left: 0,
            sent: Vec::new(),
            dma: 0,
            dma_left: 0,
            dma_reg: 0xFF,
            hdma_from: 0,
            hdma_to: 0,
            hdma_left: 0x7F,
            hdma_on: false,
            color_at: [0; 2],
            infrared: 0,
        })
    }

    /// Vier tikken van de processor.
    fn tick(&mut self) {
        if std::mem::take(&mut self.reload) {
            self.tima = self.tma;
            self.irq |= TIMER;
        }
        self.set_div(self.div.wrapping_add(4));
        if self.dma_left > 0 {
            let at = 160 - self.dma_left as u16;
            self.ppu.oam[at as usize] = self.peek(self.dma + at);
            self.dma_left -= 1;
        }
        if self.serial_left > 0 {
            self.serial_left -= 1;
            if self.serial_left == 0 {
                // Er hangt niemand aan de kabel: dan komen er enen binnen.
                (self.serial, self.serial_on) = (0xFF, false);
                self.irq |= SERIAL;
            }
        }
        let dots = if self.fast { 2 } else { 4 };
        self.sound_ticks += dots;
        self.elapsed += dots;
        self.ppu.step(dots);
        self.irq |= std::mem::take(&mut self.ppu.irq);
        if std::mem::take(&mut self.ppu.hblank) && self.hdma_on {
            self.hdma_block();
        }
    }

    fn timer_bit(&self) -> bool {
        self.tac & 4 != 0 && self.div >> [9, 3, 5, 7][self.tac as usize & 3] & 1 != 0
    }

    /// Timer en geluid tellen als een bit van deze teller van één naar nul gaat.
    fn set_div(&mut self, div: u16) {
        let was = self.timer_bit();
        let old = std::mem::replace(&mut self.div, div);
        if was && !self.timer_bit() {
            self.count();
        }
        if (old & !div) >> if self.fast { 13 } else { 12 } & 1 != 0 {
            self.sync_sound();
            self.psg.clock();
        }
    }

    fn count(&mut self) {
        self.tima = self.tima.wrapping_add(1);
        self.reload = self.tima == 0;
    }

    fn sync_sound(&mut self) {
        self.psg.run(std::mem::take(&mut self.sound_ticks));
    }

    fn read(&mut self, addr: u16) -> u8 {
        self.tick();
        if self.dma_left > 0 && addr < 0xFF00 && (addr >= 0xFE00 || Self::bus(addr) == Self::bus(self.dma)) {
            return 0xFF;
        }
        match addr {
            0x8000..=0x9FFF if !self.ppu.vram_open() => 0xFF,
            0xFE00..=0xFE9F if !self.ppu.oam_open() => 0xFF,
            0xFF10..=0xFF3F => {
                self.sync_sound();
                self.psg.read(addr as u8)
            }
            _ => self.peek(addr),
        }
    }

    /// Het beeldgeheugen zit op een eigen bus; een sprite-kopie houdt alleen de gebruikte bezet.
    fn bus(addr: u16) -> bool {
        (0x8000..0xA000).contains(&addr)
    }

    fn peek(&self, addr: u16) -> u8 {
        match addr {
            0..=0x7FFF => self.cart.read(addr),
            0x8000..=0x9FFF => self.ppu.vram[self.vram_bank][addr as usize & 0x1FFF],
            0xA000..=0xBFFF => self.cart.read_ram(addr),
            0xC000..=0xFDFF => self.wram[self.wram_at(addr)],
            0xFE00..=0xFE9F => self.ppu.oam[addr as usize & 0xFF],
            0xFEA0..=0xFEFF => 0,
            0xFF00 => {
                let mut keys = 0x0F;
                if self.joyp & 0x10 == 0 {
                    keys &= !self.buttons >> 4;
                }
                if self.joyp & 0x20 == 0 {
                    keys &= !self.buttons & 15;
                }
                0xC0 | self.joyp | keys
            }
            0xFF01 => self.serial,
            0xFF02 => 0x7E | (self.serial_on as u8) << 7 | 1,
            0xFF04 => (self.div >> 8) as u8,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            0xFF07 => 0xF8 | self.tac,
            0xFF0F => 0xE0 | self.irq,
            0xFF40 => self.ppu.lcdc,
            0xFF41 => self.ppu.read_stat(),
            0xFF42 => self.ppu.scy,
            0xFF43 => self.ppu.scx,
            0xFF44 => self.ppu.ly,
            0xFF45 => self.ppu.lyc,
            0xFF46 => self.dma_reg,
            0xFF47..=0xFF49 => self.ppu.shades[addr as usize - 0xFF47],
            0xFF4A => self.ppu.wy,
            0xFF4B => self.ppu.wx,
            0xFF4D if self.cgb => 0x7E | (self.fast as u8) << 7 | self.speed_switch as u8,
            0xFF4F if self.cgb => 0xFE | self.vram_bank as u8,
            0xFF55 if self.cgb => (!self.hdma_on as u8) << 7 | self.hdma_left,
            0xFF56 if self.cgb => 0x3E | self.infrared & 0xC1,
            0xFF68 | 0xFF6A if self.cgb => 0x40 | self.color_at[(addr as usize - 0xFF68) / 2],
            0xFF69 | 0xFF6B if self.cgb => {
                let i = (addr as usize - 0xFF68) / 2;
                if self.ppu.vram_open() { self.ppu.colors[i][self.color_at[i] as usize & 63] } else { 0xFF }
            }
            0xFF6C if self.cgb => 0xFE | self.ppu.by_position as u8,
            0xFF70 if self.cgb => 0xF8 | self.wram_bank as u8,
            0xFF80..=0xFFFE => self.hram[addr as usize & 0x7F],
            0xFFFF => self.ie,
            _ => 0xFF,
        }
    }

    fn wram_at(&self, addr: u16) -> usize {
        let at = addr as usize & 0x1FFF;
        if at < 0x1000 { at } else { self.wram_bank * 0x1000 + (at & 0xFFF) }
    }

    fn write(&mut self, addr: u16, value: u8) {
        // Eerst de tikken, maar een geplande vulling van TIMA gaat niet door als het spel zelf schrijft.
        let loading = self.reload;
        self.tick();
        if self.dma_left > 0 && addr < 0xFF00 && (addr >= 0xFE00 || Self::bus(addr) == Self::bus(self.dma)) {
            return;
        }
        match addr {
            0..=0x7FFF => self.cart.write(addr, value),
            0x8000..=0x9FFF => {
                if self.ppu.vram_open() {
                    self.ppu.vram[self.vram_bank][addr as usize & 0x1FFF] = value;
                }
            }
            0xA000..=0xBFFF => self.cart.write_ram(addr, value),
            0xC000..=0xFDFF => self.wram[self.wram_at(addr)] = value,
            0xFE00..=0xFE9F => {
                if self.ppu.oam_open() {
                    self.ppu.oam[addr as usize & 0xFF] = value;
                }
            }
            0xFF00 => self.joyp = value & 0x30,
            0xFF01 => self.serial = value,
            0xFF02 => {
                self.serial_on = value & 0x80 != 0;
                if value & 0x81 == 0x81 {
                    self.sent.push(self.serial);
                    self.sent.truncate(1 << 16);
                    self.serial_left = if self.cgb && value & 2 != 0 { 32 } else { 1024 };
                }
            }
            0xFF04 => self.set_div(0),
            0xFF05 => {
                if !loading {
                    self.tima = value;
                    self.reload = false;
                }
            }
            0xFF06 => {
                self.tma = value;
                if loading {
                    self.tima = value;
                }
            }
            0xFF07 => {
                let was = self.timer_bit();
                self.tac = value & 7;
                if was && !self.timer_bit() {
                    self.count();
                }
            }
            0xFF0F => self.irq = value & 31,
            0xFF10..=0xFF3F => {
                self.sync_sound();
                self.psg.write(addr as u8, value);
            }
            0xFF40..=0xFF4B => self.write_video(addr, value),
            0xFF4D if self.cgb => self.speed_switch = value & 1 != 0,
            0xFF4F if self.cgb => self.vram_bank = value as usize & 1,
            0xFF51 => self.hdma_from = self.hdma_from & 0xF0 | (value as u16) << 8,
            0xFF52 => self.hdma_from = self.hdma_from & 0xFF00 | value as u16 & 0xF0,
            0xFF53 => self.hdma_to = self.hdma_to & 0xF0 | (value as u16 & 0x1F) << 8,
            0xFF54 => self.hdma_to = self.hdma_to & 0x1F00 | value as u16 & 0xF0,
            0xFF55 if self.cgb => {
                if self.hdma_on && value & 0x80 == 0 {
                    self.hdma_on = false;
                    return;
                }
                self.hdma_left = value & 0x7F;
                if value & 0x80 != 0 {
                    self.hdma_on = true;
                    if self.ppu.read_stat() & 3 == 0 {
                        self.hdma_block();
                    }
                } else {
                    while self.hdma_block() {}
                }
            }
            0xFF56 => self.infrared = value,
            0xFF68 | 0xFF6A if self.cgb => self.color_at[(addr as usize - 0xFF68) / 2] = value & 0xBF,
            0xFF69 | 0xFF6B if self.cgb => {
                let i = (addr as usize - 0xFF68) / 2;
                let at = self.color_at[i];
                if self.ppu.vram_open() {
                    self.ppu.colors[i][at as usize & 63] = value;
                }
                if at & 0x80 != 0 {
                    self.color_at[i] = 0x80 | (at + 1) & 63;
                }
            }
            0xFF6C if self.cgb => self.ppu.by_position = value & 1 != 0,
            0xFF70 if self.cgb => self.wram_bank = (value as usize & 7).max(1),
            0xFF80..=0xFFFE => self.hram[addr as usize & 0x7F] = value,
            0xFFFF => self.ie = value,
            _ => {}
        }
    }

    fn write_video(&mut self, addr: u16, value: u8) {
        self.ppu.catch_up();
        match addr {
            0xFF40 => self.ppu.write_lcdc(value),
            0xFF41 => self.ppu.write_stat(value),
            0xFF42 => self.ppu.scy = value,
            0xFF43 => self.ppu.scx = value,
            0xFF45 => {
                self.ppu.lyc = value;
                self.ppu.check_irq();
            }
            0xFF46 => {
                self.dma_reg = value;
                // Boven E000 ziet de kopieerder de spiegel van het werkgeheugen.
                let page = if value >= 0xE0 { value - 0x20 } else { value };
                (self.dma, self.dma_left) = ((page as u16) << 8, 160);
            }
            0xFF47..=0xFF49 => self.ppu.shades[addr as usize - 0xFF47] = value,
            0xFF4A => self.ppu.wy = value,
            0xFF4B => self.ppu.wx = value,
            _ => {}
        }
        self.irq |= std::mem::take(&mut self.ppu.irq);
    }

    /// Kopieert 16 bytes naar het beeldgeheugen; de processor staat zolang stil.
    fn hdma_block(&mut self) -> bool {
        for _ in 0..16 {
            let value = match self.hdma_from {
                0x8000..=0x9FFF => 0xFF,
                0xE000.. => self.peek(self.hdma_from - 0x4000),
                from => self.peek(from),
            };
            self.ppu.vram[self.vram_bank][self.hdma_to as usize & 0x1FFF] = value;
            self.hdma_from = self.hdma_from.wrapping_add(1);
            self.hdma_to = self.hdma_to.wrapping_add(1) & 0x1FFF;
        }
        let more = self.hdma_left > 0;
        self.hdma_left = self.hdma_left.wrapping_sub(1) & 0x7F;
        self.hdma_on &= more;
        for _ in 0..if self.fast { 16 } else { 8 } {
            self.tick();
        }
        more
    }

    fn stop(&mut self) {
        self.r.pc = self.r.pc.wrapping_add(1);
        if std::mem::take(&mut self.speed_switch) {
            self.sync_sound();
            self.set_div(0);
            self.fast ^= true;
        }
    }
}

impl Core for Gb {
    fn frame(&mut self, keys: Keys) {
        // Bovenste vier bits: richting; onderste vier: A, B, Select, Start.
        let buttons = keys.0 as u8;
        if buttons & !self.buttons != 0 {
            self.irq |= JOYPAD;
        }
        self.buttons = buttons;
        // Zet een spel het scherm uit en aan, dan verschuift het beeld; de tijd loopt gewoon door.
        self.elapsed = 0;
        self.ppu.frame_done = false;
        while self.elapsed < FRAME + 456 && (!self.ppu.frame_done || self.elapsed < FRAME - 456) {
            self.step();
        }
        self.sync_sound();
    }

    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn screen(&self) -> &[u16] {
        &self.ppu.screen
    }

    fn take_sound(&mut self, out: &mut Vec<[f32; 2]>) {
        out.extend(self.psg.samples.drain(..).map(|s| s.map(|v| v as f32 / 480.0)));
    }

    fn take_save(&mut self, force: bool) -> Option<Vec<u8>> {
        (std::mem::take(&mut self.cart.changed) || force).then(|| self.cart.save()).flatten()
    }

    fn washed(&self) -> bool {
        self.cgb
    }

    fn sent(&self) -> &[u8] {
        &self.sent
    }
}
