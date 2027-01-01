//! De mengtafel van het systeem. Een spel geeft per beeldje door welke stemmen er zijn en hoe ze
//! door de tussenmengsels naar de luidsprekers lopen; wij mengen dat in stukjes van 5 ms.

use super::{downmix, level, Chunk, Event, CHUNK, DOWNMIX, RATE};
use crate::nx::mem::Memory;
use std::collections::BTreeSet;

const BUFFERS: usize = 24;
const HEADER: usize = 0x40;
const UNUSED: u32 = 0x7FFF_FFFF;
const NO_SPLITTER: u32 = u32::MAX;
const MAX_ITEMS: usize = 4096;

fn word(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn long(data: &[u8], at: usize) -> u64 {
    word(data, at) as u64 | (word(data, at + 4) as u64) << 32
}

fn half(data: &[u8], at: usize) -> i16 {
    data.get(at..at + 2).map_or(0, |b| i16::from_le_bytes([b[0], b[1]]))
}

fn float(data: &[u8], at: usize) -> f32 {
    level(f32::from_bits(word(data, at)))
}

fn flag(data: &[u8], at: usize) -> bool {
    data.get(at).is_some_and(|b| *b != 0)
}

pub struct Settings {
    pub rate: u32,
    pub samples: u32,
    pub buffers: usize,
    mixes: usize,
    voices: usize,
    sinks: usize,
    effects: usize,
    revision: u32,
}

impl Settings {
    pub fn new(data: &[u8]) -> Option<Self> {
        if data.len() < 0x34 {
            return None;
        }
        let n = |at| word(data, at) as usize;
        let raw = word(data, 0x30);
        let out = Self {
            rate: word(data, 0),
            samples: word(data, 4),
            buffers: n(8),
            mixes: n(0xC) + 1,
            voices: n(0x10),
            sinks: n(0x14),
            effects: n(0x18),
            revision: (raw >> 24).wrapping_sub(b'0' as u32),
        };
        let fine = [32000, 48000].contains(&out.rate)
            && raw & 0xFF_FFFF == u32::from_le_bytes(*b"REV\0")
            && (1..100).contains(&out.revision)
            && [out.buffers, out.mixes, out.voices, out.sinks, out.effects].iter().all(|n| *n <= MAX_ITEMS);
        fine.then_some(out)
    }

    /// Geheugen dat het spel voor de mengtafel moet vrijhouden. Wij gebruiken het niet.
    pub fn work_size(&self) -> u64 {
        let size = 0x2_0000 + self.voices * 0x800 + self.mixes * 0xA00 + self.effects * 0x300 + self.buffers * 0x1000 + self.sinks * 0x200;
        (size as u64).next_multiple_of(0x1000)
    }
}

/// Een filter met twee geheugenplaatsen, zoals in elke gelijkrichter van een mengtafel.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Filter {
    b: [f32; 3],
    a: [f32; 2],
}

impl Filter {
    fn fixed(data: &[u8], at: usize) -> Self {
        let q14 = |n: usize| half(data, at + n * 2) as f32 / 16384.0;
        Self { b: [0, 1, 2].map(q14), a: [3, 4].map(q14) }
    }
    fn run(&self, memory: &mut [f32; 2], samples: &mut [f32; CHUNK]) {
        for s in samples {
            let x = *s;
            let y = x * self.b[0] + memory[0];
            *memory = [x * self.b[1] + y * self.a[0] + memory[1], x * self.b[2] + y * self.a[1]];
            *s = y;
        }
        // Uitstervende of op hol geslagen filters mogen de rest niet verpesten.
        for m in memory {
            if !m.is_finite() || m.abs() < 1e-15 {
                *m = 0.0;
            }
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Wave {
    addr: u64,
    size: u64,
    start: u32,
    end: u32,
    looping: bool,
    last: bool,
    /// Aantal herhalingen; negatief is eindeloos.
    loops: i32,
    context: u64,
    loop_range: Option<(u32, u32)>,
}

const PCM16: u8 = 2;
const PCM32: u8 = 4;
const FLOAT: u8 = 5;
const ADPCM: u8 = 6;
const STARTED: u8 = 0;
const STOPPED: u8 = 1;

/// Stand van de ADPCM-uitpakker.
#[derive(Clone, Copy, Default)]
struct Unpack {
    history: [i32; 2],
    /// Het laatst gelezen blokje van veertien monsters.
    block: Option<(u64, [u8; 8])>,
}

#[derive(Default)]
struct Voice {
    used: bool,
    state: u8,
    format: u8,
    rate: u32,
    pitch: f32,
    volume: f32,
    old_volume: f32,
    channels: usize,
    filters: [Option<Filter>; 2],
    extra: u64,
    mix: u32,
    splitter: u32,
    waves: [Option<Wave>; 4],
    ids: [u32; 6],

    now: usize,
    /// Monsters sinds het begin van het huidige stuk.
    at: u32,
    looped: i32,
    /// Plek tussen twee monsters.
    part: f64,
    past: [[f32; 4]; 6],
    memory: [[[f32; 2]; 2]; 6],
    old_mix: [[f32; BUFFERS]; 6],
    unpack: Unpack,
    coefs: Option<(u64, [i16; 16])>,
    played: u64,
    consumed: u32,
    /// Het laatste stuk was op terwijl er nog iets had moeten komen.
    dry: bool,
    late: u32,
    /// Hardste monster van het laatste stukje.
    peak: f32,
}

impl Voice {
    fn update(&mut self, data: &[u8]) {
        let fresh = flag(data, 8);
        self.used = flag(data, 9);
        if !self.used {
            return;
        }
        if fresh {
            *self = Self { used: true, now: half(data, data.len() - 0x170 + 0x40) as usize % 4, ..Self::default() };
        }
        // Nieuwere spellen sturen de filters als kommagetallen; alles erna schuift dan op.
        let shift = data.len() - 0x170;
        (self.state, self.format) = (data[0xA], data[0xB]);
        (self.rate, self.channels) = (word(data, 0xC), (word(data, 0x18) as usize).min(6));
        (self.pitch, self.volume) = (float(data, 0x1C), float(data, 0x20));
        if fresh {
            self.old_volume = self.volume;
        }
        self.filters = [0, 1].map(|n| {
            if shift == 0 {
                flag(data, 0x24 + n * 12).then(|| Filter::fixed(data, 0x26 + n * 12))
            } else {
                let at = 0x24 + n * 0x18;
                let f = |i: usize| float(data, at + 4 + i * 4);
                flag(data, at).then(|| Filter { b: [f(0), f(1), f(2)], a: [f(3), f(4)] })
            }
        });
        let data = &data[shift..];
        let extra = long(data, 0x48);
        if extra != self.extra {
            (self.extra, self.coefs) = (extra, None);
        }
        (self.mix, self.splitter) = (word(data, 0x58), word(data, 0x5C));
        self.ids = [0, 1, 2, 3, 4, 5].map(|i| word(data, 0x140 + i * 4));
        for _ in 0..data[0x159].min(4) {
            self.finish();
        }
        for n in 0..4 {
            let wave = &data[0x60 + n * 0x38..][..0x38];
            if flag(wave, 0x1A) {
                continue; // die hadden we al
            }
            let range = (word(wave, 0x30), word(wave, 0x34));
            let new = Wave {
                addr: long(wave, 0),
                size: long(wave, 8),
                start: word(wave, 0x10),
                end: word(wave, 0x14),
                looping: flag(wave, 0x18),
                last: flag(wave, 0x19),
                loops: word(wave, 0x1C) as i32,
                context: if long(wave, 0x28) >= 6 { long(wave, 0x20) } else { 0 },
                loop_range: (range.1 > range.0).then_some(range),
            };
            self.waves[n] = (new.addr != 0 && new.size != 0).then_some(new);
        }
        if self.dry && self.waves[self.now].is_some() {
            self.late += 1;
            self.dry = false;
        }
        if self.state == STOPPED {
            while self.waves[self.now].is_some() {
                self.finish();
            }
            self.played = 0;
            self.dry = false;
            (self.part, self.past, self.unpack) = (0.0, Default::default(), Unpack::default());
        }
    }

    /// Het huidige stuk is klaar; door naar het volgende.
    fn finish(&mut self) {
        if let Some(wave) = self.waves[self.now].take() {
            self.consumed = self.consumed.wrapping_add(1);
            self.now = (self.now + 1) % 4;
            if wave.last {
                self.played = 0;
            }
        }
        (self.at, self.looped) = (0, 0);
    }

    fn restart(&mut self, mem: &mut Memory, wave: &Wave) {
        // ADPCM rekent verder op de vorige waarden; het spel geeft mee welke dat hier zijn.
        if self.format == ADPCM && wave.context != 0 {
            if let Ok(raw) = mem.read::<6>(wave.context) {
                self.unpack.history = [half(&raw, 2) as i32, half(&raw, 4) as i32];
            }
        }
    }

    /// Leest de volgende monsters; `out` per kanaal. Wat er niet is blijft stil.
    fn read(&mut self, mem: &mut Memory, out: &mut [Vec<f32>]) {
        let want = out[0].len();
        let (mut done, mut stuck) = (0, 0);
        while done < want {
            let Some(wave) = self.waves[self.now] else { return };
            let (start, end) = match wave.loop_range {
                Some(range) if self.looped > 0 => range,
                _ => (wave.start, wave.end),
            };
            if self.at == 0 {
                self.restart(mem, &wave);
            }
            let count = (end.saturating_sub(start).saturating_sub(self.at) as usize).min(want - done);
            let from = start as u64 + self.at as u64;
            if self.format == ADPCM {
                self.adpcm(mem, &wave, from, &mut out[0][done..done + count]);
            } else {
                pcm(mem, &wave, self.format, from, self.channels, done, count, out);
            }
            done += count;
            self.at += count as u32;
            self.played += count as u64;
            if self.at >= end.saturating_sub(start) {
                let again = wave.looping && (wave.loops <= 0 || self.looped < wave.loops);
                if again {
                    (self.at, self.looped) = (0, self.looped.saturating_add(1));
                } else {
                    self.finish();
                    self.dry = !wave.last && self.waves[self.now].is_none();
                }
            }
            // Een leeg stuk dat eindeloos herhaalt mag ons niet ophouden.
            stuck = if count == 0 { stuck + 1 } else { 0 };
            if stuck > 8 {
                return;
            }
        }
    }

    fn adpcm(&mut self, mem: &mut Memory, wave: &Wave, from: u64, out: &mut [f32]) {
        let coefs = self.coefs.get_or_insert_with(|| {
            let raw = mem.read::<32>(self.extra).unwrap_or([0; 32]);
            (self.extra, std::array::from_fn(|i| half(&raw, i * 2)))
        });
        for (n, out) in (from..).zip(out) {
            let (block, inside) = (wave.addr + n / 14 * 8, (n % 14) as usize);
            if n / 14 * 8 + 1 + inside as u64 / 2 >= wave.size {
                return;
            }
            let raw = match self.unpack.block {
                Some((at, raw)) if at == block && inside != 0 => raw,
                _ => {
                    let mut raw = [0; 8];
                    let left = (wave.size - n / 14 * 8).min(8) as usize;
                    let _ = mem.read_into(block, &mut raw[..left]);
                    self.unpack.block = Some((block, raw));
                    raw
                }
            };
            let byte = raw[1 + inside / 2];
            let nibble = ((if inside.is_multiple_of(2) { byte } else { byte << 4 }) as i8 >> 4) as i32;
            let pair = (raw[0] >> 4 & 7) as usize * 2;
            let [h0, h1] = self.unpack.history;
            let guess = coefs.1[pair] as i64 * h0 as i64 + coefs.1[pair + 1] as i64 * h1 as i64;
            let value = (((nibble << (raw[0] & 15) << 11) as i64 + 1024 + guess) >> 11).clamp(-32768, 32767) as i32;
            self.unpack.history = [value, h0];
            *out = value as f32 / 32768.0;
        }
    }

    /// Het volgende stukje op ons tempo, per kanaal.
    fn next(&mut self, mem: &mut Memory) -> Vec<[f32; CHUNK]> {
        let step = (self.rate as f64 * self.pitch as f64 / RATE as f64).clamp(0.0, 16.0);
        let end = self.part + step * CHUNK as f64;
        let count = end as usize;
        let mut raw = vec![vec![0.0; count + 4]; self.channels];
        let mut fresh = vec![vec![0.0; count]; self.channels];
        if count > 0 {
            self.read(mem, &mut fresh);
        }
        let first = self.part;
        self.part = end - count as f64;
        let mut out = vec![[0.0; CHUNK]; self.channels];
        for (c, out) in out.iter_mut().enumerate() {
            let raw = &mut raw[c];
            raw[..4].copy_from_slice(&self.past[c]);
            raw[4..].copy_from_slice(&fresh[c]);
            self.past[c].copy_from_slice(&raw[count..]);
            if step == 1.0 && first == 0.0 {
                out.copy_from_slice(&raw[1..CHUNK + 1]);
            } else {
                for (i, out) in out.iter_mut().enumerate() {
                    let at = first + step * i as f64;
                    let (n, t) = (at as usize, at.fract() as f32);
                    let [a, b, c, d] = [raw[n], raw[n + 1], raw[n + 2], raw[n + 3]];
                    // Vloeiende kromme door vier monsters.
                    let (m0, m1) = ((c - a) / 2.0, (d - b) / 2.0);
                    *out = b + t * (m0 + t * (3.0 * (c - b) - 2.0 * m0 - m1 + t * (2.0 * (b - c) + m0 + m1)));
                }
            }
            for (filter, memory) in self.filters.iter().zip(&mut self.memory[c]) {
                if let Some(filter) = filter {
                    filter.run(memory, out);
                }
            }
            ramp(out, self.old_volume, self.volume);
        }
        self.old_volume = self.volume;
        out
    }
}

#[allow(clippy::too_many_arguments)]
fn pcm(mem: &mut Memory, wave: &Wave, format: u8, from: u64, channels: usize, done: usize, count: usize, out: &mut [Vec<f32>]) {
    let size = if format == PCM16 { 2 } else { 4 };
    let frame = size * channels;
    let at = from * frame as u64;
    let bytes = (count * frame).min(wave.size.saturating_sub(at) as usize);
    let Ok(raw) = mem.bytes(wave.addr + at, bytes as u64) else { return };
    for (i, samples) in raw.chunks_exact(frame).enumerate() {
        for (c, s) in samples.chunks_exact(size).enumerate() {
            out[c][done + i] = match format {
                PCM16 => half(s, 0) as f32 / 32768.0,
                PCM32 => word(s, 0) as i32 as f32 / 2_147_483_648.0,
                _ => float(s, 0),
            };
        }
    }
}

fn peak(samples: &[[f32; CHUNK]]) -> f32 {
    samples.iter().flatten().fold(0.0, |a, b| a.max(b.abs()))
}

/// Past de sterkte aan zonder tik: geleidelijk van oud naar nieuw.
fn ramp(samples: &mut [f32; CHUNK], old: f32, new: f32) {
    let step = (new - old) / CHUNK as f32;
    samples.iter_mut().enumerate().for_each(|(i, s)| *s *= old + step * i as f32);
}

fn add(to: &mut [f32; CHUNK], from: &[f32; CHUNK], old: f32, new: f32) {
    if old == 0.0 && new == 0.0 {
        return;
    }
    let step = (new - old) / CHUNK as f32;
    for (i, (to, from)) in to.iter_mut().zip(from).enumerate() {
        *to += from * (old + step * i as f32);
    }
}

#[derive(Clone)]
struct Mix {
    used: bool,
    volume: f32,
    buffers: usize,
    matrix: Box<[[f32; BUFFERS]; BUFFERS]>,
    to: u32,
    splitter: u32,
}

impl Default for Mix {
    fn default() -> Self {
        Self { used: false, volume: 0.0, buffers: 0, matrix: Box::new([[0.0; BUFFERS]; BUFFERS]), to: UNUSED, splitter: NO_SPLITTER }
    }
}

#[derive(Clone, Default)]
struct Effect {
    kind: u8,
    enabled: bool,
    mix: u32,
    order: u32,
    data: Vec<u8>,
    memory: [[f32; 2]; 6],
}

#[derive(Clone)]
struct Target {
    mix: u32,
    used: bool,
    volumes: [f32; BUFFERS],
}

#[derive(Clone, Default)]
struct Sink {
    used: bool,
    inputs: Vec<usize>,
    coefs: Option<[f32; 4]>,
}

type Buffers = Vec<[f32; CHUNK]>;

pub struct Renderer {
    pub settings: Settings,
    pub playing: bool,
    /// Seint na elk gemengd stukje.
    pub event: Event,
    /// Wat het spel vroeg en wij nog niet kunnen.
    pub gaps: BTreeSet<String>,
    voices: Vec<Voice>,
    /// Sterkte per kanaal naar elke mengbuffer.
    levels: Vec<[f32; BUFFERS]>,
    mixes: Vec<Mix>,
    effects: Vec<Effect>,
    splitters: Vec<Vec<u32>>,
    targets: Vec<Option<Target>>,
    sinks: Vec<Sink>,
    chunks: u64,
    /// Hardste monster per mengsel in het laatste stukje.
    peaks: Vec<f32>,
    /// Hoe vaak het vervolg van een stem te laat kwam.
    pub late: u32,
}

impl Renderer {
    pub fn new(settings: Settings) -> Self {
        Self {
            playing: false,
            event: Event::new(false),
            gaps: BTreeSet::new(),
            voices: (0..settings.voices).map(|_| Voice::default()).collect(),
            levels: vec![[0.0; BUFFERS]; settings.voices],
            mixes: vec![Mix::default(); settings.mixes],
            effects: vec![Effect::default(); settings.effects],
            splitters: Vec::new(),
            targets: Vec::new(),
            sinks: vec![Sink::default(); settings.sinks],
            settings,
            chunks: 0,
            peaks: Vec::new(),
            late: 0,
        }
    }

    /// Verwerkt de nieuwe stand van het spel en maakt het antwoord.
    pub fn update(&mut self, input: &[u8]) -> Option<Vec<u8>> {
        let size = |n: usize| word(input, 4 + n * 4) as usize;
        let [behavior, pools, voices, levels, effects, mixes, sinks, performance] = [0, 1, 2, 3, 4, 5, 6, 7].map(size);
        let info = size(9);
        let end = word(input, 0x3C) as usize;
        if input.len() < HEADER || end > input.len() {
            return None;
        }
        let mut at = HEADER + behavior;
        let mut take = |size: usize| {
            let part = input.get(at..at.checked_add(size)?)?;
            at += size;
            Some(part)
        };
        let (pools, levels, voices, effects) = (take(pools)?, take(levels)?, take(voices)?, take(effects)?);
        // De verdelers staan hiertussen zonder eigen lengte; de rest tellen we dus vanaf het eind.
        let tail = end.checked_sub(info.checked_add(performance)?.checked_add(sinks)?.checked_add(mixes)?).filter(|t| *t >= at)?;
        let split = &input[at..tail];
        let (mixes, sinks) = (&input[tail..tail + mixes], &input[tail + mixes..tail + mixes + sinks]);

        for data in levels.as_chunks::<0x70>().0 {
            if let Some(level) = self.levels.get_mut(word(data, 0) as usize) {
                *level = std::array::from_fn(|i| float(data, 4 + i * 4));
            }
        }
        let mut answer = vec![0; HEADER];
        for pool in pools.as_chunks::<0x20>().0 {
            // Aankoppelen en loskoppelen van geheugen lukt altijd meteen.
            let state = match word(pool, 0x10) {
                2 => 3u32,
                4 => 5,
                _ => 0,
            };
            answer.extend([state, 0, 0, 0].map(u32::to_le_bytes).concat());
        }
        let pools_out = answer.len() - HEADER;
        let each = voices.len() / self.voices.len().max(1);
        if ![0, 0x170, 0x188].contains(&each) {
            return None;
        }
        for (i, voice) in self.voices.iter_mut().enumerate() {
            if each != 0 {
                voice.update(&voices[i * each..][..each]);
                self.late += std::mem::take(&mut voice.late);
                if voice.used && ![PCM16, PCM32, FLOAT, ADPCM].contains(&voice.format) {
                    self.gaps.insert(format!("soort opname {}", voice.format));
                }
            }
            answer.extend(voice.played.to_le_bytes());
            answer.extend([voice.consumed, 0].map(u32::to_le_bytes).concat());
        }
        let voices_out = self.voices.len() * 0x10;
        let status = if self.settings.revision >= 9 { 0x90 } else { 0x10 };
        let each = effects.len() / self.effects.len().max(1);
        for (i, effect) in self.effects.iter_mut().enumerate() {
            if each >= 0xB0 {
                effect.update(&effects[i * each..][..each], &mut self.gaps);
            }
            let start = answer.len();
            answer.push(if effect.enabled { 3 } else { 4 });
            answer.resize(start + status, 0);
        }
        let effects_out = self.effects.len() * status;
        self.update_splitters(split);
        self.update_mixes(mixes);
        let each = sinks.len() / self.sinks.len().max(1);
        for (i, sink) in self.sinks.iter_mut().enumerate() {
            if each >= 0x140 {
                sink.update(&sinks[i * each..][..each], &mut self.gaps);
            }
        }
        let sinks_out = self.sinks.len() * 0x20;
        answer.resize(answer.len() + sinks_out + 0x10 + 0xB0, 0);
        // Hoeveel stukjes er tot nu toe gemengd zijn.
        let info = if self.settings.revision >= 5 { 0x10 } else { 0 };
        if info != 0 {
            answer.extend([self.chunks, 0].map(u64::to_le_bytes).concat());
        }
        let total = answer.len();
        let sizes = [0xB0, pools_out, voices_out, 0, effects_out, 0, sinks_out, 0x10, 0, info];
        answer[..4].copy_from_slice(&input[..4]);
        for (i, size) in sizes.into_iter().enumerate() {
            answer[4 + i * 4..8 + i * 4].copy_from_slice(&(size as u32).to_le_bytes());
        }
        answer[0x3C..0x40].copy_from_slice(&(total as u32).to_le_bytes());
        Some(answer)
    }

    fn update_splitters(&mut self, data: &[u8]) {
        if data.get(..4) != Some(b"SNDH") {
            return;
        }
        let mut at = 0x20;
        while let Some(part) = data.get(at..at + 0x10) {
            let id = word(part, 4) as usize;
            if id >= MAX_ITEMS {
                return;
            }
            if part.starts_with(b"SNDI") {
                let count = (word(part, 0xC) as usize).min(MAX_ITEMS);
                if self.splitters.len() <= id {
                    self.splitters.resize(id + 1, Vec::new());
                }
                self.splitters[id] = (0..count).map(|i| word(data, at + 0x10 + i * 4)).collect();
                at += 0x1C + count * 4;
            } else if part.starts_with(b"SNDD") {
                if self.targets.len() <= id {
                    self.targets.resize(id + 1, None);
                }
                let volumes = std::array::from_fn(|i| float(data, at + 8 + i * 4));
                self.targets[id] = Some(Target { mix: word(data, at + 0x68), used: flag(data, at + 0x6C), volumes });
                at += 0x70;
            } else {
                return;
            }
        }
    }

    fn update_mixes(&mut self, data: &[u8]) {
        const SIZE: usize = 0x930;
        // Nieuwere spellen sturen alleen wat veranderd is, met een kopje ervoor.
        let list = if data.len() % SIZE == 0x20 { &data[0x20..] } else { data };
        for (i, data) in list.as_chunks::<SIZE>().0.iter().enumerate() {
            let id = if list.len() == data.len() * self.mixes.len() && !flag(data, 0xC) { i } else { word(data, 0x10) as usize };
            let Some(mix) = self.mixes.get_mut(id) else { continue };
            mix.used = flag(data, 0xC);
            mix.volume = float(data, 0);
            mix.buffers = (word(data, 8) as usize).min(BUFFERS);
            for (n, row) in mix.matrix.iter_mut().enumerate() {
                *row = std::array::from_fn(|i| float(data, 0x24 + (n * BUFFERS + i) * 4));
            }
            (mix.to, mix.splitter) = (word(data, 0x924), word(data, 0x928));
        }
    }

    /// Waar een stem of tussenmengsel via een verdeler heen gaat, voor kanaal `n` van `step`.
    fn targets(&self, splitter: u32, n: usize, step: usize) -> impl Iterator<Item = &Target> {
        let list = self.splitters.get(splitter as usize).map_or(&[][..], Vec::as_slice);
        list.iter().skip(n).step_by(step.max(1)).filter_map(|id| self.targets.get(*id as usize)?.as_ref()).filter(|t| t.used)
    }

    /// Volgorde waarin de mengsels aan de beurt zijn: wie ergens heen stuurt gaat voor.
    fn order(&self) -> Vec<usize> {
        let mut order = Vec::new();
        let mut waiting: Vec<usize> = (0..self.mixes.len()).filter(|i| self.mixes[*i].used || *i == 0).collect();
        let feeds = |from: usize, to: usize| {
            let mix = &self.mixes[from];
            from != 0 && (mix.to == to as u32 || mix.splitter != NO_SPLITTER && self.targets(mix.splitter, 0, 1).any(|t| t.mix == to as u32))
        };
        while !waiting.is_empty() {
            // Bij een kringetje pakken we gewoon de achterste.
            let next = waiting.iter().rposition(|to| !waiting.iter().any(|from| from != to && feeds(*from, *to))).unwrap_or(waiting.len() - 1);
            order.push(waiting.remove(next));
        }
        order
    }

    /// Wat elke stem en elk mengsel nu doet, om haperen te onderzoeken.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        for (i, v) in self.voices.iter().enumerate().filter(|(_, v)| v.used) {
            let waves: Vec<_> = (0..4).map(|n| v.waves[(v.now + n) % 4].map(|w| (w.addr, w.size, w.start, w.end, w.looping, w.last, w.loops))).collect();
            let levels: Vec<_> = (0..v.channels).map(|c| self.levels.get(v.ids[c] as usize).map_or(0.0, |l| l.iter().fold(0.0f32, |a, b| a.max(b.abs())))).collect();
            out += &format!(
                "  stem {i}: stand {} soort {} tempo {} x{} sterkte {} piek {:.4} mengsel {} verdeler {} niveaus {levels:?} plek {} gespeeld {} op {} stukken {waves:x?}\n",
                v.state, v.format, v.rate, v.pitch, v.volume, v.peak, v.mix, v.splitter as i32, v.at, v.played, v.consumed
            );
        }
        for (i, m) in self.mixes.iter().enumerate().filter(|(_, m)| m.used) {
            out += &format!("  mengsel {i}: sterkte {} piek {:.4} naar {} verdeler {}\n", m.volume, self.peaks.get(i).unwrap_or(&0.0), m.to as i32, m.splitter as i32);
        }
        for e in self.effects.iter().filter(|e| e.enabled) {
            out += &format!("  effect soort {} op mengsel {} volgorde {}\n", e.kind, e.mix, e.order);
        }
        out
    }

    pub fn mix(&mut self, mem: &mut Memory, out: &mut Chunk) {
        if !self.playing {
            return;
        }
        let mut buffers: Vec<Buffers> = self.mixes.iter().map(|m| vec![[0.0; CHUNK]; m.buffers]).collect();
        for n in 0..self.voices.len() {
            let mut voice = std::mem::take(&mut self.voices[n]);
            voice.peak = 0.0;
            let silent = !voice.used || voice.state != STARTED || voice.channels == 0 || voice.waves[voice.now].is_none() && voice.past.iter().flatten().all(|v| *v == 0.0);
            if !silent && [PCM16, PCM32, FLOAT, ADPCM].contains(&voice.format) {
                let samples = voice.next(mem);
                voice.peak = peak(&samples);
                for (c, samples) in samples.iter().enumerate() {
                    if voice.splitter != NO_SPLITTER {
                        for target in self.targets(voice.splitter, c, voice.channels) {
                            if let Some(to) = buffers.get_mut(target.mix as usize) {
                                to.iter_mut().zip(target.volumes).for_each(|(to, v)| add(to, samples, v, v));
                            }
                        }
                    } else if let (Some(to), Some(levels)) = (buffers.get_mut(voice.mix as usize), self.levels.get(voice.ids[c] as usize)) {
                        for (b, to) in to.iter_mut().enumerate() {
                            add(to, samples, voice.old_mix[c][b], levels[b]);
                        }
                        voice.old_mix[c] = *levels;
                    }
                }
            }
            self.voices[n] = voice;
        }
        self.peaks = vec![0.0; self.mixes.len()];
        for n in self.order() {
            let mut own = std::mem::take(&mut buffers[n]);
            let mut effects: Vec<_> = self.effects.iter_mut().filter(|e| e.enabled && e.mix == n as u32).collect();
            effects.sort_by_key(|e| e.order);
            effects.into_iter().for_each(|e| e.run(&mut own));
            self.peaks[n] = peak(&own);
            let mix = &self.mixes[n];
            if n == 0 {
                own.iter_mut().flatten().for_each(|s| *s *= mix.volume);
                buffers[0] = own;
                continue;
            }
            if mix.splitter != NO_SPLITTER {
                for (from, samples) in own.iter().enumerate() {
                    for target in self.targets(mix.splitter, from, mix.buffers) {
                        if let Some(to) = buffers.get_mut(target.mix as usize) {
                            to.iter_mut().zip(target.volumes).for_each(|(to, v)| add(to, samples, v * mix.volume, v * mix.volume));
                        }
                    }
                }
            } else if let Some(to) = buffers.get_mut(mix.to as usize) {
                for (samples, row) in own.iter().zip(mix.matrix.iter()) {
                    to.iter_mut().zip(row).for_each(|(to, v)| add(to, samples, v * mix.volume, v * mix.volume));
                }
            }
        }
        for sink in self.sinks.iter().filter(|s| s.used) {
            let side = |n: usize, i: usize| sink.inputs.get(n).and_then(|b| buffers.first()?.get(*b)).map_or(0.0, |b| b[i]);
            for (i, out) in out.iter_mut().enumerate() {
                let sample = match sink.inputs.len() {
                    1 => [side(0, i); 2],
                    6 => downmix([0, 1, 2, 3, 4, 5].map(|n| side(n, i)), sink.coefs.unwrap_or(DOWNMIX)),
                    _ => [side(0, i), side(1, i)],
                };
                (0..2).for_each(|s| out[s] += sample[s]);
            }
        }
        self.chunks += 1;
        self.event.set(true);
    }
}

impl Effect {
    fn update(&mut self, data: &[u8], gaps: &mut BTreeSet<String>) {
        if flag(data, 1) || data[0] != self.kind {
            self.memory = Default::default();
        }
        (self.kind, self.enabled) = (data[0], flag(data, 2) && data[0] != 0);
        (self.mix, self.order) = (word(data, 4), word(data, 0x18));
        self.data = data[0x20..].to_vec();
        let name = match self.kind {
            2 | 8 => "effect dat het spel zelf uitrekent",
            3 => "echo",
            4 | 5 => "galm",
            7 | 9 => "begrenzer",
            _ => return,
        };
        if self.enabled {
            gaps.insert(name.into());
        }
    }

    fn run(&mut self, buffers: &mut Buffers) {
        let data = &self.data;
        let pairs = |count: usize, to: usize| (0..count).map(move |i| (data[i] as usize, data[to + i] as usize));
        match self.kind {
            // Van buffer naar buffer, met een sterkte.
            1 => {
                for (i, (from, to)) in pairs((word(data, 0x90) as usize).min(BUFFERS), 24).enumerate() {
                    let volume = float(data, 0x30 + i * 4);
                    if let Some(samples) = buffers.get(from).copied().filter(|_| to < buffers.len()) {
                        add(&mut buffers[to], &samples, volume, volume);
                    }
                }
            }
            6 => {
                let filter = Filter::fixed(data, 12);
                for (i, (from, to)) in pairs(data[22].min(6) as usize, 6).enumerate() {
                    if let Some(mut samples) = buffers.get(from).copied().filter(|_| to < buffers.len()) {
                        filter.run(&mut self.memory[i], &mut samples);
                        buffers[to] = samples;
                    }
                }
            }
            // Wat we nog niet kunnen laat het geluid onveranderd door.
            _ => {}
        }
    }
}

impl Sink {
    fn update(&mut self, data: &[u8], gaps: &mut BTreeSet<String>) {
        const DEVICE: u8 = 1;
        self.used = flag(data, 1) && data[0] == DEVICE;
        if flag(data, 1) && !self.used {
            gaps.insert("meeluisteren met het mengsel".into());
        }
        let count = (word(data, 0x120) as usize).min(6);
        self.inputs = data[0x124..0x124 + count].iter().map(|b| *b as usize).collect();
        self.coefs = flag(data, 0x12B).then(|| [0, 1, 2, 3].map(|i| float(data, 0x12C + i * 4)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nx::mem::{Kind, R, W};

    const WAVES: u64 = 0x10_0000;

    fn put(data: &mut [u8], at: usize, bytes: &[u8]) {
        data[at..at + bytes.len()].copy_from_slice(bytes);
    }

    struct Table {
        behavior: Vec<u8>,
        pools: Vec<u8>,
        levels: Vec<u8>,
        voices: Vec<u8>,
        effects: Vec<u8>,
        split: Vec<u8>,
        mixes: Vec<u8>,
        sinks: Vec<u8>,
        revision: u8,
    }

    impl Table {
        /// Eén stem (twee kanalen), een tussenmengsel en twee luidsprekers.
        fn new() -> Self {
            let mut t = Self {
                behavior: vec![0; 0x10],
                pools: vec![0; 0x40],
                levels: vec![0; 0xE0],
                voices: vec![0; 0x2E0],
                effects: vec![0; 0xC0],
                split: Vec::new(),
                mixes: vec![0; 2 * 0x930],
                sinks: vec![0; 0x140],
                revision: 4,
            };
            put(&mut t.pools, 0x10, &[4]);
            put(&mut t.pools, 0x30, &[2]);
            for c in 0..2usize {
                put(&mut t.levels, c * 0x70, &[c as u8]);
                put(&mut t.levels, c * 0x70 + 4 + c * 4, &1f32.to_le_bytes());
            }
            put(&mut t.voices, 0, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 1, STARTED, PCM16]);
            put(&mut t.voices, 0xC, &48000u32.to_le_bytes());
            put(&mut t.voices, 0x18, &[2]);
            put(&mut t.voices, 0x1C, &1f32.to_le_bytes());
            put(&mut t.voices, 0x20, &1f32.to_le_bytes());
            put(&mut t.voices, 0x58, &1u32.to_le_bytes());
            put(&mut t.voices, 0x5C, &NO_SPLITTER.to_le_bytes());
            put(&mut t.voices, 0x144, &[1]);
            for m in 0..2usize {
                let at = m * 0x930;
                put(&mut t.mixes, at, &(if m == 0 { 1f32 } else { 0.5 }).to_le_bytes());
                put(&mut t.mixes, at + 8, &[2, 0, 0, 0, 1, 0, 0, 0, m as u8]);
                put(&mut t.mixes, at + 0x24, &1f32.to_le_bytes());
                put(&mut t.mixes, at + 0x24 + 25 * 4, &1f32.to_le_bytes());
                put(&mut t.mixes, at + 0x924, &(if m == 0 { UNUSED } else { 0 }).to_le_bytes());
                put(&mut t.mixes, at + 0x928, &NO_SPLITTER.to_le_bytes());
            }
            put(&mut t.sinks, 0, &[1, 1]);
            put(&mut t.sinks, 0x120, &[2, 0, 0, 0, 0, 1]);
            t
        }

        fn wave(&mut self, n: usize, size: u64, samples: u32, flags: [u8; 3]) {
            let at = 0x60 + n * 0x38;
            put(&mut self.voices, at, &WAVES.to_le_bytes());
            put(&mut self.voices, at + 8, &size.to_le_bytes());
            put(&mut self.voices, at + 0x14, &samples.to_le_bytes());
            put(&mut self.voices, at + 0x18, &flags);
        }

        fn bytes(&self) -> Vec<u8> {
            let parts = [&self.behavior, &self.pools, &self.levels, &self.voices, &self.effects, &self.split, &self.mixes, &self.sinks];
            let mut out = vec![0; HEADER];
            parts.iter().for_each(|p| out.extend_from_slice(p));
            out.extend([0; 0x10]);
            put(&mut out, 0, &[b'R', b'E', b'V', b'0' + self.revision]);
            let sizes = [self.behavior.len(), self.pools.len(), self.voices.len(), self.levels.len(), self.effects.len(), self.mixes.len(), self.sinks.len(), 0x10];
            sizes.iter().enumerate().for_each(|(i, s)| put(&mut out, 4 + i * 4, &(*s as u32).to_le_bytes()));
            let total = out.len() as u32;
            put(&mut out, 0x3C, &total.to_le_bytes());
            out
        }

        fn renderer(&self) -> Renderer {
            let mut raw = vec![0; 0x34];
            for (i, v) in [48000u32, 240, 4, 1, 2, 1, 1].into_iter().enumerate() {
                put(&mut raw, i * 4, &v.to_le_bytes());
            }
            put(&mut raw, 0x30, &[b'R', b'E', b'V', b'0' + self.revision]);
            let mut renderer = Renderer::new(Settings::new(&raw).unwrap());
            renderer.playing = true;
            renderer
        }
    }

    fn memory() -> Memory {
        let mut mem = Memory::default();
        assert!(mem.map(WAVES, 0x1_0000, Kind::Heap, R | W));
        mem
    }

    fn run(renderer: &mut Renderer, mem: &mut Memory, chunks: usize) -> Vec<[f32; 2]> {
        (0..chunks)
            .flat_map(|_| {
                let mut out = [[0.0; 2]; CHUNK];
                renderer.mix(mem, &mut out);
                out
            })
            .collect()
    }

    #[test]
    fn voices_reach_the_speakers() {
        let mut mem = memory();
        for i in 0..1000u64 {
            mem.write(WAVES + i * 4, &[8192i16.to_le_bytes(), (-16384i16).to_le_bytes()].concat()).unwrap();
        }
        let mut table = Table::new();
        table.wave(0, 1000, 250, [0, 0, 0]);
        table.wave(1, 1000, 250, [0, 1, 0]);
        let mut renderer = table.renderer();
        let answer = renderer.update(&table.bytes()).unwrap();
        assert_eq!(word(&answer, 0x3C) as usize, answer.len());
        assert_eq!((answer[HEADER], answer[HEADER + 0x10]), (5, 3), "geheugen aan- en losgekoppeld");
        // Het eerste stukje loopt de sterkte op, daarna is hij vol (tussenmengsel staat op de helft).
        let out = run(&mut renderer, &mut mem, 3);
        assert!(out[1][0] < 0.01 && out[120][0] > 0.05, "{:?}", &out[..3]);
        assert_eq!(out[300], [0.125, -0.25]);
        assert_eq!(out[700], [0.0; 2]);
        assert!(renderer.event.is_set());
        // Het spel leest terug dat beide stukken op zijn; het laatste zette de teller op nul.
        put(&mut table.voices, 8, &[0]);
        table.wave(0, 1000, 250, [0, 0, 1]);
        table.wave(1, 1000, 250, [0, 1, 1]);
        let answer = renderer.update(&table.bytes()).unwrap();
        assert_eq!((word(&answer, HEADER + 0x20), word(&answer, HEADER + 0x28)), (0, 2));
        assert!(run(&mut renderer, &mut mem, 1).iter().all(|s| *s == [0.0; 2]), "niet nog een keer");
    }

    #[test]
    fn loops_and_changes_speed_without_clicks() {
        let mut mem = memory();
        // Precies één golf van 480 monsters; op halve snelheid wordt dat 50 Hz.
        for i in 0..480u64 {
            let v = ((i as f64 / 480.0 * std::f64::consts::TAU).sin() * 16000.0) as i16;
            mem.write(WAVES + i * 4, &[v.to_le_bytes(), v.to_le_bytes()].concat()).unwrap();
        }
        let mut table = Table::new();
        put(&mut table.voices, 0xC, &24000u32.to_le_bytes());
        table.wave(0, 1920, 480, [1, 0, 0]);
        let mut renderer = table.renderer();
        renderer.update(&table.bytes()).unwrap();
        let out = run(&mut renderer, &mut mem, 40);
        for (i, s) in out.iter().enumerate().skip(CHUNK + 6) {
            let want = ((i as f64 - 6.0) / 960.0 * std::f64::consts::TAU).sin() * 16000.0 / 32768.0 / 2.0;
            assert!((s[0] as f64 - want).abs() < 0.001, "{i}: {} {want}", s[0]);
        }
    }

    #[test]
    fn unpacks_adpcm() {
        let mut mem = memory();
        // Voorspeller 1 telt het vorige monster mee (1,0 in 1/2048), dus elk cijfertje is een stap.
        mem.write(WAVES + 0x1000 + 4, &2048i16.to_le_bytes()).unwrap();
        mem.write(WAVES, &[0x18, 0x12, 0xF0, 0, 0, 0, 0, 0, 0x08, 0x70]).unwrap();
        let mut table = Table::new();
        put(&mut table.voices, 0xB, &[ADPCM]);
        put(&mut table.voices, 0x18, &[1]);
        put(&mut table.voices, 0x48, &(WAVES + 0x1000).to_le_bytes());
        table.wave(0, 10, 16, [0, 0, 0]);
        let mut renderer = table.renderer();
        renderer.update(&table.bytes()).unwrap();
        let mut out = [vec![0.0; 18]];
        renderer.voices[0].read(&mut mem, &mut out);
        let steps: Vec<i32> = out[0].iter().map(|v| (v * 128.0) as i32).collect();
        assert_eq!(steps, [1, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 7, 0, 0, 0]);
    }

    #[test]
    fn splitters_send_to_several_mixes() {
        let mut mem = memory();
        for i in 0..2000u64 {
            mem.write(WAVES + i * 2, &16384i16.to_le_bytes()).unwrap();
        }
        let mut table = Table::new();
        table.wave(0, 4000, 1000, [0, 0, 0]);
        put(&mut table.voices, 0x5C, &[0; 4]);
        let mut split = b"SNDH".to_vec();
        split.resize(0x20, 0);
        split.extend(b"SNDI");
        // Kanaal 0 naar 0 en 2, kanaal 1 naar 1.
        [0u32, 48000, 3, 0, 1, 2, 0, 0, 0].iter().for_each(|v| split.extend(v.to_le_bytes()));
        for (id, mix, volumes) in [(0u32, 0u32, [0.5f32, 0.0]), (1, 0, [0.0, 0.25]), (2, 1, [0.5, 0.0])] {
            let at = split.len();
            split.extend(b"SNDD");
            split.resize(at + 0x70, 0);
            put(&mut split, at + 4, &id.to_le_bytes());
            put(&mut split, at + 8, &volumes.map(f32::to_le_bytes).concat());
            put(&mut split, at + 0x68, &mix.to_le_bytes());
            put(&mut split, at + 0x6C, &[1]);
        }
        split.resize(split.len().next_multiple_of(16), 0);
        table.split = split;
        let mut renderer = table.renderer();
        renderer.update(&table.bytes()).unwrap();
        // Links: 0,5 x 0,5 rechtstreeks plus 0,5 x 0,5 via het tussenmengsel op de helft.
        assert_eq!(run(&mut renderer, &mut mem, 1)[100], [0.375, 0.125]);
    }

    #[test]
    fn garbage_never_panics() {
        let mut mem = memory();
        let mut table = Table::new();
        table.wave(0, 1000, 250, [1, 0, 0]);
        table.wave(1, 1000, 0, [1, 0, 0]);
        for revision in [4, 9, 12] {
            table.revision = revision;
            if revision == 12 {
                table.voices.resize(0x310, 0);
            }
            let good = table.bytes();
            let mut seed = 1u32;
            for round in 0..600 {
                let mut bad = good.clone();
                for _ in 0..1 + round % 12 {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    // Ook vaak in de kop en de stem zelf.
                    let at = seed as usize % if round % 2 == 0 { bad.len() } else { 0x300 };
                    bad[at] = (seed >> 24) as u8;
                }
                let mut renderer = table.renderer();
                renderer.update(&bad);
                run(&mut renderer, &mut mem, 2);
            }
        }
    }
}
