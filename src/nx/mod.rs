//! Onze eigen Switch-kern. Nu: processor, geheugen, NRO-lader en de eerste systeemaanroepen.

pub mod cpu;
pub mod fp;
pub mod mem;
pub mod simd;

use cpu::{Cpu, Stop};
use mem::Memory;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CODE: u64 = 0x8_0000_0000;
const HEAP: u64 = 0x10_0000_0000;
const STACK: u64 = 0x20_0000_0000;
const TLS: u64 = 0x30_0000_0000;
const STACK_SIZE: usize = 1 << 20;
const MAX_HEAP: u64 = 0x1_0000_0000;
const PAGE: usize = 0x1000;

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
            Error::Break(reason) => write!(f, "Het programma meldde zelf een fout ({reason:#x})"),
        }
    }
}

pub struct Machine {
    pub cpu: Cpu,
    pub mem: Memory,
    pub instructions: u64,
}

impl Machine {
    pub fn load_nro(file: &[u8]) -> Result<Self, Error> {
        if identify(file) != Some(Format::Nro) {
            return Err(Error::BadFile("geen NRO"));
        }
        let word = |off: usize| -> Result<usize, Error> {
            let b = file.get(off..off + 4).ok_or(Error::BadFile("te kort"))?;
            Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        };
        let mut mem = Memory::default();
        let mut previous_end = 0;
        let bss = word(0x38)?;
        for (header, last) in [(0x20, false), (0x28, false), (0x30, true)] {
            let (offset, size) = (word(header)?, word(header + 4)?);
            let mut data = offset
                .checked_add(size)
                .and_then(|end| file.get(offset..end))
                .ok_or(Error::BadFile("onderdeel valt buiten het bestand"))?
                .to_vec();
            if offset % PAGE != 0 || offset < previous_end || bss > 1 << 30 {
                return Err(Error::BadFile("ongeldige indeling"));
            }
            data.resize((size + if last { bss } else { 0 }).next_multiple_of(PAGE), 0);
            previous_end = offset + data.len();
            if !data.is_empty() {
                mem.map(CODE + offset as u64, data, last);
            }
        }
        mem.map(STACK, vec![0; STACK_SIZE], true);
        mem.map(TLS, vec![0; PAGE], true);
        let mut cpu = Cpu { pc: CODE, sp: STACK + STACK_SIZE as u64, tpidrro: TLS, ..Default::default() };
        cpu.x[1] = 0x8000; // handle van de hoofdthread
        Ok(Self { cpu, mem, instructions: 0 })
    }

    /// Draait tot het programma klaar is, `stop` waar wordt of er iets misgaat.
    pub fn run(&mut self, stop: &AtomicBool, mut output: impl FnMut(&[u8])) -> Result<(), Error> {
        while !stop.load(Ordering::Relaxed) {
            let (done, event) = self.cpu.run(&mut self.mem, 100_000);
            self.instructions += done;
            match event {
                None => {}
                Some(Stop::Svc(number)) => {
                    if self.svc(number, &mut output)? {
                        return Ok(());
                    }
                }
                Some(stop) => return Err(Error::Cpu { stop, pc: self.cpu.pc }),
            }
        }
        Ok(())
    }

    /// Geeft `true` als het programma wil stoppen.
    fn svc(&mut self, number: u16, output: &mut impl FnMut(&[u8])) -> Result<bool, Error> {
        const OK: u64 = 0;
        const INVALID_SIZE: u64 = 0xCA01;
        let pc = self.cpu.pc - 4;
        let x = &mut self.cpu.x;
        match number {
            0x01 => {
                // SetHeapSize
                let size = x[1];
                if !size.is_multiple_of(0x20_0000) || size > MAX_HEAP {
                    x[0] = INVALID_SIZE;
                } else {
                    (x[0], x[1]) = (OK, HEAP);
                    self.mem.resize(HEAP, size as usize);
                }
            }
            0x07 => return Ok(true), // ExitProcess
            0x0B => {
                // SleepThread; hoogstens 100 ms per keer, zodat stoppen blijft werken
                let ns = (x[0] as i64).max(0) as u64;
                std::thread::sleep(Duration::from_nanos(ns.min(100_000_000)));
                if ns > 100_000_000 {
                    x[0] = ns - 100_000_000;
                    self.cpu.pc = pc;
                }
            }
            0x10 => x[0] = 0, // GetCurrentProcessorNumber
            0x1E => self.cpu.x[0] = self.cpu.ticks(),
            0x26 => return Err(Error::Break(x[0])),
            0x27 => {
                // OutputDebugString
                let (addr, len) = (x[0], x[1] as usize);
                let text = self.mem.slice(addr, len).map_err(|f| Error::Cpu { stop: f.into(), pc })?;
                output(text);
                self.cpu.x[0] = OK;
            }
            _ => return Err(Error::Svc { number, pc }),
        }
        Ok(false)
    }
}
