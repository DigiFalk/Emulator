//! De videochip van de Switch (Tegra X1, "Maxwell"): de driver waar programma's mee praten,
//! de opdrachtstroom en het tekenen zelf, dat via Vulkan op de videokaart van de speler gebeurt.

mod astc;
mod channel;
mod draw;
mod formats;
mod images;
mod pipelines;
pub mod shader;
mod spirv;
mod texture;
mod textures;
mod trail;
mod video;
mod vulkan;
mod work;

use super::display::Map;
use super::kernel::Event;
use super::mem::{Fault, Memory};
use channel::Channel;
use draw::Renderer;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

pub const OK: u32 = 0;
pub const NOT_IMPLEMENTED: u32 = 1;
pub const BAD_PARAMETER: u32 = 4;
const INSUFFICIENT_MEMORY: u32 = 6;

/// Pagina's van 64 KiB, zoals de echte chip ze voor grote buffers gebruikt.
const BIG_PAGE: u64 = 0x1_0000;
const SPACE_START: u64 = 0x0400_0000;
const SPACE_END: u64 = 1 << 40;
/// Zoveel wachtpunten heeft de chip.
const SYNCPOINTS: usize = 192;

/// De adresruimte van de videochip: welk stuk daarvan bij welk geheugen van het programma hoort.
#[derive(Default)]
pub struct Space {
    /// Beginadres naar (grootte, adres bij de processor, nummer van de buffer).
    maps: BTreeMap<u64, (u64, u64, u32)>,
    reserved: BTreeMap<u64, u64>,
}

impl Space {
    /// Het adres bij de processor, en hoeveel bytes er daarna nog aaneengesloten zijn.
    pub fn find(&self, va: u64) -> Option<(u64, u64)> {
        let (start, (size, cpu, _)) = self.maps.range(..=va).next_back()?;
        let into = va - start;
        (into < *size).then(|| (cpu + into, size - into))
    }

    /// Roept `f` aan voor elk aaneengesloten stuk.
    fn pieces(&self, mut va: u64, mut len: u64, mut f: impl FnMut(u64, usize, usize) -> Result<(), Fault>) -> Result<(), Fault> {
        let mut done = 0;
        while len > 0 {
            let (cpu, left) = self.find(va).ok_or(Fault { addr: va, write: false })?;
            let now = left.min(len);
            f(cpu, done, now as usize)?;
            (va, len, done) = (va + now, len - now, done + now as usize);
        }
        Ok(())
    }

    pub fn read(&self, mem: &mut Memory, va: u64, out: &mut [u8]) -> Result<(), Fault> {
        self.pieces(va, out.len() as u64, |cpu, at, len| mem.read_into(cpu, &mut out[at..at + len]))
    }

    pub fn write(&self, mem: &mut Memory, va: u64, data: &[u8]) -> Result<(), Fault> {
        self.pieces(va, data.len() as u64, |cpu, at, len| mem.write(cpu, &data[at..at + len]))
    }

    fn free_spot(&self, size: u64, align: u64, low: u64) -> Option<u64> {
        let mut at = low.next_multiple_of(align);
        let taken = |from: u64, to: u64| {
            let map = self.maps.range(..to).next_back().map(|(s, m)| s + m.0);
            let area = self.reserved.range(..to).next_back().map(|(s, len)| s + len);
            map.into_iter().chain(area).filter(|end| *end > from).max()
        };
        while at + size <= SPACE_END {
            match taken(at, at + size) {
                Some(end) => at = end.next_multiple_of(align),
                None => return Some(at),
            }
        }
        None
    }

    fn unmap(&mut self, from: u64, size: u64) {
        let hit: Vec<u64> = self.maps.range(from..from + size).map(|(s, _)| *s).collect();
        for start in hit {
            self.maps.remove(&start);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Device {
    Map,
    Control,
    GpuControl,
    AddressSpace,
    Channel(usize),
    Video(video::Engine),
}

pub struct Gpu {
    devices: Vec<Option<Device>>,
    pub space: Space,
    channels: Vec<Channel>,
    syncpoints: [u32; SYNCPOINTS],
    renderer: Renderer,
    video: video::Video,
    started: Instant,
    /// Zolang de chip bezig is staat zijn klok stil: hoe lang al, en sinds wanneer nu. Zo lijkt hij
    /// oneindig snel; anders gaat een spel dat meet hoe lang hij bezig is in minder beeldpunten tekenen.
    stopped: Duration,
    stopped_at: Option<Instant>,
    /// Opdrachten die nog niet af zijn, op volgorde: (kanaal, ophogen van het wachtpunt, tijd).
    queue: VecDeque<(usize, u32, u64)>,
    /// Zoveel opdrachten zijn er aangenomen en afgemaakt.
    accepted: u64,
    done: u64,
    excused: bool,
    /// De thread die nu iets vraagt gaf een opdracht met dit nummer, en moet daarop wachten.
    ticket: Option<u64>,
    /// Wat er gevraagd is en nog niet kan.
    pub gaps: BTreeSet<String>,
}

impl Default for Gpu {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            space: Space::default(),
            channels: Vec::new(),
            syncpoints: [0; SYNCPOINTS],
            renderer: Renderer::default(),
            video: video::Video::default(),
            started: Instant::now(),
            stopped: Duration::ZERO,
            stopped_at: None,
            queue: VecDeque::new(),
            accepted: 0,
            done: 0,
            ticket: None,
            excused: false,
            gaps: BTreeSet::new(),
        }
    }
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}
fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from(u32_at(data, at)) | u64::from(u32_at(data, at + 4)) << 32
}
fn put(data: &mut [u8], at: usize, v: u32) {
    if let Some(to) = data.get_mut(at..at + 4) {
        to.copy_from_slice(&v.to_le_bytes());
    }
}
fn put64(data: &mut [u8], at: usize, v: u64) {
    put(data, at, v as u32);
    put(data, at + 4, (v >> 32) as u32);
}

/// Wat de chip over zichzelf vertelt (GM20B), vanaf `arch`.
const CHARACTERISTICS: [u32; 40] = [
    0x120, 0xB, 0xA1, 1, 0x4_0000, 0, 0, 0, 2, 0x20, 0x2_0000, 0x2_0000, 0x1B, 0x3_0000, 1, 0x503, 0x503, 0x80, 0x28, 0, 0x55, 0, 0x902D, 0xB197,
    0xB1C0, 0xB06F, 0xA140, 0xB0B5, 1, 0, 2, 1, 0, 1, 0x2_1D70, 0, 0x3032_6D67, 0x62, 0, 0,
];
const ZCULL: [u32; 10] = [0x20, 0x20, 0x400, 0x800, 0x20, 0x20, 0xC0, 0x20, 0x40, 0x10];

impl Gpu {
    pub fn open(&mut self, path: &str) -> Option<u32> {
        let device = match path {
            "/dev/nvmap" => Device::Map,
            "/dev/nvhost-ctrl" => Device::Control,
            "/dev/nvhost-ctrl-gpu" => Device::GpuControl,
            "/dev/nvhost-as-gpu" => Device::AddressSpace,
            "/dev/nvhost-gpu" => {
                // Wachtpunt 0 blijft ongebruikt: dat betekent "geen".
                self.channels.push(Channel::new(self.channels.len() as u32 + 8));
                Device::Channel(self.channels.len() - 1)
            }
            _ => Device::Video(video::Engine::new(path)?),
        };
        let at = self.devices.iter().position(Option::is_none).unwrap_or_else(|| {
            self.devices.push(None);
            self.devices.len() - 1
        });
        self.devices[at] = Some(device);
        Some(at as u32 + 1)
    }

    pub fn close(&mut self, fd: u32) {
        if let Some(slot) = self.devices.get_mut((fd as usize).wrapping_sub(1)) {
            *slot = None;
        }
    }

    /// Wie opdrachten geeft gaat pas verder als ze klaar zijn, dus elk sein staat meteen aan.
    pub fn event(&self) -> Event {
        Event::new(true)
    }

    fn missing(&mut self, what: String) {
        if self.gaps.len() < 200 {
            self.gaps.insert(what);
        }
    }

    /// `extra` is de losse invoer die sommige opdrachten meekrijgen.
    pub fn device(&self, fd: u32) -> String {
        let device = self.devices.get((fd as usize).wrapping_sub(1)).copied().flatten();
        device.map_or("onbekend".into(), |d| format!("{d:?}"))
    }

    pub fn ioctl(&mut self, mem: &mut Memory, maps: &mut Vec<Option<Map>>, fd: u32, request: u32, data: &mut [u8], extra: &[u8]) -> u32 {
        let Some(device) = self.devices.get((fd as usize).wrapping_sub(1)).copied().flatten() else { return BAD_PARAMETER };
        let request = request & 0xFFFF;
        // Intussen kan er op hetzelfde kanaal alweer iets liggen; dat moet wel eerst af.
        let excused = std::mem::take(&mut self.excused) && matches!(device, Device::Map | Device::AddressSpace);
        if !excused && self.must_wait(device, request, data) {
            self.finish(mem);
        }
        let status = match device {
            Device::Map => buffers(maps, request, data),
            Device::Control => self.control(request, data),
            Device::GpuControl => self.gpu_control(request, data),
            Device::AddressSpace => self.address_space(maps, request, data),
            Device::Channel(n) => self.channel(n, request, data, extra),
            Device::Video(engine) => self.video.ioctl(engine, &mut self.syncpoints, &mut self.gaps, maps, request, data),
        };
        status.unwrap_or_else(|| {
            self.missing(format!("videodriver {device:?}, opdracht {request:#06x}"));
            NOT_IMPLEMENTED
        })
    }

    /// Een andere thread kan iets vragen terwijl de chip nog bezig is. Geheugen weghalen en wachten
    /// op een punt dat nog komt kan pas als hij klaar is.
    fn must_wait(&self, device: Device, request: u32, data: &[u8]) -> bool {
        if self.queue.is_empty() {
            return false;
        }
        match (device, request) {
            // Op een vrije plek iets erbij zetten stoort de chip niet.
            (Device::AddressSpace, 0x4106) => u32_at(data, 0) & 1 != 0,
            (Device::Map, 0x0105) | (Device::AddressSpace, 0x4103 | 0x4105 | 0x4114) => true,
            (Device::Control, 0x16 | 0x19 | 0x1D) => {
                self.syncpoints.get(u32_at(data, 0) as usize).is_some_and(|now| u32_at(data, 4).wrapping_sub(*now) as i32 > 0)
            }
            (Device::Channel(n), 0x4808 | 0x481B) => self.queue.iter().any(|(busy, ..)| *busy == n),
            _ => false,
        }
    }

    /// Moet deze vraag wachten, dan tot welke opdracht af is. Zo staat alleen de vrager stil en niet alles.
    pub fn postpone(&self, fd: u32, request: u32, data: &[u8]) -> Option<u64> {
        let device = self.devices.get((fd as usize).wrapping_sub(1)).copied().flatten()?;
        (!self.excused && self.must_wait(device, request & 0xFFFF, data)).then_some(self.accepted)
    }

    /// De volgende vraag heeft al gewacht. Alleen wie zelf werk geeft moet nog op zijn eigen kanaal wachten.
    pub fn excuse(&mut self, waited: bool) {
        self.excused = waited;
    }

    fn control(&mut self, request: u32, data: &mut [u8]) -> Option<u32> {
        let point = self.syncpoints.get_mut(u32_at(data, 0) as usize);
        match request {
            0x14 => put(data, 4, *point?),
            0x15 => *point? += 1,
            // Wachten: alles is al klaar.
            0x16 | 0x19 => {}
            0x1D => {
                let now = point.map_or(0, |p| *p).max(u32_at(data, 4));
                put(data, 12, now);
            }
            0x1E | 0x1C | 0x1F | 0x20 | 0x21 => {}
            0x1B => return Some(NOT_IMPLEMENTED), // instellingen: bestaan niet op een gewone Switch
            _ => return None,
        }
        Some(OK)
    }

    fn gpu_control(&mut self, request: u32, data: &mut [u8]) -> Option<u32> {
        match request {
            0x4701 => put(data, 0, 0x1),
            0x4702 => ZCULL.iter().enumerate().for_each(|(i, v)| put(data, i * 4, *v)),
            0x4703 => {}
            0x4704 => data.fill(0),
            0x4705 => {
                put64(data, 0, CHARACTERISTICS.len() as u64 * 4);
                CHARACTERISTICS.iter().enumerate().for_each(|(i, v)| put(data, 16 + i * 4, *v));
            }
            0x4706 => put64(data, 16, 3),
            0x4714 => {
                put(data, 0, 7);
                put(data, 4, 1);
            }
            0x471C => {
                put64(data, 0, self.ticks());
                put64(data, 8, 0);
            }
            _ => return None,
        }
        Some(OK)
    }

    /// De klok van de videochip loopt op 614,4 MHz.
    fn ticks(&self) -> u64 {
        let now = self.stopped_at.unwrap_or_else(Instant::now);
        ((now - self.started).saturating_sub(self.stopped).as_nanos() * 384 / 625) as u64
    }

    fn address_space(&mut self, maps: &[Option<Map>], request: u32, data: &mut [u8]) -> Option<u32> {
        let space = &mut self.space;
        match request {
            0x4101 | 0x4109 => {}
            0x4102 => {
                let (pages, page, flags, at) = (u64::from(u32_at(data, 0)), u64::from(u32_at(data, 4)), u32_at(data, 8), u64_at(data, 16));
                let Some(size) = pages.checked_mul(page).filter(|s| *s > 0 && *s < SPACE_END) else { return Some(BAD_PARAMETER) };
                let low = if page >= BIG_PAGE { 1 << 32 } else { SPACE_START };
                let spot = if flags & 1 != 0 { Some(at) } else { space.free_spot(size, at.max(page).next_power_of_two(), low) };
                let Some(spot) = spot else { return Some(INSUFFICIENT_MEMORY) };
                space.reserved.insert(spot, size);
                put64(data, 16, spot);
            }
            0x4103 => {
                let (at, size) = (u64_at(data, 0), u64::from(u32_at(data, 8)) * u64::from(u32_at(data, 12)));
                space.reserved.remove(&at);
                space.unmap(at, size);
            }
            0x4105 => {
                space.maps.remove(&u64_at(data, 0));
            }
            0x4106 => {
                let flags = u32_at(data, 0);
                let (offset, size, at) = (u64_at(data, 16), u64_at(data, 24), u64_at(data, 32));
                if flags & 0x100 != 0 {
                    // Alleen het soort geheugen verandert; dat maakt voor ons niet uit.
                    return Some(OK);
                }
                let handle = u32_at(data, 8);
                let Some(map) = maps.get((handle as usize).wrapping_sub(1)).copied().flatten() else { return Some(BAD_PARAMETER) };
                let size = if size == 0 { u64::from(map.size).saturating_sub(offset) } else { size };
                if size == 0 || offset.checked_add(size).is_none_or(|end| end > u64::from(map.size).next_multiple_of(BIG_PAGE)) {
                    return Some(BAD_PARAMETER);
                }
                let spot = if flags & 1 != 0 {
                    space.unmap(at, size);
                    at
                } else {
                    match space.free_spot(size, BIG_PAGE.max(u64::from(map.align).next_power_of_two()), 1 << 32) {
                        Some(spot) => spot,
                        None => return Some(INSUFFICIENT_MEMORY),
                    }
                };
                space.maps.insert(spot, (size, map.addr + offset, handle));
                put64(data, 32, spot);
            }
            0x4108 => {
                put(data, 8, 48);
                for (i, (start, page, end)) in [(SPACE_START, 0x1000, 1 << 32), (1 << 32, BIG_PAGE, SPACE_END)].into_iter().enumerate() {
                    put64(data, 16 + i * 24, start);
                    put(data, 24 + i * 24, page as u32);
                    put(data, 28 + i * 24, 0);
                    put64(data, 32 + i * 24, (end - start) / page);
                }
            }
            0x4114 => {
                // Veel stukken tegelijk: soort, buffer, begin in de buffer, plaats en aantal, in pagina's van 64 KiB
                for entry in data.as_chunks::<20>().0 {
                    let word = |i: usize| u64::from(u32_at(entry, i * 4));
                    let (handle, offset, at, size) = (word(1) as u32, word(2) * BIG_PAGE, word(3) * BIG_PAGE, word(4) * BIG_PAGE);
                    space.unmap(at, size);
                    if let Some(map) = maps.get((handle as usize).wrapping_sub(1)).copied().flatten() {
                        space.maps.insert(at, (size, map.addr + offset, handle));
                    }
                }
            }
            _ => return None,
        }
        Some(OK)
    }

    fn channel(&mut self, n: usize, request: u32, data: &mut [u8], extra: &[u8]) -> Option<u32> {
        let point = self.channels[n].syncpoint;
        match request {
            0x4801 | 0x4803 | 0x480B | 0x480C | 0x480D | 0x4714 => {}
            0x4809 => put64(data, 8, 0),
            0x4816 | 0x4817 => data.fill(0),
            0x481A => {
                put(data, 12, point);
                put(data, 16, self.syncpoints[point as usize]);
            }
            0x4808 | 0x481B => {
                let (count, flags) = (u32_at(data, 8) as usize, u32_at(data, 12));
                let entries: VecDeque<u64> = if request == 0x4808 { &data[24..] } else { extra }.as_chunks().0.iter().take(count).map(|b| u64::from_le_bytes(*b)).collect();
                let add = if flags & 0x100 != 0 { u32_at(data, 20) } else { 0 };
                let add = add.wrapping_add(if flags & 2 != 0 { 2 } else { 0 });
                self.channels[n].submit(entries);
                let time = self.ticks();
                self.stopped_at.get_or_insert_with(Instant::now);
                self.queue.push_back((n, add, time));
                self.accepted += 1;
                self.ticket = Some(self.accepted);
                put(data, 16, point);
                put(data, 20, self.syncpoints[point as usize].wrapping_add(add));
            }
            _ => return None,
        }
        Some(OK)
    }

    /// Het nummer van de opdracht die net gegeven is; geeft het één keer.
    pub fn ticket(&mut self) -> Option<u64> {
        self.ticket.take()
    }
    pub fn is_busy(&self) -> bool {
        !self.queue.is_empty()
    }
    pub fn is_done(&self, ticket: u64) -> bool {
        self.done >= ticket
    }

    /// Werkt ongeveer zo lang aan de oudste opdracht, zodat geluid en andere threads ertussen kunnen.
    pub fn step(&mut self, mem: &mut Memory, slice: Duration) {
        self.advance(mem, Some(Instant::now() + slice));
    }

    /// Maakt alles af wat er nog ligt.
    fn finish(&mut self, mem: &mut Memory) {
        while !self.queue.is_empty() {
            self.advance(mem, None);
        }
    }

    fn advance(&mut self, mem: &mut Memory, until: Option<Instant>) {
        let Some((n, add, time)) = self.queue.front().copied() else { return };
        let began = Instant::now();
        let mut chip = channel::Chip { mem, space: &self.space, renderer: &mut self.renderer, gaps: &mut self.gaps, time };
        let ready = self.channels[n].step(&mut chip, until);
        self.renderer.work.busy(began.elapsed());
        if ready {
            let value = &mut self.syncpoints[self.channels[n].syncpoint as usize];
            *value = value.wrapping_add(add);
            self.queue.pop_front();
            self.done += 1;
            if let Some(since) = self.stopped_at.take_if(|_| self.queue.is_empty()) {
                self.stopped += since.elapsed();
            }
        }
    }

    /// Met `look` kijken we ook wat er in de tekendoelen staat. Dat kost even tijd.
    pub fn report(&mut self, mem: &mut Memory, look: bool, out: &mut String) {
        const SAMPLE: u64 = 1 << 20;
        let waited = self.renderer.waited();
        let converted = self.renderer.converted();
        let prepared = self.renderer.prepared();
        self.renderer.work.speed(waited, converted, prepared, out);
        self.video.report(out);
        let places = if look { self.renderer.work.places() } else { Vec::new() };
        let filled: Vec<_> = places
            .into_iter()
            .map(|(cpu, pixels)| {
                let len = (pixels * 4).clamp(1, SAMPLE);
                self.renderer.settle(mem, cpu, len);
                let raw = mem.bytes(cpu, len).ok()?;
                Some((raw.iter().filter(|b| **b != 0).count() * 100 / raw.len()) as u32)
            })
            .collect();
        self.renderer.work.report(&filled, out);
    }

    /// Het programma biedt een beeld aan: zet het werk ervoor aan het begin van de rij bij de videokaart.
    pub fn present(&mut self, mem: &mut Memory, addr: u64) {
        self.finish(mem);
        self.renderer.present(mem, addr);
    }

    /// Nooit laten stilvallen voor een nieuw tekenprogramma; zie `pipelines.rs`.
    pub fn hasty(&mut self) {
        self.renderer.work.hasty = true;
    }

    /// Of het beeld op dit adres klaar is om te tonen.
    pub fn finished(&self, addr: u64) -> bool {
        self.renderer.finished(addr)
    }

    /// Het beeld zoals de videokaart het tekende (breedte, hoogte, beeldpunten), als het daar vandaan komt.
    pub fn picture(&mut self, addr: u64) -> Option<(usize, usize, Vec<u8>)> {
        self.renderer.picture(addr)
    }
}

/// Wat er bij de variant met losse uitvoer in die tweede buffer hoort.
pub fn extra_output(request: u32, data: &[u8]) -> &[u8] {
    match request & 0xFFFF {
        0x4705 | 0x4108 => data.get(16..).unwrap_or(&[]),
        0x4706 => &[3, 0, 0, 0],
        _ => &[],
    }
}

/// `/dev/nvmap`: buffers aanmelden.
fn buffers(maps: &mut Vec<Option<Map>>, request: u32, data: &mut [u8]) -> Option<u32> {
    let index = |at: usize| (u32_at(data, at) as usize).wrapping_sub(1);
    let get = |at: usize| maps.get(index(at)).copied().flatten();
    match request {
        0x0101 => {
            // Aanmaken: grootte in, nummer uit
            let at = maps.iter().position(Option::is_none).unwrap_or(maps.len());
            if at == maps.len() {
                maps.push(None);
            }
            maps[at] = Some(Map { size: u32_at(data, 0), ..Map::default() });
            put(data, 4, at as u32 + 1);
        }
        0x0103 => match get(0) {
            Some(_) => put(data, 4, u32_at(data, 0)),
            None => return Some(BAD_PARAMETER),
        },
        0x0104 => match maps.get_mut(index(0)) {
            Some(Some(map)) => (map.addr, map.align, map.kind) = (u64_at(data, 24), u32_at(data, 12), data[16]),
            _ => return Some(BAD_PARAMETER),
        },
        0x0105 => match maps.get_mut(index(0)).and_then(Option::take) {
            Some(map) => {
                put64(data, 8, map.addr);
                put(data, 16, map.size);
                put(data, 20, 0);
            }
            None => return Some(BAD_PARAMETER),
        },
        0x0109 => {
            let Some(map) = get(0) else { return Some(BAD_PARAMETER) };
            let value = match u32_at(data, 4) {
                1 => map.size,
                2 => map.align,
                3 => map.addr as u32,
                4 => 0x4000_0000,
                5 => map.kind as u32,
                _ => return Some(BAD_PARAMETER),
            };
            put(data, 8, value);
        }
        0x010E => match get(4) {
            Some(_) => put(data, 0, u32_at(data, 4)),
            None => return Some(BAD_PARAMETER),
        },
        _ => return None,
    }
    Some(OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hoe lang het werk ook duurt, op de klok van de chip kost het niets.
    #[test]
    fn the_clock_stands_still_while_working() {
        let (mut gpu, mut mem) = (Gpu::default(), Memory::default());
        let fd = gpu.open("/dev/nvhost-gpu").unwrap();
        let before = gpu.ticks();
        assert_eq!(gpu.ioctl(&mut mem, &mut Vec::new(), fd, 0x4808, &mut [0; 24], &[]), OK);
        let begin = gpu.ticks();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(gpu.ticks(), begin);
        gpu.finish(&mut mem);
        // 50 ms zou ruim 30 miljoen tikken zijn.
        assert!(gpu.ticks() - before < 15_000_000);
        std::thread::sleep(Duration::from_millis(30));
        assert!(gpu.ticks() - before > 15_000_000);
    }

    /// Geheugen weghalen wacht op lopend werk, en na dat wachten niet nog eens.
    #[test]
    fn only_the_asker_waits() {
        let (mut gpu, mut mem) = (Gpu::default(), Memory::default());
        let (chip, space) = (gpu.open("/dev/nvhost-gpu").unwrap(), gpu.open("/dev/nvhost-as-gpu").unwrap());
        assert_eq!(gpu.postpone(space, 0x4105, &[0; 8]), None);
        assert_eq!(gpu.ioctl(&mut mem, &mut Vec::new(), chip, 0x4808, &mut [0; 24], &[]), OK);
        let ticket = gpu.postpone(space, 0x4105, &[0; 8]);
        assert!(ticket.is_some_and(|t| !gpu.is_done(t)));
        // Iets erbij zetten op een vrije plek hoeft niet te wachten.
        assert_eq!(gpu.postpone(space, 0x4106, &[0; 40]), None);
        gpu.excuse(true);
        assert_eq!(gpu.postpone(space, 0x4105, &[0; 8]), None);
        assert_eq!(gpu.ioctl(&mut mem, &mut Vec::new(), space, 0x4105, &mut [0; 8], &[]), OK);
        assert!(gpu.is_busy());
        gpu.finish(&mut mem);
        assert!(gpu.is_done(ticket.unwrap()));
    }

    #[test]
    fn addresses_follow_the_maps() {
        let mut space = Space::default();
        space.maps.insert(0x1_0000, (0x1_0000, 0x8000_0000, 1));
        space.maps.insert(0x2_0000, (0x1_0000, 0x9000_0000, 2));
        assert_eq!(space.find(0x1_0010), Some((0x8000_0010, 0xFFF0)));
        assert_eq!(space.find(0x3_0000), None);
        assert_eq!(space.free_spot(0x1_0000, 0x1_0000, 0x1_0000), Some(0x3_0000));
        space.reserved.insert(0x3_0000, 0x5_0000);
        assert_eq!(space.free_spot(0x1_0000, 0x1_0000, 0), Some(0));
        assert_eq!(space.free_spot(0x2_0000, 0x1_0000, 0), Some(0x8_0000));
        space.unmap(0x1_0000, 0x1_0000);
        assert_eq!(space.find(0x1_0010), None);
        assert!(space.find(0x2_0010).is_some());
    }
}
