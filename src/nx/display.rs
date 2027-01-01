//! Beeldwachtrij (zoals Androids IGraphicBufferProducer) en het omzetten naar gewone pixels.

use super::gpu::Gpu;
use super::kernel::Event;
use super::mem::{Fault, Memory};
use std::collections::VecDeque;

/// Een beeld in RGBA, rij voor rij.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum State {
    #[default]
    Unused,
    Free,
    Dequeued,
    Queued,
    Shown,
}

#[derive(Clone, Copy, Default)]
struct Buffer {
    width: u32,
    height: u32,
    format: u32,
    map: u32,
    offset: u32,
    pitch: u32,
    block_linear: bool,
    block_log2: u32,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    state: State,
    buffer: Buffer,
    crop: [u32; 4],
    flip: u32,
    interval: u32,
}

/// Een stuk werkgeheugen dat het programma aan de videodriver heeft gemeld.
#[derive(Clone, Copy, Default)]
pub struct Map {
    pub size: u32,
    pub addr: u64,
    pub kind: u8,
    pub align: u32,
}

pub struct Display {
    slots: [Slot; 64],
    /// De beschrijving van elke buffer zoals het programma die gaf.
    described: [Vec<u32>; 64],
    queue: VecDeque<usize>,
    hold: u32,
    pub maps: Vec<Option<Map>>,
    /// Staat aan zolang er een vrije buffer is.
    pub free: Event,
    pub vsync: Event,
    /// Beelden die het programma maakte.
    pub frames: u64,
    /// Gekozen beeld dat nog niet is doorgegeven.
    fresh: Option<usize>,
    /// Gekozen om te tonen, maar misschien nog niet af bij de videokaart.
    coming: Option<Slot>,
    /// Net aangeboden beeld waar de videochip nog niets van weet.
    offer: Option<u64>,
    /// Het laatst getoonde beeld was helemaal zwart.
    pub black: bool,
    pub shown: u64,
    pub missed: u64,
}

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
const WOULD_BLOCK: i32 = -11;
const BAD_VALUE: i32 = -22;

struct Parcel<'a>(&'a [u8]);

impl Parcel<'_> {
    fn u32(&mut self) -> u32 {
        let Some((head, rest)) = self.0.split_first_chunk::<4>() else { return 0 };
        self.0 = rest;
        u32::from_le_bytes(*head)
    }
}

impl Default for Display {
    fn default() -> Self {
        Self {
            slots: [Slot::default(); 64],
            described: std::array::from_fn(|_| Vec::new()),
            queue: VecDeque::new(),
            hold: 0,
            maps: Vec::new(),
            free: Event::new(false),
            vsync: Event::new(false),
            frames: 0,
            fresh: None,
            coming: None,
            offer: None,
            black: false,
            shown: 0,
            missed: 0,
        }
    }
}

impl Display {
    fn update_free(&self) {
        self.free.set(self.slots.iter().any(|s| s.state == State::Free));
    }

    fn address(&self, buffer: &Buffer) -> Option<u64> {
        let map = self.maps.get((buffer.map as usize).wrapping_sub(1)).copied().flatten()?;
        Some(map.addr + u64::from(buffer.offset))
    }

    /// Het adres van een beeld dat zojuist aangeboden is; geeft het één keer.
    pub fn offered(&mut self) -> Option<u64> {
        self.offer.take()
    }

    /// Voert een opdracht uit en geeft het antwoordpakket.
    pub fn transact(&mut self, code: u32, parcel: &[u8]) -> Option<Vec<u8>> {
        let word = |at: usize| parcel.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        let (size, offset) = (word(0)?, word(4)?);
        let mut p = Parcel(parcel.get(offset..offset.checked_add(size)?)?);
        // Naam van de interface: vaste vlag, lengte, UTF-16 met afsluiting.
        p.u32();
        let name = (p.u32() as usize).checked_add(1)?.checked_mul(2)?.next_multiple_of(4);
        p.0 = p.0.get(name..)?;
        let mut out: Vec<u32> = Vec::new();
        const SCREEN: [u32; 4] = [WIDTH, HEIGHT, 0, 0];
        match code {
            1 => {
                // REQUEST_BUFFER: geeft de beschrijving terug die het programma zelf heeft opgegeven.
                match self.described.get(p.u32() as usize).filter(|d| !d.is_empty()) {
                    Some(description) => {
                        out.extend([1, description.len() as u32 * 4, 0]);
                        out.extend(description);
                        out.push(0);
                    }
                    None => out.extend([0, BAD_VALUE as u32]),
                }
            }
            3 => {
                let free = self.slots.iter().position(|s| s.state == State::Free);
                if let Some(slot) = free {
                    self.slots[slot].state = State::Dequeued;
                }
                // Plaats, daarna een hek zonder wachtpunten: de buffer is meteen bruikbaar.
                out.extend([free.unwrap_or(0) as u32, 1, 36, 0]);
                out.extend([0; 9]);
                out.push(if free.is_some() { 0 } else { WOULD_BLOCK as u32 });
            }
            7 => {
                let slot = p.u32() as usize;
                p.u32();
                p.u32();
                let input: Vec<u32> = (0..12).map(|_| p.u32()).collect();
                let status = match self.slots.get_mut(slot) {
                    Some(s) if s.state == State::Dequeued => {
                        s.state = State::Queued;
                        s.crop = [input[3], input[4], input[5], input[6]];
                        s.flip = input[8];
                        s.interval = input[11];
                        let buffer = s.buffer;
                        self.queue.push_back(slot);
                        self.offer = self.address(&buffer);
                        0
                    }
                    _ => BAD_VALUE,
                };
                out.extend(SCREEN);
                out[3] = self.queue.len() as u32;
                out.push(status as u32);
            }
            4 | 8 => {
                // DETACH_BUFFER, CANCEL_BUFFER
                if let Some(s) = self.slots.get_mut(p.u32() as usize).filter(|s| s.state == State::Dequeued) {
                    s.state = State::Free;
                }
                out.push(0);
            }
            9 => {
                // QUERY: breedte, hoogte, formaat, minimum aantal buffers buiten bereik
                let value = match p.u32() {
                    0 => WIDTH,
                    1 => HEIGHT,
                    2 => 1,
                    3 => 1,
                    _ => 0,
                };
                out.extend([value, 0]);
            }
            0xA => {
                out.extend(SCREEN);
                out.push(0);
            }
            0xB => {
                self.slots = [Slot::default(); 64];
                self.described.fill(Vec::new());
                self.queue.clear();
                out.push(0);
            }
            0xE => {
                let index = p.u32() as usize;
                let slot = self.slots.get_mut(index)?;
                *slot = Slot::default();
                self.described[index].clear();
                if p.u32() != 0 {
                    let len = p.u32() as usize;
                    p.u32();
                    self.described[index] = p.0.get(..len.min(0x400))?.as_chunks().0.iter().map(|b| u32::from_le_bytes(*b)).collect();
                    // "GBFR", breedte, hoogte, stride, formaat, gebruik, pid, teller, 0, aantal
                    let head: Vec<u32> = (0..10).map(|_| p.u32()).collect();
                    // Rest van NvGraphicBuffer; de eerste 12 bytes (kop) zijn weggelaten.
                    let ints: Vec<u32> = (0..head[9].min(0x80)).map(|_| p.u32()).collect();
                    let at = |byte: usize| ints.get(byte / 4 - 3).copied().unwrap_or(0);
                    const PLANE: usize = 64;
                    slot.buffer = Buffer {
                        width: head[1],
                        height: head[2],
                        format: head[4],
                        map: at(16),
                        offset: at(PLANE + 28),
                        pitch: at(PLANE + 20),
                        block_linear: at(PLANE + 16) == 3,
                        block_log2: at(PLANE + 36),
                    };
                    slot.state = State::Free;
                }
                self.queue.retain(|s| self.slots[*s].state == State::Queued);
                out.push(0);
            }
            _ => return None,
        }
        self.update_free();
        let body = out.len() as u32 * 4;
        Some([body, 16, 0, 16 + body].iter().chain(&out).flat_map(|v| v.to_le_bytes()).collect())
    }

    /// Wordt 60 keer per seconde aangeroepen. `due` is hoe vaak er sinds de vorige keer een beeld
    /// getoond had moeten worden; dan krijg je het nieuwste, als dat er is.
    pub fn refresh(&mut self, mem: &mut Memory, gpu: &mut Gpu, due: u64) -> Option<Result<Frame, String>> {
        self.vsync.set(true);
        if self.hold > 0 {
            self.hold -= 1;
        } else if let Some(next) = self.queue.pop_front() {
            self.show(next);
        }
        // Is het vorige beeld nog onderweg, dan gaat dat voor; het nieuwe komt de volgende keer.
        if due == 0 || self.coming.is_some() {
            let frame = self.arrived(mem, gpu);
            self.missed += if frame.is_none() { due } else { 0 };
            return frame;
        }
        let slot = self.fresh.take().map(|s| self.slots[s]).filter(|s| s.state == State::Shown);
        if self.shown > 0 {
            self.missed += due - slot.is_some() as u64;
        }
        self.coming = Some(slot?);
        self.arrived(mem, gpu)
    }

    /// Of er een beeld onderweg is.
    pub fn waiting(&self) -> bool {
        self.coming.is_some()
    }

    /// Het beeld dat getoond moet worden, zodra de videokaart het af heeft. Erop wachten zou alles ophouden.
    pub fn arrived(&mut self, mem: &mut Memory, gpu: &mut Gpu) -> Option<Result<Frame, String>> {
        let slot = self.coming.as_ref()?;
        if self.address(&slot.buffer).is_some_and(|addr| !gpu.finished(addr)) {
            return None;
        }
        let slot = self.coming.take()?;
        self.shown += 1;
        let frame = self.pixels(&slot, mem, gpu);
        self.black = frame.as_ref().is_ok_and(|f| f.pixels.as_chunks::<4>().0.iter().all(|p| p[..3] == [0; 3]));
        Some(frame)
    }

    fn show(&mut self, next: usize) {
        for s in self.slots.iter_mut().filter(|s| s.state == State::Shown) {
            s.state = State::Free;
        }
        let slot = &mut self.slots[next];
        slot.state = State::Shown;
        self.hold = slot.interval.clamp(1, 8) - 1;
        self.fresh = Some(next);
        self.update_free();
        self.frames += 1;
    }

    fn pixels(&self, slot: &Slot, mem: &mut Memory, gpu: &mut Gpu) -> Result<Frame, String> {
        let b = &slot.buffer;
        let bytes = match b.format {
            1 | 2 | 5 => 4,
            4 | 7 => 2,
            f => return Err(format!("Beeldformaat {f} wordt nog niet ondersteund")),
        };
        let (width, height, mut pitch) = (b.width as usize, b.height as usize, b.pitch as usize);
        let sane = (1..=4096).contains(&width) && (1..=4096).contains(&height) && b.block_log2 <= 5 && pitch >= width * bytes && pitch <= 0x8000;
        let addr = self.address(b).filter(|_| sane).ok_or("Ongeldige beeldbuffer")?;
        let rows = if b.block_linear { height.next_multiple_of(8 << b.block_log2) } else { height };
        // Heeft de videokaart het getekend, dan staat het nog niet in het geheugen van de Switch.
        let drawn = gpu.picture(addr).filter(|(w, h, data)| *w >= width && *h >= height && data.len() == w * h * bytes);
        let linear = if let Some((w, _, data)) = drawn {
            pitch = w * bytes;
            data
        } else {
            let raw = mem
                .bytes(addr, (pitch * rows) as u64)
                .map_err(|Fault { addr, .. }| format!("Beeldbuffer buiten het geheugen ({addr:#x})"))?;
            if !b.block_linear {
                raw
            } else if pitch.is_multiple_of(64) {
                untile(&raw, pitch, height, b.block_log2)
            } else {
                return Err("Ongeldige beeldbuffer".into());
            }
        };
        let [left, top, right, bottom] = slot.crop.map(|v| v as usize);
        let (left, top, right, bottom) =
            if left < right && top < bottom && right <= width && bottom <= height { (left, top, right, bottom) } else { (0, 0, width, height) };
        let mut pixels = Vec::with_capacity((right - left) * (bottom - top) * 4);
        for row in 0..bottom - top {
            let y = if slot.flip & 2 != 0 { bottom - 1 - row } else { top + row };
            let line = &linear[y * pitch + left * bytes..y * pitch + right * bytes];
            let start = pixels.len();
            match b.format {
                1 | 2 => pixels.extend_from_slice(line),
                5 => pixels.extend(line.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255])),
                4 => pixels.extend(line.as_chunks::<2>().0.iter().flat_map(|p| {
                    let v = u16::from_le_bytes(*p);
                    let (r, g, b) = ((v >> 11) as u8, (v >> 5 & 0x3F) as u8, (v & 0x1F) as u8);
                    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2, 255]
                })),
                _ => pixels.extend(line.as_chunks::<2>().0.iter().flat_map(|p| {
                    let v = u16::from_le_bytes(*p);
                    [v & 0xF, v >> 4 & 0xF, v >> 8 & 0xF, 0xF].map(|c| c as u8 * 17)
                })),
            }
            let line = pixels[start..].as_chunks_mut::<4>().0;
            line.iter_mut().for_each(|p| p[3] = 255);
            if slot.flip & 1 != 0 {
                line.reverse();
            }
        }
        Ok(Frame { width: right - left, height: bottom - top, pixels })
    }
}

/// Zet de blokindeling van de videochip (GOB's van 64x8 bytes, "16Bx2") om naar rijen.
fn untile(raw: &[u8], pitch: usize, height: usize, block_log2: u32) -> Vec<u8> {
    let mut out = vec![0; pitch * height];
    let gobs = 1usize << block_log2;
    for (y, line) in out.chunks_exact_mut(pitch).enumerate() {
        let row = y / (8 * gobs) * (pitch / 64) * gobs + y / 8 % gobs;
        let y_part = (y & 6) << 1 | y & 1;
        for (x, cell) in line.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let gob = row + x / 4 * gobs;
            let from = gob * 512 + (y_part | (x & 1) << 1 | (x & 2) << 3) * 16;
            cell.copy_from_slice(&raw[from..from + 16]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_linear_matches_definition() {
        // De omgekeerde weg, rechtstreeks volgens de beschrijving per 16 bytes in een GOB.
        let (pitch, height, log2) = (192, 40, 1);
        let gobs = 1 << log2;
        let rows = 48usize;
        let expected: Vec<u8> = (0..pitch * height).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut raw = vec![0; pitch * rows];
        for gob in 0..raw.len() / 512 {
            let block = gob / gobs;
            let (left, top) = (block % (pitch / 64) * 64, block / (pitch / 64) * 8 * gobs + gob % gobs * 8);
            for i in 0..32 {
                let y = top + ((i >> 1 & 6) | (i & 1));
                let x = left + ((i << 3 & 0x10) | (i << 1 & 0x20));
                if y < height {
                    raw[gob * 512 + i * 16..][..16].copy_from_slice(&expected[y * pitch + x..][..16]);
                }
            }
        }
        assert_eq!(untile(&raw, pitch, height, log2), expected);
    }

    #[test]
    fn buffers_are_described_as_given() {
        let send = |display: &mut Display, code, words: &[u32]| {
            // Lege naam van de interface: vlag, lengte 0, afsluiting
            let body: Vec<u32> = [0, 0, 0].iter().chain(words).copied().collect();
            let raw = [body.len() as u32 * 4, 16, 0, 0].iter().chain(&body).flat_map(|w| w.to_le_bytes()).collect::<Vec<_>>();
            let reply = display.transact(code, &raw).unwrap();
            reply[16..].as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect::<Vec<_>>()
        };
        let mut display = Display::default();
        assert_eq!(send(&mut display, 1, &[2]), [0, BAD_VALUE as u32]);
        let mut given: Vec<u32> = (100..191).collect();
        given[9] = 0x51;
        send(&mut display, 14, &[&[2, 1, 364, 0][..], &given].concat());
        assert_eq!(send(&mut display, 1, &[2]), [&[1, 364, 0][..], &given, &[0]].concat());
        send(&mut display, 14, &[2, 0]);
        assert_eq!(send(&mut display, 1, &[2]), [0, BAD_VALUE as u32]);
    }
}
