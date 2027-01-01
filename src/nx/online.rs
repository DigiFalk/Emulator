//! Diensten voor internet en amiibo. Ze bestaan, zodat spellen gewoon starten, maar er is nooit
//! verbinding en er ligt nooit een amiibo. Er gaat dus ook nooit iets van de gebruiker het internet op.

use super::ipc::{Reply, Request};
use super::kernel::{Event, Os};
use super::mem::Memory;
use super::services::Service;

#[derive(Clone, Copy, Debug)]
pub enum Part {
    Sockets,
    /// Namen van servers opzoeken.
    Names,
    /// Vertaalt de naam van een Nintendo-server naar die van de juiste omgeving.
    Servers,
    Secure,
    SecureContext,
    SecureConnection,
    /// Leesplaat voor amiibo.
    TagReaders,
    TagReader,
    /// Nieuws dat Nintendo naar spellen stuurt.
    News,
    NewsService,
    NewsProgress,
    NewsStorage,
    NewsFile,
    NewsFolder,
}

type Answer = Result<Reply, u32>;

const BAD_MEMORY: u32 = 0xCC01;
const NO_READER: u32 = 115 | 64 << 9;
const NO_SECURE: u32 = 123 | 204 << 9;
const NO_NEWS: u32 = 122 | 2 << 9;

// Foutnummers van de netwerkdienst.
const NOT_FOUND: i32 = 2;
const AGAIN: i32 = 11;
const UNREACHABLE: i32 = 101;
const NOT_CONNECTED: i32 = 107;

pub fn open(name: &str) -> Option<Service> {
    Some(Service::Online(match name {
        "bsd:u" | "bsd:s" => Part::Sockets,
        "sfdnsres" => Part::Names,
        "nsd:u" | "nsd:a" => Part::Servers,
        "ssl" => Part::Secure,
        "nfp:user" | "nfc:user" | "nfc:mf:u" => Part::TagReaders,
        "bcat:u" | "bcat:a" | "bcat:m" | "bcat:s" => Part::News,
        _ => return None,
    }))
}

impl Part {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Sockets => "internet",
            Self::Names | Self::Servers => "servernamen",
            Self::Secure | Self::SecureContext | Self::SecureConnection => "ssl",
            Self::TagReaders | Self::TagReader => "amiibo",
            _ => "nieuws",
        }
    }

    pub fn call(&self, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
        let ok = || Ok(Reply::default());
        let sub = |part| Ok(Reply::service(Service::Online(part)));
        let write = |mem: &mut Memory, data: &[u8], reply| req.write_output(mem, 0, data).map_err(|_| BAD_MEMORY).map(|_| reply);
        Some(match (self, req.id) {
            (Self::Sockets, 0) => Ok(Reply::u64(0)), // aanmelden
            (Self::Sockets, 1) => ok(),
            (Self::Sockets, id @ 2..=27) => {
                let (value, error) = match id {
                    // Alle verbindingen delen één nummer: er is toch niets aan te onderscheiden.
                    2 | 3 | 27 => (3, 0),
                    4 | 7 => (-1, NOT_FOUND),
                    8 | 9 | 12 | 25 => (-1, AGAIN),
                    10 | 11 | 14 | 24 => (-1, UNREACHABLE),
                    15 => (-1, NOT_CONNECTED),
                    _ => (0, 0),
                };
                // Daarachter staat bij sommige opdrachten nog een lengte: nul.
                Ok(Reply::data(&[value, error, 0].map(i32::to_le_bytes).concat()))
            }

            (Self::Names, 0 | 9) => ok(),
            (Self::Names, 8) => Ok(Reply::u32(1)),
            (Self::Names, 2 | 3 | 10 | 11) => Ok(Reply::data(&[1i32, 0, 0].map(i32::to_le_bytes).concat())), // server onbekend
            (Self::Names, 6 | 7 | 12 | 13) => Ok(Reply::data(&[0i32, 8, 0].map(i32::to_le_bytes).concat())),

            (Self::Servers, 11) => write(mem, b"lp1\0\0\0\0\0", Reply::default()),
            (Self::Servers, 20 | 21) => match req.read_input(mem, 0) {
                Ok(name) => write(mem, &name, Reply::u32(0)),
                Err(_) => Err(BAD_MEMORY),
            },

            (Self::Secure, 0) => sub(Self::SecureContext),
            (Self::Secure, 1) => Ok(Reply::u32(0)),
            (Self::Secure, 5) => ok(),
            (Self::SecureContext, 0 | 6 | 7) => ok(),
            (Self::SecureContext, 1 | 3) => Ok(Reply::u32(0)),
            (Self::SecureContext, 2) => sub(Self::SecureConnection),
            (Self::SecureContext, 4 | 5 | 8) => Ok(Reply::u64(1)),
            (Self::SecureConnection, 0) => Ok(Reply::u32(u32::MAX)),
            (Self::SecureConnection, 1..=3 | 17 | 22 | 26) => ok(),
            (Self::SecureConnection, 4..=16 | 18..=21 | 23..=25) => Err(NO_SECURE),

            (Self::TagReaders, 0) => sub(Self::TagReader),
            // 400 en hoger: dezelfde opdrachten, maar van `nfc:user`.
            (Self::TagReader, 0 | 1 | 400 | 401) => ok(),
            (Self::TagReader, 2 | 404) => Ok(Reply::u32(0)), // geen enkele leesplaat
            (Self::TagReader, 19 | 402) => Ok(Reply::u32(1)),
            (Self::TagReader, 403) => Ok(Reply::data(&[0])),
            (Self::TagReader, 23 | 407) => Ok(Reply::handle(os.event(&Event::new(false)))),
            (Self::TagReader, 3..=24 | 405..=412 | 1000..=1300) => Err(NO_READER),

            (Self::News, 0) => sub(Self::NewsService),
            (Self::News, 1 | 2) => sub(Self::NewsStorage),
            (Self::NewsService, 10100 | 10101) => sub(Self::NewsProgress),
            (Self::NewsService, 10200 | 20100 | 20101 | 30100 | 30200 | 30201) => ok(),
            (Self::NewsProgress, 0) => Ok(Reply::handle(os.event(&Event::new(true)))),
            (Self::NewsProgress, 1) => {
                const DONE: u8 = 9;
                let mut state = [0; 0x200];
                state[0] = DONE;
                write(mem, &state, Reply::default())
            }
            (Self::NewsStorage, 0) => sub(Self::NewsFile),
            (Self::NewsStorage, 1) => sub(Self::NewsFolder),
            (Self::NewsStorage, 10) => Ok(Reply::u32(0)),
            (Self::NewsFile | Self::NewsFolder, 0) => Err(NO_NEWS),
            _ => return None,
        })
    }
}
