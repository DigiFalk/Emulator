//! Onze eigen Switch-kern: processor, geheugen, systeemdiensten en beeld voor zelfgemaakte programma's.

pub mod cpu;
pub mod display;
pub mod fp;
pub mod audio;
mod fonts;
mod fs;
pub mod game;
pub mod gpu;
pub mod input;
mod ipc;
mod jit;
mod kernel;
pub mod mem;
pub mod nca;
mod services;
pub mod simd;
mod system;
mod online;
mod trace;

pub use display::Frame;
pub use game::Game;
pub use input::Pad;
pub use kernel::{Host, Machine};

use cpu::Stop;
use std::fmt;
use game::Start;
use nca::Source;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Of deze processor de vertaler aankan; zonder is de kern veel te traag om mee te spelen.
pub fn fast_cpu() -> bool {
    jit::supported()
}

const PAGE: u64 = mem::PAGE;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Nro,
    Nsp,
    Xci,
}

/// Herkent een bestand aan de inhoud, niet aan de naam.
pub fn identify(head: &[u8]) -> Option<Format> {
    let at = |off: usize, magic: &[u8]| head.get(off..off + 4) == Some(magic);
    match () {
        _ if at(0x10, b"NRO0") => Some(Format::Nro),
        _ if at(0, b"PFS0") => Some(Format::Nsp),
        _ if at(0x100, b"HEAD") => Some(Format::Xci),
        _ => None,
    }
}

#[derive(Debug, PartialEq)]
pub enum Error {
    BadFile(&'static str),
    Svc { number: u16, pc: u64 },
    Cpu { stop: Stop, pc: u64 },
    Break(u64),
    Display(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadFile(why) => write!(f, "Beschadigd bestand: {why}"),
            Error::Svc { number, pc } => write!(f, "Systeemaanroep {number:#04x} is nog niet gebouwd (adres {pc:#x})"),
            Error::Cpu { stop: Stop::Unknown(i), pc } => write!(f, "Instructie {i:#010x} is nog niet gebouwd (adres {pc:#x})"),
            Error::Cpu { stop: Stop::Memory(m), pc } => {
                write!(f, "Ongeldig geheugen bij {}: {:#x} (adres {pc:#x})", if m.write { "schrijven" } else { "lezen" }, m.addr)
            }
            Error::Cpu { stop, pc } => write!(f, "Het programma stopte: {stop:?} (adres {pc:#x})"),
            Error::Display(why) => f.write_str(why),
            Error::Break(reason) => write!(f, "Het programma meldde zelf een fout ({reason:#x})"),
        }
    }
}

impl Machine {
    /// Laadt een zelfgemaakt programma. `sd` is de map die als geheugenkaart dient.
    pub fn load_nro(file: &[u8], sd: PathBuf) -> Result<Self, Error> {
        if identify(file) != Some(Format::Nro) {
            return Err(Error::BadFile("geen NRO"));
        }
        let word = |off: usize| -> Result<u64, Error> {
            let b = file.get(off..off + 4).ok_or(Error::BadFile("te kort"))?;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u64)
        };
        let mut machine = Machine::new(Start::default(), sd, romfs(file, word(0x18)? as usize).map(|data| Arc::new(data) as Arc<dyn Source>));
        let bss = word(0x38)?;
        for (i, perm) in kernel::SEGMENTS.into_iter().enumerate() {
            let (offset, size) = (word(0x20 + i * 8)?, word(0x24 + i * 8)?);
            let data = file.get(offset as usize..(offset + size) as usize).ok_or(Error::BadFile("onderdeel valt buiten het bestand"))?;
            let total = (size + if i == 2 { bss } else { 0 }).next_multiple_of(PAGE);
            if offset % PAGE != 0 || total > 1 << 30 || !machine.load_segment(offset, data, total, perm) {
                return Err(Error::BadFile("ongeldige indeling"));
            }
        }
        Ok(machine)
    }

    /// Wat het systeem zelf aan spellen levert: gegevens uit de firmware van de gebruiker, op nummer,
    /// en een lettertype voor als dat er niet bij zit.
    pub fn set_system(&mut self, data: HashMap<u64, Arc<dyn Source>>, font: Vec<u8>) {
        self.system(data, font);
    }

    /// Zet een spel klaar. `saves` is de map voor opgeslagen voortgang van dit spel.
    pub fn load_game(game: Game, sd: PathBuf, saves: PathBuf) -> Result<Self, Error> {
        let mut machine = Machine::new(game.start, sd, game.romfs);
        machine.save_to(saves);
        let mut base = 0;
        for (name, module) in game.modules {
            let end = module[2].offset + module[2].size;
            machine.modules.push((name, kernel::CODE + base, kernel::CODE + base + end));
            for (segment, perm) in module.into_iter().zip(kernel::SEGMENTS) {
                if !machine.load_segment(base + segment.offset, &segment.data, segment.size, perm) {
                    return Err(Error::BadFile("het programma past niet in het geheugen"));
                }
            }
            base += end;
        }
        Ok(machine)
    }
}

/// Bestanden die achter het programma zijn geplakt.
fn romfs(file: &[u8], end: usize) -> Option<Vec<u8>> {
    let assets = file.get(end..).filter(|a| a.starts_with(b"ASET"))?;
    let long = |at: usize| Some(u64::from_le_bytes(assets.get(at..at + 8)?.try_into().ok()?) as usize);
    let (offset, size) = (long(0x28)?, long(0x30)?);
    assets.get(offset..offset.checked_add(size)?).filter(|d| !d.is_empty()).map(<[u8]>::to_vec)
}
