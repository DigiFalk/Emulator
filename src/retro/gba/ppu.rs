//! Beeld van de Game Boy Advance, lijn voor lijn.

use super::{Gba, HEIGHT, WIDTH};

const CLEAR: u16 = 0x8000;

#[derive(Clone, Copy)]
struct Dot {
    color: u16,
    priority: u8,
    blend: bool,
}

const EMPTY: Dot = Dot { color: CLEAR, priority: 4, blend: false };

const SIZES: [[(i32, i32); 4]; 4] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
    [(8, 8), (8, 8), (8, 8), (8, 8)],
];

fn blend(a: u16, b: u16, ca: u32, cb: u32) -> u16 {
    [0, 5, 10].iter().fold(0, |c, s| {
        let v = ((a >> s & 31) as u32 * ca + (b >> s & 31) as u32 * cb) >> 4;
        c | (v.min(31) as u16) << s
    })
}

impl Gba {
    fn vram16(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.vram[at], self.vram[at + 1]])
    }
    fn palette(&self, i: usize) -> u16 {
        u16::from_le_bytes([self.pal[i * 2], self.pal[i * 2 + 1]]) & 0x7FFF
    }

    /// Kleurnummer uit een tegel; 0 is doorzichtig.
    fn tile_dot(&self, at: usize, x: usize, y: usize, full: bool) -> u8 {
        if full {
            self.vram[at + y * 8 + x]
        } else {
            self.vram[at + y * 4 + x / 2] >> ((x & 1) * 4) & 15
        }
    }

    fn text_line(&self, bg: usize, y: usize, out: &mut [u16; WIDTH]) {
        let cnt = self.io16(0x08 + bg as u32 * 2) as usize;
        let (hofs, vofs) = (self.io16(0x10 + bg as u32 * 4) as usize & 511, self.io16(0x12 + bg as u32 * 4) as usize & 511);
        let (tiles, map, full) = ((cnt >> 2 & 3) * 0x4000, (cnt >> 8 & 31) * 0x800, cnt & 0x80 != 0);
        let mosaic = self.io16(0x4C) as usize;
        let (mh, mv) = if cnt & 0x40 != 0 { ((mosaic & 15) + 1, (mosaic >> 4 & 15) + 1) } else { (1, 1) };
        let (wide, tall) = (cnt & 0x4000 != 0, cnt & 0x8000 != 0);
        let sy = (y - y % mv + vofs) & if tall { 511 } else { 255 };
        let mut key = usize::MAX;
        let (mut entry, mut at) = (0usize, 0);
        for (x, out) in out.iter_mut().enumerate() {
            let sx = (x - x % mh + hofs) & if wide { 511 } else { 255 };
            if key != sx >> 3 {
                key = sx >> 3;
                let block = (sx >> 8) + (sy >> 8) * if wide { 2 } else { 1 };
                entry = self.vram16((map + block * 0x800 + (sy >> 3 & 31) * 64 + (sx >> 3 & 31) * 2) & 0xFFFF) as usize;
                at = tiles + (entry & 0x3FF) * if full { 64 } else { 32 };
            }
            if at >= 0x10000 {
                continue;
            }
            let tx = if entry & 0x400 != 0 { 7 - (sx & 7) } else { sx & 7 };
            let ty = if entry & 0x800 != 0 { 7 - (sy & 7) } else { sy & 7 };
            let dot = self.tile_dot(at, tx, ty, full) as usize;
            if dot != 0 {
                *out = self.palette(if full { dot } else { (entry >> 12) * 16 + dot });
            }
        }
    }

    /// Achtergrond die kan draaien en schalen, ook de drie vormen zonder tegels.
    fn turned_line(&self, bg: usize, mode: u16, y: usize, out: &mut [u16; WIDTH]) {
        let cnt = self.io16(0x08 + bg as u32 * 2) as usize;
        let regs = 0x20 + (bg as u32 - 2) * 0x10;
        let (pa, pc) = (self.io16(regs) as i16 as i32, self.io16(regs + 4) as i16 as i32);
        let (pb, pd) = (self.io16(regs + 2) as i16 as i32, self.io16(regs + 6) as i16 as i32);
        let mosaic = self.io16(0x4C) as i32;
        let (mh, mv) = if cnt & 0x40 != 0 { ((mosaic & 15) + 1, (mosaic >> 4 & 15) + 1) } else { (1, 1) };
        let [mut fx, mut fy] = self.turn[bg - 2];
        let back = y as i32 % mv;
        (fx, fy) = (fx - pb * back, fy - pd * back);
        let (tiles, map, size) = ((cnt >> 2 & 3) * 0x4000, (cnt >> 8 & 31) * 0x800, 128i32 << (cnt >> 14));
        let page = if self.io16(0) & 0x10 != 0 { 0xA000 } else { 0 };
        for (x, out) in out.iter_mut().enumerate() {
            let x = x as i32 - x as i32 % mh;
            let (mut sx, mut sy) = ((fx + pa * x) >> 8, (fy + pc * x) >> 8);
            let (w, h) = match mode {
                3 | 4 => (240, 160),
                5 => (160, 128),
                _ => (size, size),
            };
            if mode < 3 && cnt & 0x2000 != 0 {
                (sx, sy) = (sx & (size - 1), sy & (size - 1));
            }
            if sx < 0 || sy < 0 || sx >= w || sy >= h {
                continue;
            }
            let (sx, sy) = (sx as usize, sy as usize);
            let dot = match mode {
                3 => {
                    *out = self.vram16((sy * 240 + sx) * 2) & 0x7FFF;
                    continue;
                }
                5 => {
                    *out = self.vram16(page + (sy * 160 + sx) * 2) & 0x7FFF;
                    continue;
                }
                4 => self.vram[page + sy * 240 + sx],
                _ => {
                    let tile = self.vram[(map + (sy >> 3) * (size as usize >> 3) + (sx >> 3)) & 0xFFFF] as usize;
                    self.vram[(tiles + tile * 64 + (sy & 7) * 8 + (sx & 7)) & 0xFFFF]
                }
            };
            if dot != 0 {
                *out = self.palette(dot as usize);
            }
        }
    }

    fn sprite_line(&self, y: usize, out: &mut [Dot; WIDTH], window: &mut [bool; WIDTH]) {
        let control = self.io16(0);
        let mosaic = self.io16(0x4C) as i32;
        // Per lijn is er maar zoveel tijd; wat niet past valt weg, net als in het echt.
        let mut time = if control & 0x20 != 0 { 954 } else { 1210 };
        for i in 0..128 {
            let attr = |n: usize| u16::from_le_bytes([self.oam[i * 8 + n * 2], self.oam[i * 8 + n * 2 + 1]]) as usize;
            let (a0, a1, a2) = (attr(0), attr(1), attr(2));
            let (turned, mode) = (a0 & 0x100 != 0, a0 >> 10 & 3);
            if !turned && a0 & 0x200 != 0 || mode == 3 {
                continue;
            }
            let (w, h) = SIZES[a0 >> 14][a1 >> 14];
            let (bw, bh) = if turned && a0 & 0x200 != 0 { (w * 2, h * 2) } else { (w, h) };
            let top = (a0 & 255) as i32;
            let mut row = (y as i32 - top) & 255;
            if row >= bh {
                continue;
            }
            let left = ((a1 & 511) as i32) << 23 >> 23;
            if left >= WIDTH as i32 || left + bw <= 0 {
                continue;
            }
            time -= if turned { 10 + bw * 2 } else { bw };
            if time < 0 {
                break;
            }
            let (mh, mv) = if a0 & 0x1000 != 0 { ((mosaic >> 8 & 15) + 1, (mosaic >> 12 & 15) + 1) } else { (1, 1) };
            row = (row - y as i32 % mv).max(0);
            let full = a0 & 0x2000 != 0;
            let (tile, priority, bank) = (a2 & 0x3FF, (a2 >> 10 & 3) as u8, a2 >> 12);
            let (pa, pb, pc, pd) = if turned {
                let p = |n: usize| {
                    let at = (a1 >> 9 & 31) * 32 + 6 + n * 8;
                    i16::from_le_bytes([self.oam[at], self.oam[at + 1]]) as i32
                };
                (p(0), p(1), p(2), p(3))
            } else {
                (256, 0, 0, 256)
            };
            for px in left.max(0)..(left + bw).min(WIDTH as i32) {
                let col = (px - px % mh - left).max(0);
                let (dx, dy) = (col - bw / 2, row - bh / 2);
                let (mut sx, mut sy) = if turned { (((pa * dx + pb * dy) >> 8) + w / 2, ((pc * dx + pd * dy) >> 8) + h / 2) } else { (col, row) };
                if sx < 0 || sy < 0 || sx >= w || sy >= h {
                    continue;
                }
                if !turned {
                    sx = if a1 & 0x1000 != 0 { w - 1 - sx } else { sx };
                    sy = if a1 & 0x2000 != 0 { h - 1 - sy } else { sy };
                }
                let (sx, sy) = (sx as usize, sy as usize);
                let step = if full { 2 } else { 1 };
                let number = if control & 0x40 != 0 {
                    (tile + (sy >> 3) * (w as usize / 8 * step) + (sx >> 3) * step) & 0x3FF
                } else {
                    // Tegels liggen in een vlak van 32 breed, dat aan de rand doorloopt op dezelfde rij.
                    (tile + (sy >> 3) * 32) & 0x3E0 | ((tile & !(step - 1)) + (sx >> 3) * step) & 31
                };
                let dot = if control & 7 >= 3 && number < 512 { 0 } else { self.tile_dot(0x10000 + number * 32, sx & 7, sy & 7, full) as usize };
                let px = px as usize;
                if mode == 2 {
                    window[px] |= dot != 0;
                    continue;
                }
                let now = &mut out[px];
                // Ook een doorzichtig punt bepaalt de voorrang; sommige spellen rekenen daarop.
                if priority < now.priority || now.color == CLEAR {
                    if dot != 0 {
                        now.color = self.palette(256 + if full { dot } else { bank * 16 + dot });
                        now.blend = mode == 1;
                    }
                    now.priority = priority;
                }
            }
        }
    }

    pub fn draw_line(&mut self, y: usize) {
        let control = self.io16(0);
        let mut line = [0x7FFFu16; WIDTH];
        if control & 0x80 == 0 {
            self.compose(y, control, &mut line);
        }
        self.drawing[y * WIDTH..][..WIDTH].copy_from_slice(&line);
        for bg in 0..2 {
            let regs = 0x20 + bg as u32 * 0x10;
            self.turn[bg][0] += self.io16(regs + 2) as i16 as i32;
            self.turn[bg][1] += self.io16(regs + 6) as i16 as i32;
        }
        if y == HEIGHT - 1 {
            self.screen.copy_from_slice(&self.drawing);
        }
    }

    fn compose(&self, y: usize, control: u16, line: &mut [u16; WIDTH]) {
        let mode = control & 7;
        let mut layers = [[CLEAR; WIDTH]; 4];
        // Achtergronden van voor naar achter.
        let mut order: Vec<(u8, usize)> = Vec::with_capacity(4);
        for (bg, layer) in layers.iter_mut().enumerate() {
            let text = mode == 0 || mode == 1 && bg < 2;
            let turned = mode == 1 && bg == 2 || mode == 2 && bg >= 2 || (3..6).contains(&mode) && bg == 2;
            if control >> (8 + bg) & 1 == 0 || !text && !turned {
                continue;
            }
            if text { self.text_line(bg, y, layer) } else { self.turned_line(bg, mode, y, layer) }
            order.push((self.io16(0x08 + bg as u32 * 2) as u8 & 3, bg));
        }
        order.sort();
        let (mut sprites, mut in_window) = ([EMPTY; WIDTH], [false; WIDTH]);
        if control & 0x1000 != 0 {
            self.sprite_line(y, &mut sprites, &mut in_window);
        }
        let windows = control >> 13 != 0;
        let (win_in, win_out) = (self.io16(0x48), self.io16(0x4A));
        let inside = |from: usize, to: usize, at: usize| if from <= to { (from..to).contains(&at) } else { at >= from || at < to };
        let window = |n: u32| {
            let (h, v) = (self.io16(0x40 + n * 2) as usize, self.io16(0x44 + n * 2) as usize);
            (control >> (13 + n) & 1 != 0 && inside(v >> 8, v & 255, y), h >> 8, h & 255)
        };
        let win = [window(0), window(1)];
        let (effect, alpha) = (self.io16(0x50), self.io16(0x52));
        let (ca, cb) = ((alpha as u32 & 31).min(16), (alpha as u32 >> 8 & 31).min(16));
        let light = (self.io16(0x54) as u32 & 31).min(16);
        let backdrop = self.palette(0);
        for (x, out) in line.iter_mut().enumerate() {
            let mask = if !windows {
                0x3F
            } else if win[0].0 && inside(win[0].1, win[0].2, x) {
                win_in & 0x3F
            } else if win[1].0 && inside(win[1].1, win[1].2, x) {
                win_in >> 8 & 0x3F
            } else if control & 0x8000 != 0 && in_window[x] {
                win_out >> 8 & 0x3F
            } else {
                win_out & 0x3F
            };
            // De bovenste twee lagen; nummer 4 is sprites en 5 de achterkant.
            let mut top = [(backdrop, 5usize); 2];
            let mut found = 0;
            let sprite = sprites[x];
            let mut waiting = sprite.color != CLEAR && mask & 16 != 0;
            for &(priority, bg) in &order {
                if waiting && sprite.priority <= priority {
                    top[found] = (sprite.color, 4);
                    (found, waiting) = (found + 1, false);
                    if found == 2 {
                        break;
                    }
                }
                let color = layers[bg][x];
                if color != CLEAR && mask >> bg & 1 != 0 {
                    top[found] = (color, bg);
                    found += 1;
                    if found == 2 {
                        break;
                    }
                }
            }
            if waiting && found < 2 {
                top[found] = (sprite.color, 4);
            }
            let [(a, first), (b, second)] = top;
            let second_ok = effect >> (8 + second) & 1 != 0 && (first, second) != (5, 5);
            *out = if first == 4 && sprite.blend && second_ok {
                blend(a, b, ca, cb)
            } else if mask & 32 != 0 && effect >> first & 1 != 0 {
                match effect >> 6 & 3 {
                    1 if second_ok => blend(a, b, ca, cb),
                    2 => blend(a, 0x7FFF, 16 - light, light),
                    // Donkerder rondt de andere kant op af.
                    3 => [0, 5, 10].iter().fold(0, |c, s| { let v = a >> s & 31; c | (v - ((v * light as u16) >> 4)) << s }),
                    _ => a,
                }
            } else {
                a
            };
        }
    }
}
