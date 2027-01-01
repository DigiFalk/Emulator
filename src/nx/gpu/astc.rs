//! ASTC-texturen uitpakken. De Switch kan ze zelf lezen, de meeste videokaarten in pc's niet.
//! Alleen gewone kleuren (LDR); HDR-blokken en ongeldige blokken worden paars, zoals de standaard zegt.

const ERROR: [u8; 4] = [255, 0, 255, 255];
/// Vanaf zoveel blokken loont het om ze over de processor te verdelen.
const SPREAD: usize = 512;

/// Manieren om getallen op te slaan: (aantal waarden, soort, losse bits). Soort 3 of 5 is het grondtal erbij.
const LEVELS: [(u32, u32, u32); 21] = [
    (2, 0, 1), (3, 3, 0), (4, 0, 2), (5, 5, 0), (6, 3, 1), (8, 0, 3), (10, 5, 1), (12, 3, 2), (16, 0, 4), (20, 5, 2), (24, 3, 3),
    (32, 0, 5), (40, 5, 3), (48, 3, 4), (64, 0, 6), (80, 5, 4), (96, 3, 5), (128, 0, 7), (160, 5, 5), (192, 3, 6), (256, 0, 8),
];

fn bits(v: u128, at: u32, len: u32) -> u32 {
    if at >= 128 { 0 } else { (v >> at) as u32 & ((1u64 << len) - 1) as u32 }
}
/// Alleen de bits onder `end` tellen; daarboven staat iets anders.
fn below(v: u128, end: u32) -> u128 {
    if end >= 128 { v } else { v & ((1 << end) - 1) }
}

/// Hoeveel bits `n` getallen innemen.
fn length(level: usize, n: u32) -> u32 {
    let (_, kind, b) = LEVELS[level];
    n * b + match kind {
        3 => (8 * n).div_ceil(5),
        5 => (7 * n).div_ceil(3),
        _ => 0,
    }
}

fn trits(t: u32) -> [u32; 5] {
    let bit = |v: u32, n: u32| v >> n & 1;
    let (c, t3, t4) = if t >> 2 & 7 == 7 {
        (t >> 5 << 2 | t & 3, 2, 2)
    } else if t >> 5 & 3 == 3 {
        (t & 31, t >> 7, 2)
    } else {
        (t & 31, t >> 5 & 3, t >> 7)
    };
    let (t0, t1, t2) = if c & 3 == 3 {
        (bit(c, 3) << 1 | bit(c, 2) & !bit(c, 3), bit(c, 4), 2)
    } else if c >> 2 & 3 == 3 {
        (c & 3, 2, 2)
    } else {
        (bit(c, 1) << 1 | bit(c, 0) & !bit(c, 1), c >> 2 & 3, bit(c, 4))
    };
    [t0, t1, t2, t3, t4]
}

fn quints(q: u32) -> [u32; 3] {
    let bit = |n: u32| q >> n & 1;
    if q >> 1 & 3 == 3 && q >> 5 & 3 == 0 {
        return [4, 4, bit(0) << 2 | (bit(4) & !bit(0)) << 1 | bit(3) & !bit(0)];
    }
    let (c, q2) = if q >> 1 & 3 == 3 { ((q >> 3 & 3) << 3 | (!q >> 5 & 3) << 1 | bit(0), 4) } else { (q & 31, q >> 5 & 3) };
    if c & 7 == 5 { [c >> 3, 4, q2] } else { [c & 7, c >> 3, q2] }
}

/// Leest `n` getallen als (grote deel, losse bits).
fn numbers(v: u128, level: usize, n: usize, out: &mut [(u32, u32); 64]) {
    let (_, kind, b) = LEVELS[level];
    let v = below(v, length(level, n as u32));
    let mut at = 0;
    let mut take = |len: u32| {
        at += len;
        bits(v, at - len, len)
    };
    let (group, parts): (usize, &[u32]) = match kind {
        3 => (5, &[2, 2, 1, 2, 1]),
        5 => (3, &[3, 2, 2]),
        _ => (1, &[]),
    };
    for start in (0..n).step_by(group) {
        let (mut whole, mut shift, mut low) = (0, 0, [0; 5]);
        for (i, low) in low.iter_mut().enumerate().take(group) {
            *low = take(b);
            if let Some(len) = parts.get(i) {
                whole |= take(*len) << shift;
                shift += len;
            }
        }
        let high = match kind {
            3 => trits(whole),
            5 => {
                let [a, b, c] = quints(whole);
                [a, b, c, 0, 0]
            }
            _ => [0; 5],
        };
        for i in 0..group.min(n - start) {
            out[start + i] = (high[i], low[i]);
        }
    }
}

/// Herhaalt de bits tot er `to` staan.
fn repeat(v: u32, have: u32, to: u32) -> u32 {
    let (mut out, mut len) = (0, 0);
    while len < to {
        out = out << have | v;
        len += have;
    }
    out >> (len - to)
}

/// Gewicht van 0 tot en met 64.
fn weight(level: usize, (high, low): (u32, u32)) -> u32 {
    let (_, kind, b) = LEVELS[level];
    let bit = |n: u32| low >> n & 1;
    let v = match (kind, b) {
        (0, b) => repeat(low, b, 6),
        (3, 0) => [0, 32, 63][high as usize],
        (5, 0) => [0, 16, 32, 47, 63][high as usize],
        _ => {
            let (c, add) = match (kind, b) {
                (3, 1) => (50, 0),
                (3, 2) => (23, bit(1) * 0b100_0101),
                (3, _) => (11, bit(2) * 0b100_0010 + bit(1) * 0b010_0001),
                (_, 1) => (28, 0),
                _ => (13, bit(1) * 0b100_0010),
            };
            let all = bit(0) * 0x7F;
            let t = (high * c + add) ^ all;
            all & 0x20 | t >> 2
        }
    };
    if v > 32 { v + 1 } else { v }
}

/// Kleurwaarde van 0 tot en met 255.
fn color(level: usize, (high, low): (u32, u32)) -> i32 {
    let (_, kind, b) = LEVELS[level];
    if kind == 0 {
        return repeat(low, b, 8) as i32;
    }
    let bit = |n: u32| low >> n & 1;
    // De losse bits komen op vaste plekken terug in een getal van negen bits.
    let (c, add) = match (kind, b) {
        (3, 1) => (204, 0),
        (3, 2) => (93, bit(1) * 0b1_0001_0110),
        (3, 3) => (44, bit(2) * 0b1_0000_1010 + bit(1) * 0b0_1000_0101),
        (3, 4) => (22, bit(3) * 0b1_0000_0100 + bit(2) * 0b0_1000_0010 + bit(1) * 0b0_0100_0001),
        (3, 5) => (11, bit(4) * 0b1_0000_0010 + bit(3) * 0b0_1000_0001 + bit(2) * 0b0_0100_0000 + bit(1) * 0b0_0010_0000),
        (3, _) => (5, (low >> 1) << 4 | bit(5)),
        (_, 1) => (113, 0),
        (_, 2) => (54, bit(1) * 0b1_0000_1100),
        (_, 3) => (26, bit(2) * 0b1_0000_0101 + bit(1) * 0b0_1000_0010),
        (_, 4) => (13, bit(3) * 0b1_0000_0010 + bit(2) * 0b0_1000_0001 + bit(1) * 0b0_0100_0000),
        _ => (6, (low >> 1) << 5 | bit(4)),
    };
    let all = bit(0) * 0x1FF;
    let t = (high * c + add) ^ all;
    (all & 0x80 | t >> 2) as i32
}

/// Begin- en eindkleur. `None` bij HDR.
fn ends(mode: u32, v: &[i32]) -> Option<[[i32; 4]; 2]> {
    let contract = |c: [i32; 4]| [(c[0] + c[2]) >> 1, (c[1] + c[2]) >> 1, c[2], c[3]];
    // Verschil en basis delen een bit.
    let delta = |base: i32, d: i32| {
        let d6 = d >> 1 & 0x3F;
        (base >> 1 | d & 0x80, if d6 & 0x20 != 0 { d6 - 0x40 } else { d6 })
    };
    let found = match mode {
        0 => [[v[0], v[0], v[0], 255], [v[1], v[1], v[1], 255]],
        1 => {
            let low = v[0] >> 2 | v[1] & 0xC0;
            let high = low + (v[1] & 0x3F);
            [[low, low, low, 255], [high, high, high, 255]]
        }
        4 => [[v[0], v[0], v[0], v[2]], [v[1], v[1], v[1], v[3]]],
        5 => {
            let ((l, dl), (a, da)) = (delta(v[0], v[1]), delta(v[2], v[3]));
            [[l, l, l, a], [l + dl, l + dl, l + dl, a + da]]
        }
        6 | 10 => {
            let (a, b) = if mode == 6 { (255, 255) } else { (v[4], v[5]) };
            [[(v[0] * v[3]) >> 8, (v[1] * v[3]) >> 8, (v[2] * v[3]) >> 8, a], [v[0], v[1], v[2], b]]
        }
        8 | 12 => {
            let (a, b) = if mode == 8 { (255, 255) } else { (v[6], v[7]) };
            let (low, high) = ([v[0], v[2], v[4], a], [v[1], v[3], v[5], b]);
            if v[1] + v[3] + v[5] >= v[0] + v[2] + v[4] { [low, high] } else { [contract(high), contract(low)] }
        }
        9 | 13 => {
            let [(r, dr), (g, dg), (b, db)] = [0, 2, 4].map(|i| delta(v[i], v[i + 1]));
            let (a, da) = if mode == 9 { (255, 0) } else { delta(v[6], v[7]) };
            let (low, high) = ([r, g, b, a], [r + dr, g + dg, b + db, a + da]);
            if dr + dg + db >= 0 { [low, high] } else { [contract(high), contract(low)] }
        }
        _ => return None,
    };
    Some(found.map(|c| c.map(|v| v.clamp(0, 255))))
}

/// Bij welk deel van het blok een punt hoort.
struct Partition {
    by: [u32; 8],
    add: [u32; 4],
    count: u32,
    small: bool,
}
impl Partition {
    fn new(seed: u32, count: u32, small: bool) -> Self {
        let mut p = seed + (count - 1) * 1024;
        p ^= p >> 15;
        p = p.wrapping_sub(p << 17);
        p = p.wrapping_add(p << 7);
        p = p.wrapping_add(p << 4);
        p ^= p >> 5;
        p = p.wrapping_add(p << 16);
        p ^= p >> 7;
        p ^= p >> 3;
        p ^= p << 6;
        p ^= p >> 17;
        let seed = seed + (count - 1) * 1024;
        let (one, two) = (if seed & 2 != 0 { 4 } else { 5 }, if count == 3 { 6 } else { 5 });
        let (even, odd) = if seed & 1 != 0 { (one, two) } else { (two, one) };
        let by = std::array::from_fn(|i| {
            let v = p >> (i * 4) & 15;
            (v * v) >> if i % 2 == 0 { even } else { odd }
        });
        Self { by, add: [p >> 14, p >> 10, p >> 6, p >> 2], count, small }
    }
    fn of(&self, x: u32, y: u32) -> usize {
        if self.count == 1 {
            return 0;
        }
        let (x, y) = if self.small { (x * 2, y * 2) } else { (x, y) };
        let v: [u32; 4] = std::array::from_fn(|i| if i as u32 >= self.count { 0 } else { (self.by[i * 2] * x + self.by[i * 2 + 1] * y).wrapping_add(self.add[i]) & 63 });
        // De eerste met de hoogste waarde.
        (0..4).rev().max_by_key(|i| v[*i]).unwrap_or(0)
    }
}

/// Maat van het raster met gewichten, tweede vlak, en hoe ze zijn opgeslagen.
fn grid(mode: u32) -> Option<(u32, u32, bool, usize)> {
    let at = |n: u32, len: u32| mode >> n & ((1 << len) - 1);
    let (a, b) = (at(5, 2), at(7, 2));
    let (mut double, mut fine) = (at(10, 1) != 0, at(9, 1) != 0);
    let (range, (w, h)) = if mode & 3 != 0 {
        let size = match at(2, 2) {
            0 => (b + 4, a + 2),
            1 => (b + 8, a + 2),
            2 => (a + 2, b + 8),
            _ if b & 2 == 0 => (a + 2, (b & 1) + 6),
            _ => ((b & 1) + 2, a + 2),
        };
        (at(4, 1) | (mode & 3) << 1, size)
    } else {
        let size = match b {
            0 => (12, a + 2),
            1 => (a + 2, 12),
            2 => {
                (double, fine) = (false, false);
                (a + 6, at(9, 2) + 6)
            }
            _ if a == 0 => (6, 10),
            _ if a == 1 => (10, 6),
            _ => return None,
        };
        (at(4, 1) | at(2, 2) << 1, size)
    };
    (range >= 2).then(|| (w, h, double, range as usize - 2 + if fine { 6 } else { 0 }))
}

/// Eén blok van 16 bytes naar beeldpunten.
fn block(raw: u128, (wide, high): (u32, u32), out: &mut [[u8; 4]; 144]) {
    out[..(wide * high) as usize].fill(ERROR);
    let _ = unpack(raw, wide, high, out);
}

fn unpack(raw: u128, wide: u32, high: u32, out: &mut [[u8; 4]; 144]) -> Option<()> {
    let count = (wide * high) as usize;
    let mode = bits(raw, 0, 11);
    if mode & 0x1FF == 0x1FC {
        // Het hele blok heeft één kleur.
        if mode & 0x200 != 0 || bits(raw, 10, 2) != 3 {
            return None;
        }
        // Het gebied waarvoor de kleur geldt: niet opgegeven, of met het begin voor het eind.
        let [x0, x1, y0, y1] = [12, 25, 38, 51].map(|at| bits(raw, at, 13));
        if [x0, x1, y0, y1] != [0x1FFF; 4] && (x0 >= x1 || y0 >= y1) {
            return None;
        }
        out[..count].fill(std::array::from_fn(|i| bits(raw, 72 + i as u32 * 16, 8) as u8));
        return Some(());
    }
    let (w, h, double, level) = grid(mode)?;
    let planes = 1 + u32::from(double);
    let total = w * h * planes;
    if w > wide || h > high || total > 64 {
        return None;
    }
    let used = length(level, total);
    if !(24..=96).contains(&used) {
        return None;
    }
    let parts = bits(raw, 11, 2) + 1;
    if parts == 4 && double {
        return None;
    }
    let mut end = 128 - used;
    let (start, mut modes) = (if parts == 1 { 17 } else { 29 }, [0; 4]);
    if parts == 1 {
        modes[0] = bits(raw, 13, 4);
    } else if bits(raw, 23, 2) == 0 {
        modes = [bits(raw, 25, 4); 4];
    } else {
        let more = 3 * parts - 4;
        end -= more;
        let all = bits(raw, 25, 4) | bits(raw, end, more) << 4;
        let class = bits(raw, 23, 2) - 1;
        for (i, mode) in (0..parts).zip(&mut modes) {
            *mode = (class + (all >> i & 1)) << 2 | all >> (parts + i * 2) & 3;
        }
    }
    let modes = &modes[..parts as usize];
    let mut second = 4;
    if double {
        end -= 2;
        second = bits(raw, end, 2) as usize;
    }
    let values: u32 = modes.iter().map(|m| (m / 4 + 1) * 2).sum();
    if values > 18 || end <= start {
        return None;
    }
    let fits = (4..LEVELS.len()).rev().find(|l| length(*l, values) <= end - start)?;
    let mut list = [(0, 0); 64];
    numbers(below(raw, end) >> start, fits, values as usize, &mut list);
    let mut colors = [0; 18];
    for (c, v) in colors.iter_mut().zip(&list).take(values as usize) {
        *c = color(fits, *v);
    }
    let (mut pairs, mut at) = ([None; 4], 0);
    for (pair, mode) in pairs.iter_mut().zip(modes) {
        *pair = ends(*mode, &colors[at..]);
        at += (*mode as usize / 4 + 1) * 2;
    }

    numbers(raw.reverse_bits(), level, total as usize, &mut list);
    let mut weights = [[0; 64]; 2];
    for (i, v) in list.iter().enumerate().take(total as usize) {
        weights[i % planes as usize][i / planes as usize] = weight(level, *v);
    }
    let split = Partition::new(bits(raw, 13, 10), parts, count < 31);
    let step = |n: u32| (1024 + n / 2) / (n - 1);
    let (sx, sy) = (step(wide), step(high));
    for y in 0..high {
        for x in 0..wide {
            let out = &mut out[(y * wide + x) as usize];
            let Some([low, high]) = pairs[split.of(x, y)] else { continue };
            let (gx, gy) = ((sx * x * (w - 1) + 32) >> 6, (sy * y * (h - 1) + 32) >> 6);
            let (fx, fy, first) = (gx & 15, gy & 15, ((gy >> 4) * w + (gx >> 4)) as usize);
            let both = (fx * fy + 8) >> 4;
            let share = [16 + both - fx - fy, fx - both, fy - both, both];
            let places = [first, first + 1, first + w as usize, first + w as usize + 1];
            let mix = |plane: &[u32; 64]| (places.iter().zip(share).filter(|(_, s)| *s > 0).map(|(p, s)| plane[p & 63] * s).sum::<u32>() + 8) >> 4;
            let one = mix(&weights[0]) as i32;
            let two = if double { mix(&weights[1]) as i32 } else { one };
            *out = std::array::from_fn(|c| {
                let w = if c == second { two } else { one };
                ((low[c] * 257 * (64 - w) + high[c] * 257 * w + 32) >> 14) as u8
            });
        }
    }
    Some(())
}

/// Eén vlak van `width` bij `height` naar RGBA, verdeeld over de kernen van de processor.
pub fn decode(data: &[u8], size: (u32, u32), width: usize, height: usize, out: &mut [u8]) {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let across = width.div_ceil(w);
    let strip = |first: usize, out: &mut [u8]| {
        let mut points = [[0; 4]; 144];
        for (row, out) in out.chunks_mut(width * h * 4).enumerate() {
            for x in 0..across {
                let at = ((first + row) * across + x) * 16;
                let raw = data.get(at..at + 16).map_or(0, |b| u128::from_le_bytes(b.try_into().unwrap()));
                block(raw, size, &mut points);
                let len = w.min(width - x * w);
                for (line, points) in out.chunks_exact_mut(width * 4).zip(points.chunks_exact(w)) {
                    line[x * w * 4..(x * w + len) * 4].copy_from_slice(points[..len].as_flattened());
                }
            }
        }
    };
    let out = &mut out[..width * height * 4];
    let rows = height.div_ceil(h);
    let hands = if rows * across < SPREAD { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) };
    let each = rows.div_ceil(hands);
    if hands == 1 {
        return strip(0, out);
    }
    std::thread::scope(|scope| {
        for (i, part) in out.chunks_mut(width * h * 4 * each).enumerate() {
            let strip = &strip;
            scope.spawn(move || strip(i * each, part));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// De andere uitpakker maakt foute blokken wit.
    fn whiten(out: &mut [u8]) {
        out.as_chunks_mut::<4>().0.iter_mut().filter(|p| **p == ERROR).for_each(|p| *p = [255; 4]);
    }

    /// Blokken uit de officiële ASTC-compressor plus willekeurige, met de uitkomst van een andere uitpakker.
    #[test]
    fn same_result_as_another_decoder() {
        let data = include_bytes!("../../../tests/nx/data/astc.bin");
        let sizes = [(4, 4), (5, 4), (5, 5), (6, 5), (6, 6), (8, 5), (8, 6), (8, 8), (10, 5), (10, 6), (10, 8), (10, 10), (12, 10), (12, 12)];
        const COUNT: usize = 96;
        let each = COUNT * 16 + 8;
        assert_eq!(data.len(), sizes.len() * each);
        for (size, part) in sizes.into_iter().zip(data.chunks_exact(each)) {
            let (w, h) = (size.0 as usize * COUNT, size.1 as usize);
            let mut out = vec![0; w * h * 4];
            decode(&part[..COUNT * 16], size, w, h, &mut out);
            whiten(&mut out);
            // FNV-1a over alle beeldpunten
            let print = out.iter().fold(0xCBF2_9CE4_8422_2325u64, |n, b| (n ^ u64::from(*b)).wrapping_mul(0x100_0000_01B3));
            assert_eq!(print.to_le_bytes(), part[COUNT * 16..], "{size:?}");
        }
    }

    #[test]
    fn spreading_the_work_changes_nothing() {
        let data: Vec<u8> = (0..40 * 40 * 16u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let (mut all, mut one) = (vec![0; 157 * 158 * 4], vec![0; 157 * 4 * 4]);
        decode(&data, (4, 4), 157, 158, &mut all);
        decode(&data[39 * 40 * 16..], (4, 4), 157, 2, &mut one[..157 * 2 * 4]);
        assert_eq!(all[157 * 156 * 4..], one[..157 * 2 * 4]);
    }

    /// Vergelijkt veel blokken met een bestand: `HRG_ASTC=map`, met per maat blokken en beeldpunten.
    #[test]
    #[ignore]
    fn against_files() {
        let dir = std::path::PathBuf::from(std::env::var("HRG_ASTC").unwrap());
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let Some((w, h)) = path.file_name().unwrap().to_str().unwrap().strip_suffix(".blk").and_then(|n| n.split_once('x')) else { continue };
            let size: (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
            let (data, want) = (std::fs::read(&path).unwrap(), std::fs::read(path.with_extension("rgba")).unwrap());
            let per = (size.0 * size.1 * 4) as usize;
            let (mut wrong, mut first) = (0, None);
            for (i, (raw, want)) in data.as_chunks::<16>().0.iter().zip(want.chunks_exact(per)).enumerate() {
                let mut got = vec![0; per];
                decode(raw, size, size.0 as usize, size.1 as usize, &mut got);
                whiten(&mut got);
                if got != want {
                    wrong += 1;
                    first.get_or_insert((i, u128::from_le_bytes(*raw), got.chunks(4).zip(want.chunks(4)).find(|(a, b)| a != b).map(|(a, b)| (a.to_vec(), b.to_vec()))));
                }
            }
            println!("{size:?}: {wrong} van {} anders {first:x?}", data.len() / 16);
        }
    }
}
