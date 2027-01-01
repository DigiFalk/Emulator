//! Beeld van de Game Boy en Game Boy Color.
//!
//! Een lijn wordt getekend terwijl de klok loopt: verandert een spel halverwege een instelling, dan
//! tekenen we eerst bij tot daar (`catch_up`). Zo kloppen ook effecten midden op een lijn.

pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 144;

pub const VBLANK: u8 = 1;
pub const STAT: u8 = 2;

#[derive(Clone, Copy, Default)]
struct Dot {
    /// 0 is doorzichtig.
    color: u8,
    palette: u8,
    behind: bool,
}

pub struct Ppu {
    cgb: bool,
    pub vram: [[u8; 0x2000]; 2],
    pub oam: [u8; 160],
    pub lcdc: u8,
    stat: u8,
    pub scy: u8,
    pub scx: u8,
    pub ly: u8,
    pub lyc: u8,
    pub wy: u8,
    pub wx: u8,
    /// Achtergrond, sprites 0 en sprites 1 (alleen zwart-wit).
    pub shades: [u8; 3],
    /// Kleuren van achtergrond en sprites (alleen Color).
    pub colors: [[u8; 64]; 2],
    pub by_position: bool,
    dot: u32,
    line: u8,
    mode: u8,
    mode3_end: u32,
    drawn: usize,
    sprites: [Dot; WIDTH],
    window_line: u8,
    window_reached: bool,
    window_used: bool,
    line_irq: bool,
    /// Net aangezet: dit beeld laat het scherm nog niet zien.
    skip_frame: bool,
    /// 15-bits kleuren, rood in de laagste bits.
    pub screen: Vec<u16>,
    drawing: Vec<u16>,
    pub frame_done: bool,
    pub irq: u8,
    pub hblank: bool,
}

/// Grijstinten van de eerste Game Boy.
const SHADES: [u16; 4] = [0x7FFF, 0x56B5, 0x294A, 0];

impl Ppu {
    pub fn new(cgb: bool) -> Self {
        Self {
            cgb,
            vram: [[0; 0x2000]; 2],
            oam: [0; 160],
            lcdc: 0x91,
            stat: 0,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            wy: 0,
            wx: 0,
            shades: [0xFC, 0xFF, 0xFF],
            colors: [[0xFF; 64]; 2],
            by_position: !cgb,
            dot: 0,
            line: 0,
            mode: 2,
            mode3_end: 0,
            drawn: 0,
            sprites: [Dot::default(); WIDTH],
            window_line: 0,
            window_reached: false,
            window_used: false,
            line_irq: false,
            skip_frame: false,
            screen: vec![0x7FFF; WIDTH * HEIGHT],
            drawing: vec![0x7FFF; WIDTH * HEIGHT],
            frame_done: false,
            irq: 0,
            hblank: false,
        }
    }

    pub fn read_stat(&self) -> u8 {
        let on = self.lcdc & 0x80 != 0;
        0x80 | self.stat & 0x78 | ((self.ly == self.lyc) as u8) << 2 | if on { self.mode } else { 0 }
    }

    pub fn write_stat(&mut self, value: u8) {
        // De eerste Game Boy ziet bij het schrijven even alle bronnen aan staan; sommige spellen rekenen daarop.
        if !self.cgb && self.lcdc & 0x80 != 0 && !self.line_irq && (self.mode != 3 || self.ly == self.lyc) {
            self.irq |= STAT;
        }
        self.stat = value & 0x78;
        self.check_irq();
    }

    pub fn write_lcdc(&mut self, value: u8) {
        let was = std::mem::replace(&mut self.lcdc, value) & 0x80 != 0;
        let on = value & 0x80 != 0;
        if was && !on {
            (self.ly, self.line, self.dot, self.mode, self.drawn) = (0, 0, 0, 0, 0);
            (self.window_line, self.window_reached, self.window_used, self.line_irq) = (0, false, false, false);
            self.screen.fill(0x7FFF);
        } else if on && !was {
            self.dot = 4;
            self.skip_frame = true;
            self.check_irq();
        }
    }

    pub fn check_irq(&mut self) {
        if self.lcdc & 0x80 == 0 {
            return;
        }
        let s = self.stat;
        let now = s & 0x40 != 0 && self.ly == self.lyc
            || s & 0x20 != 0 && (self.mode == 2 || self.line == 144 && self.dot < 4)
            || s & 0x10 != 0 && self.mode == 1
            || s & 0x08 != 0 && self.mode == 0;
        if now && !self.line_irq {
            self.irq |= STAT;
        }
        self.line_irq = now;
    }

    /// Mag het spel nu bij het beeldgeheugen? Tijdens het tekenen niet.
    pub fn vram_open(&self) -> bool {
        self.mode != 3 || self.lcdc & 0x80 == 0
    }
    pub fn oam_open(&self) -> bool {
        self.mode < 2 || self.lcdc & 0x80 == 0
    }

    pub fn step(&mut self, dots: u32) {
        if self.lcdc & 0x80 == 0 {
            // Ook zonder beeld loopt de tijd door.
            self.dot += dots;
            if self.dot >= 456 * 154 {
                self.dot -= 456 * 154;
                self.frame_done = true;
            }
            return;
        }
        self.dot += dots;
        if self.dot >= 456 {
            self.dot -= 456;
            self.next_line();
        }
        if self.line == 153 && self.dot >= 4 && self.ly == 153 {
            self.ly = 0;
            self.check_irq();
        }
        if self.line >= 144 {
            return;
        }
        match self.mode {
            0 | 2 if self.dot >= 80 && self.drawn == 0 => {
                self.find_sprites();
                self.mode = 3;
                self.check_irq();
            }
            3 if self.dot >= self.mode3_end => {
                self.draw_to(WIDTH);
                self.mode = 0;
                self.hblank = true;
                self.window_line += self.window_used as u8;
                self.check_irq();
            }
            _ => {}
        }
    }

    fn next_line(&mut self) {
        self.line += 1;
        self.drawn = 0;
        if self.line == 154 {
            self.line = 0;
            (self.window_line, self.window_reached) = (0, false);
        }
        self.ly = self.line;
        self.window_used = false;
        match self.line {
            0..144 => self.mode = 2,
            144 => {
                self.mode = 1;
                self.irq |= VBLANK;
                self.frame_done = true;
                if !std::mem::take(&mut self.skip_frame) {
                    self.screen.copy_from_slice(&self.drawing);
                }
            }
            _ => {}
        }
        self.check_irq();
    }

    /// Kiest de (hooguit tien) sprites op deze lijn en tekent ze vast in een losse rij.
    fn find_sprites(&mut self) {
        self.sprites = [Dot::default(); WIDTH];
        let height = if self.lcdc & 4 != 0 { 16 } else { 8 };
        let mut found = [(0u8, 0u8); 10];
        let mut count = 0;
        for i in 0..40u8 {
            let row = self.line.wrapping_add(16).wrapping_sub(self.oam[i as usize * 4]);
            if row < height && count < 10 {
                found[count] = (self.oam[i as usize * 4 + 1], i);
                count += 1;
            }
        }
        let found = &mut found[..count];
        if self.by_position {
            found.sort();
        }
        for &mut (x, i) in found.iter_mut() {
            let o = &self.oam[i as usize * 4..][..4];
            let (mut tile, flags) = (o[2], o[3]);
            let mut row = self.line.wrapping_add(16).wrapping_sub(o[0]);
            if flags & 0x40 != 0 {
                row = height - 1 - row;
            }
            if height == 16 {
                tile = tile & 0xFE | row >> 3;
            }
            let bank = if self.cgb { flags as usize >> 3 & 1 } else { 0 };
            let at = tile as usize * 16 + (row as usize & 7) * 2;
            let (lo, hi) = (self.vram[bank][at], self.vram[bank][at + 1]);
            for px in 0..8 {
                let to = x as usize + px;
                if !(8..WIDTH + 8).contains(&to) || self.sprites[to - 8].color != 0 {
                    continue;
                }
                let bit = if flags & 0x20 != 0 { px } else { 7 - px };
                let color = lo >> bit & 1 | (hi >> bit & 1) << 1;
                let palette = if self.cgb { flags & 7 } else { flags >> 4 & 1 };
                self.sprites[to - 8] = Dot { color, palette, behind: flags & 0x80 != 0 };
            }
        }
        self.window_reached |= self.wy == self.line && self.lcdc & 0x20 != 0;
        // Hoe meer er te doen is, hoe langer het tekenen duurt.
        let window = self.window_reached && self.lcdc & 0x20 != 0 && self.wx < 167;
        self.mode3_end = 80 + 172 + (self.scx as u32 & 7) + count as u32 * 8 + window as u32 * 6;
    }

    /// Aanroepen vlak voordat er iets verandert wat invloed heeft op het beeld.
    pub fn catch_up(&mut self) {
        if self.mode == 3 && self.lcdc & 0x80 != 0 {
            self.draw_to((self.dot as usize).saturating_sub(80 + 12).min(WIDTH));
        }
    }

    fn draw_to(&mut self, end: usize) {
        self.window_reached |= self.wy == self.line && self.lcdc & 0x20 != 0;
        let (mut key, mut lo, mut hi, mut attr) = (usize::MAX, 0, 0, 0);
        while self.drawn < end {
            let x = self.drawn;
            let window = self.lcdc & 0x20 != 0 && self.window_reached && x + 7 >= self.wx as usize && self.wx < 167;
            self.window_used |= window && (self.cgb || self.lcdc & 1 != 0);
            let (bx, by, map) = if window {
                (x + 7 - self.wx as usize, self.window_line, self.lcdc & 0x40 != 0)
            } else {
                ((x + self.scx as usize) & 0xFF, self.line.wrapping_add(self.scy), self.lcdc & 8 != 0)
            };
            let at = if map { 0x1C00 } else { 0x1800 } + (by as usize >> 3) * 32 + (bx >> 3);
            if at != key {
                key = at;
                let tile = self.vram[0][at];
                attr = if self.cgb { self.vram[1][at] } else { 0 };
                let row = if attr & 0x40 != 0 { 7 - (by & 7) } else { by & 7 } as usize;
                let base = if self.lcdc & 0x10 != 0 { tile as usize * 16 } else { (0x1000 + tile as i8 as i32 * 16) as usize };
                let bank = attr as usize >> 3 & 1;
                (lo, hi) = (self.vram[bank][base + row * 2], self.vram[bank][base + row * 2 + 1]);
            }
            let bit = if attr & 0x20 != 0 { bx & 7 } else { 7 - (bx & 7) };
            let mut bg = lo >> bit & 1 | (hi >> bit & 1) << 1;
            if !self.cgb && self.lcdc & 1 == 0 {
                bg = 0;
            }
            let dot = self.sprites[x];
            let behind = if self.cgb { self.lcdc & 1 != 0 && (dot.behind || attr & 0x80 != 0) } else { dot.behind };
            let sprite = self.lcdc & 2 != 0 && dot.color != 0 && !(behind && bg != 0);
            let color = match (self.cgb, sprite) {
                (true, true) => self.color(1, dot.palette, dot.color),
                (true, false) => self.color(0, attr & 7, bg),
                (false, true) => SHADES[(self.shades[1 + dot.palette as usize] >> (dot.color * 2) & 3) as usize],
                (false, false) if self.lcdc & 1 == 0 => SHADES[0],
                (false, false) => SHADES[(self.shades[0] >> (bg * 2) & 3) as usize],
            };
            self.drawing[self.line as usize * WIDTH + x] = color;
            self.drawn += 1;
        }
    }

    fn color(&self, kind: usize, palette: u8, color: u8) -> u16 {
        let at = (palette * 8 + color * 2) as usize;
        u16::from_le_bytes([self.colors[kind][at], self.colors[kind][at + 1]]) & 0x7FFF
    }
}
