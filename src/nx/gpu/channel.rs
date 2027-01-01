//! De opdrachtstroom: registers vullen, macro's uitvoeren, en de kleine rekendelen die
//! geheugen kopiëren. Tekenen zelf gebeurt in `draw`.

use super::draw::Renderer;
use super::texture::Tiles;
use super::Space;
use crate::nx::mem::{Fault, Memory};
use std::collections::{BTreeSet, VecDeque};
use std::time::Instant;

pub const REGS: usize = 0x1000;
/// Vanaf hier roept een schrijfactie een macro aan.
const MACROS: u32 = 0xE00;

pub struct Chip<'a> {
    pub mem: &'a mut Memory,
    pub space: &'a Space,
    pub renderer: &'a mut Renderer,
    pub gaps: &'a mut BTreeSet<String>,
    pub time: u64,
}

impl Chip<'_> {
    pub fn missing(&mut self, what: impl Into<String>) {
        if self.gaps.len() < 200 {
            self.gaps.insert(what.into());
        }
    }
    fn check(&mut self, result: Result<(), Fault>, what: &str) {
        if result.is_err() {
            self.missing(format!("videochip: {what} buiten het geheugen"));
        }
    }
    /// Leest voor de chip; eerst moet wat de videokaart daar tekende in het geheugen staan.
    fn read(&mut self, va: u64, out: &mut [u8]) -> Result<(), Fault> {
        self.settle(va, out.len() as u64);
        self.space.read(self.mem, va, out)
    }
    fn settle(&mut self, va: u64, len: u64) {
        if let Some((cpu, left)) = self.space.find(va) {
            self.renderer.settle(self.mem, cpu, len.min(left));
        }
    }
}

pub struct Regs(Box<[u32; REGS]>);

impl Default for Regs {
    fn default() -> Self {
        Self(vec![0; REGS].into_boxed_slice().try_into().unwrap())
    }
}

impl std::ops::Index<usize> for Regs {
    type Output = u32;
    #[inline(always)]
    fn index(&self, at: usize) -> &u32 {
        &self.0[at & (REGS - 1)]
    }
}
impl std::ops::IndexMut<usize> for Regs {
    #[inline(always)]
    fn index_mut(&mut self, at: usize) -> &mut u32 {
        &mut self.0[at & (REGS - 1)]
    }
}

impl Regs {
    /// Een adres staat in twee registers: eerst het hoge deel.
    pub fn addr(&self, at: usize) -> u64 {
        u64::from(self[at] & 0xFF) << 32 | u64::from(self[at + 1])
    }
    pub fn float(&self, at: usize) -> f32 {
        f32::from_bits(self[at])
    }
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct ConstBuffer {
    pub va: u64,
    pub size: u32,
}

/// Een tekenopdracht die nog kan groeien: de chip tekent elk exemplaar van een reeks apart.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Draw {
    pub topology: u32,
    pub indexed: bool,
    pub first: u32,
    pub count: u32,
    pub instances: u32,
}

/// De 3D-chip.
pub struct Engine3d {
    pub regs: Regs,
    shadow: Regs,
    /// Per deel van de tekenstraat (hoekpunt, tessellatie 2x, meetkunde, pixel) de tabellen met constanten.
    pub consts: [[ConstBuffer; 18]; 5],
    code: Vec<u32>,
    starts: [u32; 128],
    /// Macro die nog gegevens verzamelt.
    call: Option<(usize, Vec<u32>)>,
    draw: Option<Draw>,
}

impl Default for Engine3d {
    fn default() -> Self {
        let mut regs = Regs::default();
        // Toestand na het aanzetten, voor wat programma's niet altijd zelf zetten.
        for i in 0..8 {
            regs[0x680 + i] = 0x1111;
        }
        for i in 0..16 {
            regs[0x286 + i * 8] = 0x6420;
        }
        regs[0x3EF] = 0xFFFF;
        regs[0x3D7] = 0xFF;
        regs[0x3D6] = 0xFF;
        regs[0x4E6] = 0xFF;
        regs[0x4E7] = 0xFF;
        regs[0x4EC] = 1f32.to_bits();
        regs[0x4ED] = 1f32.to_bits();
        regs[0x546] = 1f32.to_bits();
        regs[0x36B] = 0x1B02;
        regs[0x36C] = 0x1B02;
        regs[0x647] = 0x901;
        regs[0x648] = 0x405;
        regs[0xDF] = 1;
        // De schaduwkopie begint met dezelfde stand: programma's zetten registers daaruit terug.
        let shadow = Regs(regs.0.clone());
        Self { regs, shadow, consts: Default::default(), code: vec![0; 0x800], starts: [0; 128], call: None, draw: None }
    }
}

pub struct Channel {
    pub syncpoint: u32,
    engines: [u32; 8],
    pub threed: Engine3d,
    twod: Regs,
    copy: Regs,
    inline: Regs,
    compute: Regs,
    /// Gegevens die rechtstreeks uit de opdrachtstroom naar het geheugen gaan.
    data: Vec<u8>,
    own: Regs,
    /// Opdracht die over het eind van een stuk heen loopt: (deel, register, resterend, ophogen).
    pending: (usize, u32, u32, Step),
    job: Option<Job>,
}

/// Opdrachtlijsten waar de chip nog mee bezig is.
struct Job {
    entries: VecDeque<u64>,
    /// De lijst van nu, en tot waar die uitgevoerd is.
    words: Vec<u32>,
    at: usize,
}

/// Om de zoveel opdrachten kijken we op de klok.
const LOOK: u32 = 16;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Always,
    Never,
    Once,
}

impl Channel {
    pub fn new(syncpoint: u32) -> Self {
        Self {
            syncpoint,
            engines: [0; 8],
            threed: Engine3d::default(),
            twod: Regs::default(),
            copy: Regs::default(),
            inline: Regs::default(),
            compute: Regs::default(),
            data: Vec::new(),
            own: Regs::default(),
            pending: (0, 0, 0, Step::Always),
            job: None,
        }
    }

    /// Zet een rij opdrachtlijsten klaar; `step` voert ze uit. De vorige rij moet af zijn.
    pub fn submit(&mut self, entries: VecDeque<u64>) {
        debug_assert!(self.job.is_none());
        self.job = Some(Job { entries, words: Vec::new(), at: 0 });
    }

    /// Werkt tot ongeveer `until` aan de klaargezette opdrachten. `true` als alles af is.
    pub fn step(&mut self, chip: &mut Chip, until: Option<Instant>) -> bool {
        let Some(mut job) = self.job.take() else { return true };
        loop {
            if job.at < job.words.len() {
                job.at = self.list(chip, &job.words, job.at, until);
                if job.at < job.words.len() {
                    self.job = Some(job);
                    return false;
                }
            }
            let Some(entry) = job.entries.pop_front() else { break };
            let (va, count) = (entry & 0xFF_FFFF_FFFC, (entry >> 42 & 0x1F_FFFF) as usize);
            let mut raw = vec![0; count * 4];
            if chip.read(va, &mut raw).is_err() {
                chip.missing("videochip: opdrachtlijst buiten het geheugen");
                continue;
            }
            job.at = 0;
            job.words.clear();
            job.words.extend(raw.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)));
            chip.renderer.work.words += job.words.len() as u64;
        }
        self.threed.finish_macro(chip);
        self.threed.flush(chip);
        true
    }

    /// Voert opdrachten uit vanaf `at` en geeft terug tot waar hij gekomen is.
    fn list(&mut self, chip: &mut Chip, words: &[u32], mut at: usize, until: Option<Instant>) -> usize {
        let mut turns = 0u32;
        while at < words.len() {
            turns += 1;
            if turns.is_multiple_of(LOOK) && until.is_some_and(|t| Instant::now() >= t) {
                return at;
            }
            let (sub, method, left, step) = &mut self.pending;
            if *left == 0 {
                let head = words[at];
                at += 1;
                (*sub, *method) = ((head >> 13 & 7) as usize, head & 0x1FFF);
                let count = head >> 16 & 0x1FFF;
                (*left, *step) = match head >> 29 {
                    0 if head >> 16 & 3 == 0 => (head >> 18 & 0x7FF, Step::Always),
                    2 if head >> 16 & 3 == 0 => (head >> 18 & 0x7FF, Step::Never),
                    1 => (count, Step::Always),
                    3 => (count, Step::Never),
                    5 => (count, Step::Once),
                    4 => {
                        let (sub, method) = (*sub, *method);
                        self.write(chip, sub, method, &[count]);
                        continue;
                    }
                    _ => {
                        chip.missing(format!("videochip: opdracht {head:#010x}"));
                        return words.len();
                    }
                };
                continue;
            }
            // Zolang het register niet verandert gaan de gegevens in één keer door.
            let run = match step {
                Step::Never => (*left as usize).min(words.len() - at),
                _ => 1,
            };
            let (to, register) = (*sub, *method);
            *left -= run as u32;
            match step {
                Step::Always => *method += 1,
                Step::Once => (*method, *step) = (*method + 1, Step::Never),
                Step::Never => {}
            }
            self.write(chip, to, register, &words[at..at + run]);
            at += run;
        }
        at
    }

    fn write(&mut self, chip: &mut Chip, sub: usize, method: u32, values: &[u32]) {
        let last = *values.last().unwrap_or(&0);
        if method < 0x40 {
            self.own[method as usize] = last;
            match method {
                0 => self.engines[sub] = last & 0xFFFF,
                7 if last & 0x1F == 2 => {
                    // Meld dat we zover zijn: een getal, en zo nodig de tijd erachter.
                    let (at, value) = (self.own.addr(4), self.own[6]);
                    let done = release(chip, at, value, last >> 24 & 1 != 0);
                    chip.check(done, "sein");
                }
                _ => {}
            }
            return;
        }
        let class = match self.engines[sub] {
            // Vaste indeling als het programma niets kiest.
            0 => [0xB197, 0xB1C0, 0xA140, 0x902D, 0xB0B5, 0, 0, 0][sub],
            c => c,
        };
        match class {
            0xB197 => match method {
                0x60..=0x6D => self.inline_write(chip, class, method, values),
                _ => self.threed.write(chip, method, values),
            },
            0xA140 => self.inline_write(chip, class, method, values),
            0xB1C0 => match method {
                0x60..=0x6D => self.inline_write(chip, class, method, values),
                _ => {
                    self.compute[method as usize] = last;
                    if method == 0xAF {
                        self.threed.flush(chip);
                        self.launch(chip);
                    }
                    if method == 0x6C3 {
                        report(chip, &self.compute);
                    }
                }
            },
            0x902D => {
                self.twod[method as usize] = last;
                if method == 0x237 {
                    self.threed.flush(chip);
                    chip.renderer.blit(chip.mem, chip.space, chip.gaps, &self.twod);
                }
            }
            0xB0B5 => {
                self.copy[method as usize] = last;
                if method == 0xC0 {
                    self.threed.flush(chip);
                    let done = copy(chip, &self.copy);
                    chip.check(done, "kopie");
                }
            }
            _ => chip.missing(format!("videochip: deel {class:#06x}")),
        }
    }

    /// Start een rekenprogramma. De opdracht zelf staat in het geheugen.
    fn launch(&mut self, chip: &mut Chip) {
        let mut raw = [0; 256];
        if chip.read(u64::from(self.compute[0xAD]) << 8, &mut raw).is_err() {
            return chip.missing("videochip: rekenopdracht buiten het geheugen");
        }
        let job: [u32; 64] = std::array::from_fn(|i| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap()));
        chip.renderer.compute(chip.mem, chip.space, chip.gaps, &self.compute, &job);
        // Tot twee seinen als het klaar is.
        for (i, at) in [(10, 23), (11, 26)] {
            if job[6] >> i & 1 != 0 {
                let done = release(chip, u64::from(job[at]) | u64::from(job[at + 1] & 0xFF) << 32, job[at + 2], job[at + 1] >> 31 != 0);
                chip.check(done, "sein");
            }
        }
    }

    fn inline_write(&mut self, chip: &mut Chip, class: u32, method: u32, values: &[u32]) {
        let regs = match class {
            0xB197 => &mut self.threed.regs,
            0xB1C0 => &mut self.compute,
            _ => &mut self.inline,
        };
        if method != 0x6D {
            regs[method as usize] = *values.last().unwrap_or(&0);
            if method == 0x6C {
                self.data.clear();
            }
            return;
        }
        let (line, lines) = (regs[0x60] as usize, regs[0x61] as usize);
        let total = (line * lines).next_multiple_of(4);
        self.data.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        if self.data.len() < total || total == 0 {
            return;
        }
        let (va, pitch, linear) = (regs.addr(0x62), u64::from(regs[0x64]), regs[0x6C] & 1 != 0);
        let tiles = Tiles::new(regs[0x66] as usize, regs[0x67] as usize, regs[0x68] as usize, regs[0x65] >> 4 & 7, regs[0x65] >> 8 & 7);
        let at = (regs[0x6A] as usize, regs[0x6B] as usize, regs[0x69] as usize);
        // Een wachtende tekenopdracht hoort nog bij de oude gegevens.
        self.threed.flush(chip);
        let result = if linear {
            (0..lines).try_for_each(|y| chip.space.write(chip.mem, va + y as u64 * pitch, &self.data[y * line..][..line]))
        } else {
            write_tiles(chip, va, &tiles, at, line, &self.data[..line * lines])
        };
        self.data.clear();
        chip.check(result, "gegevens");
    }
}

fn write_tiles(chip: &mut Chip, va: u64, tiles: &Tiles, at: (usize, usize, usize), line: usize, data: &[u8]) -> Result<(), Fault> {
    let lines = data.len() / line.max(1);
    let (from, to) = tiles.span(at, line, lines);
    let mut raw = vec![0; to - from];
    // Komt er een heel nieuw plaatje, dan doet wat er getekend was er niet meer toe.
    let place = chip.space.find(va).filter(|f| tiles.filled(at, line, lines) && f.1 >= raw.len() as u64);
    if place.is_some() {
        chip.space.read(chip.mem, va, &mut raw)?;
    } else {
        chip.read(va + from as u64, &mut raw)?;
    }
    tiles.put(&mut raw, from, at, line, data);
    chip.space.write(chip.mem, va + from as u64, &raw)?;
    if let Some((cpu, _)) = place {
        chip.renderer.overwritten(chip.mem, cpu, raw.len() as u64);
    }
    Ok(())
}

fn read_tiles(chip: &mut Chip, va: u64, tiles: &Tiles, at: (usize, usize, usize), line: usize, data: &mut [u8]) -> Result<(), Fault> {
    let (from, to) = tiles.span(at, line, data.len() / line.max(1));
    let mut raw = vec![0; to - from];
    chip.read(va + from as u64, &mut raw)?;
    tiles.get(&raw, from, at, line, data);
    Ok(())
}

fn release(chip: &mut Chip, va: u64, value: u32, short: bool) -> Result<(), Fault> {
    let mut out = value.to_le_bytes().to_vec();
    if !short {
        out.extend([0; 4]);
        out.extend(chip.time.to_le_bytes());
    }
    chip.space.write(chip.mem, va, &out)
}

/// "Report semaphore": een sein, of een teller uitlezen.
fn report(chip: &mut Chip, regs: &Regs) {
    let (va, how) = (regs.addr(0x6C0), regs[0x6C3]);
    let value = match how & 3 {
        0 => regs[0x6C2],
        // Tellers houden we niet bij. "Veel zichtbaar" laat een programma niets ten onrechte weglaten.
        2 if how >> 23 & 0x1F == 0x15 => 0x10_0000,
        2 => 0,
        _ => return,
    };
    let done = release(chip, va, value, how >> 28 & 1 != 0);
    chip.check(done, "sein");
}

/// Kopieeropdracht van de losse kopieerchip.
fn copy(chip: &mut Chip, regs: &Regs) -> Result<(), Fault> {
    let how = regs[0xC0];
    let (from, to) = (regs.addr(0x100), regs.addr(0x102));
    if how & 3 != 0 {
        let places = [from, to].map(|va| chip.space.find(va).map_or(0, |f| f.0));
        chip.renderer.note(|| format!("kopie {how:#x} van {:#x} naar {:#x}: {}x{} omzetting {:#x}, bron {:x?} doel {:x?}", places[0], places[1], regs[0x106], regs[0x107], regs[0x1C2], &regs.0[0x1CA..0x1D0], &regs.0[0x1C3..0x1C9]));
        let lines = if how >> 9 & 1 != 0 { regs[0x107] as usize } else { 1 };
        let remap = (how >> 10 & 1 != 0).then(|| regs[0x1C2]);
        let size = remap.map_or(1, |r| (r >> 16 & 3) as usize + 1);
        let (units_in, units_out) = remap.map_or((1, 1), |r| (size * ((r >> 20 & 3) as usize + 1), size * ((r >> 24 & 3) as usize + 1)));
        let count = regs[0x106] as usize;
        let (line_in, line_out) = (count * units_in, count * units_out);
        if line_in.saturating_mul(lines) > 1 << 30 || line_out.saturating_mul(lines) > 1 << 30 {
            return Err(Fault { addr: from, write: false });
        }
        let used = remap.is_none_or(|r| (0..=(r >> 24 & 3)).any(|i| r >> (i * 4) & 7 < 4));
        let mut data = vec![0; line_in * lines];
        let side = |base: usize, unit: usize| {
            let origin = regs[base + 5];
            (
                Tiles::new(regs[base + 1] as usize * unit, regs[base + 2] as usize, regs[base + 3] as usize, regs[base] >> 4 & 7, regs[base] >> 8 & 7),
                ((origin & 0xFFFF) as usize * unit, (origin >> 16) as usize, regs[base + 4] as usize),
            )
        };
        if used {
            if how >> 7 & 1 != 0 {
                for (y, row) in data.chunks_exact_mut(line_in.max(1)).enumerate() {
                    chip.read(from.wrapping_add_signed(y as i64 * i64::from(regs[0x104] as i32)), row)?;
                }
            } else {
                let (tiles, at) = side(0x1CA, units_in);
                read_tiles(chip, from, &tiles, at, line_in, &mut data)?;
            }
        }
        if let Some(r) = remap {
            let mut out = Vec::with_capacity(line_out * lines);
            let fixed = [regs[0x1C0].to_le_bytes(), regs[0x1C1].to_le_bytes()];
            for (i, cell) in data.chunks_exact(units_in).enumerate() {
                for part in 0..units_out / size {
                    match r >> (part * 4) & 7 {
                        n @ 0..=3 => out.extend_from_slice(cell.get(n as usize * size..(n as usize + 1) * size).unwrap_or(&[0; 4][..size])),
                        n @ 4..=5 => out.extend_from_slice(&fixed[n as usize - 4][..size]),
                        _ => {
                            chip.missing("videochip: kopie die delen overslaat");
                            out.extend_from_slice(&[0; 4][..size]);
                        }
                    }
                }
                debug_assert_eq!(out.len(), (i + 1) * units_out);
            }
            data = out;
        }
        if how >> 8 & 1 != 0 {
            for (y, row) in data.chunks_exact(line_out.max(1)).enumerate() {
                let va = to.wrapping_add_signed(y as i64 * i64::from(regs[0x105] as i32));
                chip.settle(va, row.len() as u64);
                chip.space.write(chip.mem, va, row)?;
            }
        } else {
            let (tiles, at) = side(0x1C3, units_out);
            write_tiles(chip, to, &tiles, at, line_out, &data)?;
        }
    }
    match how >> 3 & 3 {
        kind @ 1..=2 => release(chip, regs.addr(0x90), regs[0x92], kind == 1),
        _ => Ok(()),
    }
}

impl Engine3d {
    fn write(&mut self, chip: &mut Chip, method: u32, values: &[u32]) {
        if method >= MACROS {
            if method & 1 == 0 {
                self.finish_macro(chip);
                self.call = Some((((method - MACROS) as usize / 2) & 127, Vec::new()));
            }
            if let Some((_, args)) = &mut self.call {
                args.extend_from_slice(values);
            }
            return;
        }
        self.finish_macro(chip);
        match method {
            0x46 => {
                for v in values {
                    let at = self.regs[0x45] as usize % self.code.len();
                    self.code[at] = *v;
                    self.regs[0x45] += 1;
                }
            }
            0x48 => {
                for v in values {
                    self.starts[self.regs[0x47] as usize & 127] = *v;
                    self.regs[0x47] += 1;
                }
            }
            0x8E4..=0x8F3 => self.load_consts(chip, values),
            _ => values.iter().for_each(|v| self.set(chip, method, *v)),
        }
    }

    fn load_consts(&mut self, chip: &mut Chip, values: &[u32]) {
        // De lopende tekenopdracht hoort nog bij de oude waarden.
        self.flush(chip);
        let data: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let va = self.regs.addr(0x8E1) + u64::from(self.regs[0x8E3]);
        self.regs[0x8E3] += data.len() as u32;
        let done = chip.space.write(chip.mem, va, &data);
        chip.check(done, "constanten");
    }

    /// Schrijft één register, met de gevolgen die dat heeft.
    fn set(&mut self, chip: &mut Chip, method: u32, value: u32) {
        let at = method as usize;
        let value = match self.regs[0x49] & 3 {
            0 | 1 => {
                self.shadow[at] = value;
                value
            }
            3 if method != 0x49 => self.shadow[at],
            _ => value,
        };
        match method {
            0x8E4..=0x8F3 => return self.load_consts(chip, &[value]),
            0x46 | 0x48 => return self.write(chip, method, &[value]),
            // Het begin van de volgende in een reeks exemplaren laat de opdracht doorgroeien.
            0x35D | 0x35E | 0x485 | 0x486 | 0x585 | 0x586 | 0x5F7..=0x5FE => {}
            _ if self.regs[at] != value || matches!(method, 0x674 | 0x6C3) => self.flush(chip),
            _ => {}
        }
        self.regs[at] = value;
        match method {
            0x35E | 0x5F8 if value != 0 => self.count(chip, method == 0x5F8, value),
            0x485 | 0x486 | 0x5F9..=0x5FE => self.short_draw(chip, method, value),
            0x674 => chip.renderer.clear(chip.mem, chip.space, chip.gaps, self, value),
            0x6C3 => report(chip, &self.regs),
            0x8C4 => {
                // Firmwarefunctie "register schrijven": programma's wachten tot die klaar meldt.
                self.regs[0xD00] = 1;
                self.shadow[0xD00] = 1;
            }
            0x900..=0x927 if at & 7 == 4 => {
                let (stage, index) = ((at - 0x900) / 8, (value >> 4 & 0x1F) as usize);
                let buffer = ConstBuffer { va: self.regs.addr(0x8E1), size: self.regs[0x8E0] & 0x1_FFFF };
                if let Some(slot) = self.consts[stage].get_mut(index) {
                    *slot = if value & 1 != 0 { buffer } else { ConstBuffer::default() };
                }
            }
            _ => {}
        }
    }

    /// Tekenopdracht in één woord: begin, aantal en vorm. Er is een soort voor het eerste exemplaar
    /// en een voor elk volgende.
    fn short_draw(&mut self, chip: &mut Chip, method: u32, value: u32) {
        let (indexed, again) = match method {
            0x485 | 0x486 => (false, method == 0x486),
            _ => (true, method >= 0x5FC),
        };
        if indexed {
            let format = 2 - (method - 0x5F9) % 3; // 32, 16 of 8 bits
            if self.regs[0x5F6] != format {
                self.flush(chip);
                self.regs[0x5F6] = format;
            }
        }
        let next = Draw { topology: value >> 28, indexed, first: value & 0xFFFF, count: value >> 16 & 0xFFF, instances: 1 };
        if let Some(draw) = self.draw.as_mut().filter(|d| again && Draw { instances: 1, ..**d } == next) {
            draw.instances += 1;
            return;
        }
        self.flush(chip);
        if next.count > 0 {
            self.draw = Some(next);
        }
    }

    fn count(&mut self, chip: &mut Chip, indexed: bool, count: u32) {
        let begin = self.regs[0x586];
        let next = Draw { topology: begin & 0xFFFF, indexed, first: self.regs[if indexed { 0x5F7 } else { 0x35D }], count, instances: 1 };
        if begin >> 26 & 3 != 0 {
            if let Some(draw) = &mut self.draw {
                if (Draw { instances: 1, ..*draw }) == next {
                    draw.instances += begin >> 26 & 1;
                    return;
                }
            }
        }
        self.flush(chip);
        self.draw = Some(next);
    }

    /// Voert de verzamelde tekenopdracht uit.
    pub fn flush(&mut self, chip: &mut Chip) {
        if let Some(mut draw) = self.draw.take() {
            // De vorm kan ook los ingesteld staan, met een iets andere nummering.
            if self.regs[0x652] & 1 != 0 {
                draw.topology = match self.regs[0x65C] {
                    0 => draw.topology,
                    1 => 0,
                    2 => 1,
                    other => other,
                };
            }
            chip.renderer.draw(chip.mem, chip.space, chip.gaps, self, draw);
        }
    }

    fn finish_macro(&mut self, chip: &mut Chip) {
        if let Some((n, args)) = self.call.take() {
            chip.renderer.work.macros += 1;
            if self.run_macro(chip, self.starts[n] as usize, &args).is_none() {
                chip.missing(format!("videochip: macro {n} klopt niet"));
            }
        }
    }

    /// Kleine programma's die registers schrijven. `None` als de macro niet klopt.
    fn run_macro(&mut self, chip: &mut Chip, mut pc: usize, args: &[u32]) -> Option<()> {
        let mut r = [0u32; 8];
        let mut args = args.iter().copied();
        r[1] = args.next().unwrap_or(0);
        let (mut method, mut step, mut carry) = (0u32, 0u32, false);
        // Waar het na de volgende instructie verder gaat; een sprong werkt altijd één instructie later.
        let mut later: Option<Option<usize>> = None;
        for _ in 0..1_000_000 {
            let op = *self.code.get(pc)?;
            let after = later.take();
            let (a, b) = (r[(op >> 11 & 7) as usize], r[(op >> 14 & 7) as usize]);
            let imm = op as i32 >> 14;
            let (at_b, size, at_a) = (op >> 17 & 31, op >> 22 & 31, op >> 27);
            let mask = (1u32 << size).wrapping_sub(1);
            let mut jump = None;
            if op & 7 == 7 {
                if (a == 0) == (op >> 4 & 1 == 0) {
                    let target = pc.checked_add_signed(imm as isize)?;
                    if op >> 5 & 1 != 0 {
                        pc = target;
                        continue;
                    }
                    jump = Some(Some(target));
                }
            } else {
                let result = match op & 7 {
                    0 => {
                        let c = u32::from(carry);
                        let mut wide = |v: u64| {
                            carry = v >> 32 != 0;
                            v as u32
                        };
                        let (x, y) = (u64::from(a), u64::from(b));
                        match op >> 17 & 31 {
                            0 => wide(x + y),
                            1 => wide(x + y + u64::from(c)),
                            2 => wide(x + u64::from(!b) + 1),
                            3 => wide(x + u64::from(!b) + u64::from(c)),
                            8 => a ^ b,
                            9 => a | b,
                            10 => a & b,
                            11 => a & !b,
                            12 => !(a & b),
                            _ => return None,
                        }
                    }
                    1 => a.wrapping_add_signed(imm),
                    2 => a & !(mask << at_a) | (b >> at_b & mask) << at_a,
                    3 => (b.checked_shr(a).unwrap_or(0) & mask) << at_a,
                    4 => (b >> at_b & mask).checked_shl(a).unwrap_or(0),
                    5 => self.regs[a.wrapping_add_signed(imm) as usize & 0xFFF],
                    _ => return None,
                };
                let how = op >> 4 & 7;
                let value = if matches!(how, 0 | 3 | 5 | 6) { args.next().unwrap_or(0) } else { result };
                let (keep, send) = match how {
                    0 => (value, None),
                    1 | 2 => (result, None),
                    3 => (value, Some(result)),
                    4 => (result, Some(result)),
                    5 => (value, None),
                    6 => (result, Some(value)),
                    _ => (result, Some(result >> 12 & 0x3F)),
                };
                if matches!(how, 2 | 5..=7) {
                    (method, step) = (result & 0xFFF, result >> 12 & 0x3F);
                }
                let to = (op >> 8 & 7) as usize;
                if to != 0 {
                    r[to] = keep;
                }
                if let Some(v) = send {
                    self.set(chip, method, v);
                    method = method.wrapping_add(step) & 0xFFF;
                }
            }
            // Een sprong die doorgaat wint het van "hierna klaar".
            if op >> 7 & 1 != 0 && jump.is_none() {
                jump = Some(None);
            }
            pc = match after {
                Some(Some(target)) => target,
                Some(None) => return Some(()),
                None => pc + 1,
            };
            later = jump;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_draws_and_shadow_registers() {
        let (mut mem, space, mut renderer, mut gaps) = (Memory::default(), Space::default(), Renderer::default(), BTreeSet::new());
        let mut chip = Chip { mem: &mut mem, space: &space, renderer: &mut renderer, gaps: &mut gaps, time: 0 };
        let mut engine = Engine3d::default();
        // Terugzetten uit de schaduwkopie geeft de beginstand, geen nul.
        engine.write(&mut chip, 0x49, &[3]);
        engine.write(&mut chip, 0xDF, &[0]);
        assert_eq!(engine.regs[0xDF], 1);
        engine.write(&mut chip, 0x49, &[0]);
        let word = 4 << 28 | 6 << 16 | 2;
        engine.write(&mut chip, 0x5FA, &[word]);
        engine.write(&mut chip, 0x5FD, &[word, word]);
        assert_eq!(engine.draw, Some(Draw { topology: 4, indexed: true, first: 2, count: 6, instances: 3 }));
        assert_eq!(engine.regs[0x5F6], 1);
        engine.draw = None;
        engine.write(&mut chip, 0x485, &[word]);
        assert_eq!(engine.draw, Some(Draw { topology: 4, indexed: false, first: 2, count: 6, instances: 1 }));
    }
}
