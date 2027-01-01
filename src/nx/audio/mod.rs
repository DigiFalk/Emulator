//! Geluid van Switch-programma's: los geluid (`audout`) en de mengtafel van het systeem (`audren`).

mod mixer;
mod tape;

use super::ipc::{Reply, Request};
use super::kernel::{Event, Os};
use super::mem::Memory;
use super::services::Service;
use mixer::{Renderer, Settings};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// We mengen alles op dit tempo, in stukjes van vijf duizendsten van een seconde.
pub const RATE: u32 = 48000;
pub const CHUNK: usize = 240;
pub const PERIOD: Duration = Duration::from_millis(5);
pub type Chunk = [[f32; 2]; CHUNK];

const BAD_MEMORY: u32 = 0xCC01;
const BAD_RATE: u32 = 0x299;
const BAD_CHANNELS: u32 = 0x1499;
const QUEUE_FULL: u32 = 0x1099;
const BAD_UPDATE: u32 = 0x5299;
/// Zoveel stukken geluid mogen er tegelijk klaarstaan.
const MAX_QUEUE: usize = 32;
const SPEAKER: &[u8] = b"AudioBuiltInSpeakerOutput";

#[derive(Clone)]
pub enum Part {
    Outputs,
    Output(Arc<Mutex<Output>>),
    Inputs,
    Renderers,
    Renderer(Arc<Mutex<Renderer>>),
    Device,
}

/// Alles wat op dit moment geluid kan maken.
#[derive(Default)]
pub struct Audio {
    outputs: Vec<Weak<Mutex<Output>>>,
    renderers: Vec<Weak<Mutex<Renderer>>>,
    tape: tape::Tape,
}

impl Audio {
    /// Mengt het volgende stukje. Leeg als geen enkel programma het geluid open heeft.
    pub fn next(&mut self, mem: &mut Memory) -> Option<Chunk> {
        self.outputs.retain(|o| o.strong_count() > 0);
        self.renderers.retain(|r| r.strong_count() > 0);
        if self.outputs.is_empty() && self.renderers.is_empty() {
            return None;
        }
        let mut out = [[0.0; 2]; CHUNK];
        for output in self.outputs.iter().filter_map(Weak::upgrade) {
            output.lock().unwrap().mix(mem, &mut out);
        }
        for renderer in self.renderers.iter().filter_map(Weak::upgrade) {
            renderer.lock().unwrap().mix(mem, &mut out);
        }
        let out = out.map(|s| s.map(|v| v.clamp(-1.0, 1.0)));
        let renderers = &self.renderers;
        self.tape.add(&out, || renderers.iter().filter_map(Weak::upgrade).map(|r| r.lock().unwrap().describe()).collect());
        Some(out)
    }

    /// Hoe vaak het spel sinds de vorige keer te laat was met het vervolg van een geluid.
    pub fn late(&mut self) -> u32 {
        self.renderers.iter().filter_map(Weak::upgrade).map(|r| std::mem::take(&mut r.lock().unwrap().late)).sum()
    }

    pub fn active(&self) -> bool {
        !self.outputs.is_empty() || !self.renderers.is_empty()
    }
}

struct Piece {
    tag: u64,
    addr: u64,
    size: u64,
}

/// Geluid dat het programma zelf al gemengd heeft.
pub struct Output {
    playing: bool,
    channels: usize,
    volume: f32,
    queue: VecDeque<Piece>,
    /// Hoeveel bytes van het eerste stuk al gespeeld zijn.
    at: u64,
    done: VecDeque<u64>,
    /// Seint dat er een stuk klaar is.
    event: Event,
    played: u64,
}

impl Output {
    fn new(channels: usize) -> Self {
        Self { playing: false, channels, volume: 1.0, queue: VecDeque::new(), at: 0, done: VecDeque::new(), event: Event::new(false), played: 0 }
    }

    fn mix(&mut self, mem: &mut Memory, out: &mut Chunk) {
        if !self.playing {
            return;
        }
        let frame = self.channels * 2;
        let mut filled = 0;
        while filled < CHUNK {
            let Some(piece) = self.queue.front() else { break };
            let count = ((piece.size - self.at) as usize / frame).min(CHUNK - filled);
            let mut raw = [0; CHUNK * 12];
            let raw = &mut raw[..count * frame];
            // Onleesbaar geheugen klinkt als stilte.
            let _ = mem.read_into(piece.addr + self.at, raw);
            for (to, from) in out[filled..].iter_mut().zip(raw.chunks_exact(frame)) {
                let side = |n: usize| i16::from_le_bytes([from[n * 2], from[n * 2 + 1]]) as f32 / 32768.0 * self.volume;
                let sample = if self.channels == 6 { downmix([0, 1, 2, 3, 4, 5].map(side), DOWNMIX) } else { [side(0), side(1)] };
                (0..2).for_each(|i| to[i] += sample[i]);
            }
            filled += count;
            self.at += (count * frame) as u64;
            self.played += count as u64;
            if piece.size - self.at < frame as u64 {
                self.release();
            }
        }
    }

    fn release(&mut self) {
        if let Some(piece) = self.queue.pop_front() {
            self.done.push_back(piece.tag);
            self.event.set(true);
        }
        self.at = 0;
    }

    fn call(&mut self, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
        Some(match req.id {
            0 => Ok(Reply::u32(!self.playing as u32)),
            1 => {
                self.playing = true;
                ok()
            }
            2 => {
                self.playing = false;
                while !self.queue.is_empty() {
                    self.release();
                }
                ok()
            }
            3 | 7 => {
                if self.queue.len() >= MAX_QUEUE {
                    return Some(Err(QUEUE_FULL));
                }
                let Ok(raw) = req.read_input(mem, 0) else { return Some(Err(BAD_MEMORY)) };
                let word = |at: usize| raw.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().expect("acht bytes")));
                self.queue.push_back(Piece { tag: req.u64(0), addr: word(8), size: word(0x18) });
                ok()
            }
            4 => Ok(Reply::handle(os.event(&self.event))),
            5 | 8 => {
                let count = self.done.len().min(req.output(0).1 as usize / 8);
                let tags: Vec<u8> = self.done.drain(..count).flat_map(u64::to_le_bytes).collect();
                req.write_output(mem, 0, &tags).map_err(|_| BAD_MEMORY).map(|_| Reply::u32(count as u32))
            }
            6 => Ok(Reply::data(&[self.queue.iter().any(|p| p.tag == req.u64(0)) as u8])),
            9 => Ok(Reply::u32(self.queue.len() as u32)),
            10 => Ok(Reply::u64(self.played)),
            11 => {
                let any = !self.queue.is_empty();
                while !self.queue.is_empty() {
                    self.release();
                }
                Ok(Reply::data(&[any as u8]))
            }
            12 => {
                self.volume = level(f32::from_bits(req.u32(0)));
                ok()
            }
            13 => Ok(Reply::u32(self.volume.to_bits())),
            _ => return None,
        })
    }
}

/// Een bruikbare sterkte, ook als het programma onzin stuurt.
fn level(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-128.0, 128.0) } else { 0.0 }
}

const DOWNMIX: [f32; 4] = [1.0, 0.707, 0.251, 0.707];

/// Van zes luidsprekers (voor, midden, bas, achter) naar twee.
fn downmix(s: [f32; 6], by: [f32; 4]) -> [f32; 2] {
    let shared = s[2] * by[1] + s[3] * by[2];
    [0, 1].map(|i| s[i] * by[0] + shared + s[4 + i] * by[3])
}

type Answer = Result<Reply, u32>;

fn ok() -> Answer {
    Ok(Reply::default())
}

fn sub(part: Part) -> Answer {
    Ok(Reply::service(Service::Audio(part)))
}

pub fn open(name: &str) -> Option<Service> {
    Some(Service::Audio(match name {
        "audout:u" => Part::Outputs,
        "audin:u" => Part::Inputs,
        "audren:u" => Part::Renderers,
        _ => return None,
    }))
}

fn names(mem: &mut Memory, req: &Request, list: &[&[u8]]) -> Answer {
    let mut out = Vec::new();
    for name in list.iter().take(req.output(0).1 as usize / 0x100) {
        out.extend_from_slice(name);
        out.resize(out.len().next_multiple_of(0x100), 0);
    }
    let count = out.len() as u32 / 0x100;
    req.write_output(mem, 0, &out).map_err(|_| BAD_MEMORY).map(|_| Reply::u32(count))
}

impl Part {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Outputs | Self::Output(_) => "audout",
            Self::Inputs => "audin",
            Self::Renderers | Self::Renderer(_) | Self::Device => "audren",
        }
    }

    pub fn detail(&self) -> &'static str {
        match self {
            Self::Output(_) => " (uitgang)",
            Self::Renderer(_) => " (mengtafel)",
            Self::Device => " (apparaat)",
            _ => "",
        }
    }

    pub fn call(&self, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
        Some(match (self, req.id) {
            (Self::Outputs, 0 | 2) => names(mem, req, &[b"DeviceOut"]),
            (Self::Outputs, 1 | 3) => {
                let (rate, channels) = (req.u32(0), req.u32(4) as u16);
                if rate != 0 && rate != RATE {
                    return Some(Err(BAD_RATE));
                }
                let channels = match channels {
                    0..=2 => 2,
                    6 => 6,
                    _ => return Some(Err(BAD_CHANNELS)),
                };
                if req.write_output(mem, 0, b"DeviceOut\0").is_err() {
                    return Some(Err(BAD_MEMORY));
                }
                let output = Arc::new(Mutex::new(Output::new(channels)));
                os.audio.outputs.push(Arc::downgrade(&output));
                const PCM16: u32 = 2;
                const STOPPED: u32 = 1;
                let data = [RATE, channels as u32, PCM16, STOPPED].map(u32::to_le_bytes).concat();
                Ok(Reply { data, ..Reply::service(Service::Audio(Self::Output(output))) })
            }
            (Self::Output(output), _) => return output.lock().unwrap().call(os, mem, req),
            // Er is geen microfoon.
            (Self::Inputs, 0 | 2 | 4) => Ok(Reply::u32(0)),

            (Self::Renderers, 0) => {
                let settings = Settings::new(&req.data);
                let Some(settings) = settings else { return Some(Err(BAD_UPDATE)) };
                let renderer = Arc::new(Mutex::new(Renderer::new(settings)));
                os.audio.renderers.push(Arc::downgrade(&renderer));
                sub(Self::Renderer(renderer))
            }
            (Self::Renderers, 1) => match Settings::new(&req.data) {
                Some(settings) => Ok(Reply::u64(settings.work_size())),
                None => Err(BAD_UPDATE),
            },
            (Self::Renderers, 2 | 4) => sub(Self::Device),
            (Self::Renderer(renderer), id) => {
                let mut renderer = renderer.lock().unwrap();
                match id {
                    0 => Ok(Reply::u32(renderer.settings.rate)),
                    1 => Ok(Reply::u32(renderer.settings.samples)),
                    2 => Ok(Reply::u32(renderer.settings.buffers as u32)),
                    3 => Ok(Reply::u32(!renderer.playing as u32)),
                    4 | 10 => {
                        let Ok(input) = req.read_input(mem, 0) else { return Some(Err(BAD_MEMORY)) };
                        let Some(output) = renderer.update(&input) else {
                            os.missing("geluid: onbekende indeling van de mengtafel".into());
                            return Some(Err(BAD_UPDATE));
                        };
                        std::mem::take(&mut renderer.gaps).into_iter().for_each(|gap| os.missing(format!("geluid: {gap}")));
                        req.write_output(mem, 0, &output).map_err(|_| BAD_MEMORY).map(|_| Reply::default())
                    }
                    5 | 6 => {
                        renderer.playing = id == 5;
                        ok()
                    }
                    7 => Ok(Reply::handle(os.event(&renderer.event))),
                    8 => ok(),
                    9 => Ok(Reply::u32(100)),
                    _ => return None,
                }
            }

            (Self::Device, 0 | 6 | 14) => names(mem, req, &[b"AudioStereoJackOutput", SPEAKER, b"AudioTvOutput"]),
            (Self::Device, 1 | 7) => ok(),
            (Self::Device, 2 | 8) => Ok(Reply::u32(1f32.to_bits())),
            (Self::Device, 3 | 10 | 13) => {
                let mut name = [0; 0x100];
                name[..SPEAKER.len()].copy_from_slice(SPEAKER);
                req.write_output(mem, 0, &name).map_err(|_| BAD_MEMORY).map(|_| Reply::default())
            }
            (Self::Device, 4 | 11 | 12) => Ok(Reply::handle(os.event(&Event::new(false)))),
            (Self::Device, 5) => Ok(Reply::u32(2)),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::mem::{Kind, R, W};
    use super::*;

    #[test]
    fn plays_queued_pieces_in_order() {
        let mut mem = Memory::default();
        assert!(mem.map(0x10_0000, 0x2000, Kind::Heap, R | W));
        for i in 0..300u64 {
            let value = [(i as i16 * 64).to_le_bytes(), (-(i as i16) * 64).to_le_bytes()].concat();
            mem.write(0x10_0000 + i * 4, &value).unwrap();
        }
        let output = Arc::new(Mutex::new(Output::new(2)));
        let mut audio = Audio { outputs: vec![Arc::downgrade(&output)], renderers: Vec::new(), ..Audio::default() };
        {
            let mut o = output.lock().unwrap();
            o.queue.extend([Piece { tag: 7, addr: 0x10_0000, size: 400 }, Piece { tag: 8, addr: 0x10_0000 + 400, size: 800 }, Piece { tag: 9, addr: 0xBAD_0000, size: 3 }]);
        }
        assert_eq!(audio.next(&mut mem), Some([[0.0; 2]; CHUNK]), "nog niet gestart");
        output.lock().unwrap().playing = true;
        let mut all = audio.next(&mut mem).unwrap().to_vec();
        assert_eq!(output.lock().unwrap().done, [7]);
        all.extend(audio.next(&mut mem).unwrap());
        for (i, s) in all.iter().enumerate() {
            let want = if i < 300 { i as f32 * 64.0 / 32768.0 } else { 0.0 };
            assert_eq!(*s, [want, -want], "{i}");
        }
        let o = output.lock().unwrap();
        assert!(o.done == [7, 8, 9] && o.event.is_set() && o.played == 300);
        drop(o);
        drop(output);
        assert_eq!(audio.next(&mut mem), None, "gesloten");
    }
}
