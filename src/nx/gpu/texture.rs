//! Hoe de chip beelden in het geheugen legt: vakjes van 64x8 bytes ("GOB's"), gestapeld tot
//! blokken, met kleinere versies en lagen erachter.

const GOB: usize = 512;

/// Eén vlak (of blok) bytes. De breedte is in bytes, de hoogte in rijen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tiles {
    /// Breedte in GOB's.
    across: usize,
    /// Rijen blokken per diepte.
    rows: usize,
    depth: usize,
    high: u32,
    deep: u32,
}

impl Tiles {
    pub fn new(width: usize, height: usize, depth: usize, high: u32, deep: u32) -> Self {
        Self { across: width.div_ceil(64).max(1), rows: height.div_ceil(8 << high).max(1), depth: depth.max(1), high, deep }
    }

    fn block(&self) -> usize {
        GOB << self.high << self.deep
    }

    pub fn size(&self) -> usize {
        self.across * self.rows * self.depth.div_ceil(1 << self.deep) * self.block()
    }

    /// Ligt een rij bytes bij beide op dezelfde plek?
    pub fn same_rows(&self, other: &Self) -> bool {
        (self.across, self.high, self.deep) == (other.across, other.high, other.deep) && (self.depth.max(other.depth) == 1 || self.rows == other.rows)
    }

    /// Begin van de blokkenrij met deze rij bytes.
    fn row(&self, y: usize, z: usize) -> usize {
        ((z >> self.deep) * self.rows + y / (8 << self.high)) * self.across * self.block()
    }

    /// Welk stuk geheugen een rechthoek hooguit raakt.
    pub fn span(&self, at: (usize, usize, usize), _line: usize, lines: usize) -> (usize, usize) {
        (self.row(at.1, at.2), self.row(at.1 + lines.max(1) - 1, at.2) + self.across * self.block())
    }

    /// Of zo'n vlak alles vult, op de loze ruimte aan de rand na.
    pub fn filled(&self, at: (usize, usize, usize), line: usize, lines: usize) -> bool {
        at == (0, 0, 0) && self.depth == 1 && line.div_ceil(64) >= self.across && lines.div_ceil(8 << self.high) >= self.rows
    }

    /// Loopt langs een rij en geeft stukken van hooguit 16 bytes die echt naast elkaar liggen.
    fn line(&self, at: (usize, usize, usize), line: usize, mut f: impl FnMut(usize, usize, usize)) {
        let (x0, y, z) = at;
        let start = self.row(y, z);
        let gob = ((z & ((1 << self.deep) - 1)) << self.high | (y / 8) & ((1 << self.high) - 1)) * GOB;
        let y_part = (y & 6) << 5 | (y & 1) << 4;
        let (mut x, end) = (x0, (x0 + line).min(self.across * 64));
        while x < end {
            let len = (16 - x % 16).min(end - x);
            let from = start + x / 64 * self.block() + gob + (y_part | (x & 32) << 3 | (x & 16) << 1 | x & 15);
            f(from, x - x0, len);
            x += len;
        }
    }

    /// Haalt rijen eruit. `raw` begint op `base` bytes vanaf het begin.
    pub fn get(&self, raw: &[u8], base: usize, at: (usize, usize, usize), line: usize, out: &mut [u8]) {
        for (i, row) in out.chunks_exact_mut(line.max(1)).enumerate() {
            self.line((at.0, at.1 + i, at.2), line, |from, to, len| {
                let from = from - base;
                if len == 16 {
                    // Vaste lengte: dat vertaalt naar één verplaatsing.
                    row[to..to + 16].copy_from_slice(&raw[from..from + 16]);
                } else {
                    row[to..to + len].copy_from_slice(&raw[from..from + len]);
                }
            });
        }
    }

    pub fn put(&self, raw: &mut [u8], base: usize, at: (usize, usize, usize), line: usize, data: &[u8]) {
        for (i, row) in data.chunks_exact(line.max(1)).enumerate() {
            self.line((at.0, at.1 + i, at.2), line, |to, from, len| {
                raw[to - base..to - base + len].copy_from_slice(&row[from..from + len]);
            });
        }
    }
}

/// De hele opbouw van een beeld: formaat, lagen en kleinere versies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    /// Meer dan 1 alleen bij echte 3D-beelden.
    pub depth: u32,
    pub layers: u32,
    pub levels: u32,
    /// Bytes per blokje en het aantal beeldpunten daarin (1x1, of 4x4 bij compressie).
    pub bytes: u32,
    pub block: (u32, u32),
    pub high: u32,
    pub deep: u32,
    /// Gewone rijen met deze lengte in plaats van blokken; 0 is blokken.
    pub pitch: u32,
    /// Afstand tussen lagen als het programma die zelf kiest; 0 is berekenen.
    pub stride: u64,
}

pub struct Level {
    pub offset: usize,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Bytes per rij en het aantal rijen, in blokjes geteld.
    pub line: usize,
    pub rows: usize,
    pub tiles: Tiles,
}

impl Layout {
    pub fn level(&self, n: u32) -> Level {
        let mut offset = 0;
        for i in 0.. {
            let size = |v: u32| (v >> i).max(1);
            let (width, height, depth) = (size(self.width), size(self.height), size(self.depth));
            let line = (width.div_ceil(self.block.0) * self.bytes) as usize;
            let rows = height.div_ceil(self.block.1) as usize;
            // Kleine versies krijgen kleinere blokken.
            let shrink = |mut log: u32, need: usize| {
                while log > 0 && need <= 1 << (log - 1) {
                    log -= 1;
                }
                log
            };
            let (high, deep) = if i == 0 { (self.high, self.deep) } else { (shrink(self.high, rows.div_ceil(8)), shrink(self.deep, depth as usize)) };
            let tiles = Tiles::new(line, rows, depth as usize, high, deep);
            if i == n {
                return Level { offset, width, height, depth, line, rows, tiles };
            }
            offset += tiles.size();
        }
        unreachable!()
    }

    pub fn layer_stride(&self) -> usize {
        if self.pitch > 0 {
            return self.pitch as usize * self.height.div_ceil(self.block.1) as usize;
        }
        if self.stride > 0 {
            return self.stride as usize;
        }
        let last = self.level(self.levels - 1);
        (last.offset + last.tiles.size()).next_multiple_of(GOB << self.high << self.deep)
    }

    /// Bytes die het beeld in het geheugen van de Switch inneemt.
    pub fn size(&self) -> usize {
        if self.pitch > 0 {
            return self.layer_stride();
        }
        let last = self.level(self.levels - 1);
        self.layer_stride() * (self.layers as usize - 1) + last.offset + last.tiles.size()
    }

    /// Bytes zonder blokindeling: per versie alle lagen achter elkaar.
    pub fn linear_size(&self) -> usize {
        (0..self.levels).map(|i| self.level(i)).map(|l| l.line * l.rows * l.depth as usize * self.layers as usize).sum()
    }

    /// Loopt langs elk vlak: (beginpunt in het geheugen, versie, diepte, plek in de gewone indeling).
    fn planes(&self, mut f: impl FnMut(usize, &Level, usize, usize)) {
        let (stride, mut to) = (if self.layers > 1 { self.layer_stride() } else { 0 }, 0);
        for i in 0..self.levels {
            let level = self.level(i);
            for layer in 0..self.layers as usize {
                for z in 0..level.depth as usize {
                    f(layer * stride + level.offset, &level, z, to);
                    to += level.line * level.rows;
                }
            }
        }
    }

    pub fn untile(&self, raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0; self.linear_size()];
        self.planes(|base, level, z, to| {
            let plane = &mut out[to..][..level.line * level.rows];
            if self.pitch > 0 {
                for (y, row) in plane.chunks_exact_mut(level.line).enumerate() {
                    row.copy_from_slice(&raw[y * self.pitch as usize..][..level.line]);
                }
            } else {
                level.tiles.get(&raw[base..], 0, (0, 0, z), level.line, plane);
            }
        });
        out
    }

    /// Zet gewone rijen terug in de indeling van de chip, over `raw` heen.
    pub fn tile(&self, linear: &[u8], raw: &mut [u8]) {
        self.planes(|base, level, z, from| {
            let plane = &linear[from..][..level.line * level.rows];
            if self.pitch > 0 {
                for (y, row) in plane.chunks_exact(level.line).enumerate() {
                    raw[y * self.pitch as usize..][..level.line].copy_from_slice(row);
                }
            } else {
                level.tiles.put(&mut raw[base..], 0, (0, 0, z), level.line, plane);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rechtstreeks volgens de beschrijving van de chip, byte voor byte.
    fn address(x: usize, y: usize, z: usize, width: usize, height: usize, high: u32, deep: u32) -> usize {
        let (across, down) = (width.div_ceil(64), height.div_ceil(8 << high));
        let block = z / (1 << deep) * across * down + y / (8 << high) * across + x / 64;
        let gob = z % (1 << deep) * (1 << high) + y / 8 % (1 << high);
        block * (512 << high << deep) + gob * 512 + x % 64 / 32 * 256 + y % 8 / 2 * 64 + x % 32 / 16 * 32 + y % 2 * 16 + x % 16
    }

    #[test]
    fn tiles_match_the_definition() {
        for (width, height, depth, high, deep) in [(200, 50, 1, 1, 0), (64, 8, 1, 0, 0), (130, 33, 5, 2, 1)] {
            let tiles = Tiles::new(width, height, depth, high, deep);
            let raw: Vec<u8> = (0..tiles.size()).map(|i| (i * 31 + i / 253) as u8).collect();
            for z in 0..depth {
                let (at, line, lines) = ((7, 3, z), width - 20, height - 5);
                let (from, to) = tiles.span(at, line, lines);
                let mut out = vec![0; line * lines];
                tiles.get(&raw[from..to], from, at, line, &mut out);
                for y in 0..lines {
                    for x in 0..line {
                        assert_eq!(out[y * line + x], raw[address(x + 7, y + 3, z, width, height, high, deep)], "{x} {y} {z}");
                    }
                }
                let mut back = raw.clone();
                tiles.put(&mut back[from..to], from, at, line, &out);
                assert!(back == raw);
            }
        }
    }

    #[test]
    fn layers_and_levels_survive_a_round_trip() {
        let base = Layout { width: 100, height: 60, depth: 1, layers: 3, levels: 5, bytes: 4, block: (1, 1), high: 4, deep: 0, pitch: 0, stride: 0 };
        for layout in [
            base,
            Layout { bytes: 8, block: (4, 4), layers: 1, ..base },
            Layout { depth: 9, layers: 1, levels: 3, high: 2, deep: 2, ..base },
            Layout { levels: 1, layers: 1, pitch: 512, ..base },
        ] {
            let linear: Vec<u8> = (0..layout.linear_size()).map(|i| (i * 7 + i / 255) as u8).collect();
            let mut raw = vec![0; layout.size()];
            layout.tile(&linear, &mut raw);
            assert!(layout.untile(&raw) == linear, "{layout:?}");
        }
    }
}
