//! De systeemdiensten die programma's via berichten aanspreken.

use super::audio;
use super::display::{HEIGHT, WIDTH};
use super::gpu;
use super::fonts;
use super::fs;
use super::ipc::{Reply, Request};
use super::kernel::{Event, Object, Os};
use super::mem::Memory;
use super::nca::Source;
use super::online;
use super::system;
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Applet {
    Root,
    Proxy,
    Common,
    SelfControl,
    Window,
    Audio,
    Display,
    Functions,
    LibraryCreator,
    Other,
}

#[derive(Clone)]
pub enum Service {
    Sm,
    Settings,
    SystemSettings,
    Apm,
    ApmSession,
    Applet(Applet),
    Time,
    Clock,
    SteadyClock,
    TimeZone,
    Hid,
    HidResource,
    Vibration,
    Vi,
    ViDisplay,
    ViSystem,
    Binder,
    Nv,
    FsProxy,
    /// Map op dit apparaat die het programma als schijf ziet.
    FileSystem(Arc<PathBuf>),
    File(Arc<Mutex<File>>, u32),
    Directory(Arc<Mutex<Vec<Vec<u8>>>>),
    Storage(Arc<dyn Source>),
    Fatal,
    System(system::Part),
    Audio(audio::Part),
    Fonts,
    Online(online::Part),
}

const LANGUAGE: u64 = u64::from_le_bytes(*b"en-US\0\0\0");
/// De systeemversie waar we ons als voordoen: bepaalt welke opdrachten programma's gebruiken.
const VERSION: [u8; 3] = [17, 0, 0];
const NOT_REGISTERED: u32 = 0xE15;
const UNKNOWN_COMMAND: u32 = 0x1_BA0A;
const BAD_MEMORY: u32 = 0xCC01;
const NO_MESSAGE: u32 = 0x680;
/// Talen in de volgorde van het systeem.
const LANGUAGES: [&str; 18] = [
    "ja", "en-US", "fr", "de", "it", "es", "zh-CN", "ko", "nl", "pt", "ru", "zh-TW", "en-GB", "fr-CA", "es-419", "zh-Hans", "zh-Hant", "pt-BR",
];
const DISPLAY_ID: u64 = 1;
const LAYER_ID: u64 = 1;
const BINDER_ID: u32 = 1;
/// Tot deze lengte sturen programma's kleine buffers als "pointer" mee.
pub const POINTER_BUFFER: u16 = 0x1000;

type Answer = Result<Reply, u32>;

fn open(name: &str) -> Option<Service> {
    Some(match name {
        "set" => Service::Settings,
        "set:sys" => Service::SystemSettings,
        "apm" | "apm:p" => Service::Apm,
        "appletOE" | "appletAE" => Service::Applet(Applet::Root),
        "time:u" | "time:a" | "time:s" | "time:r" | "time:su" => Service::Time,
        "hid" => Service::Hid,
        "vi:u" | "vi:s" | "vi:m" => Service::Vi,
        "nvdrv" | "nvdrv:a" | "nvdrv:s" | "nvdrv:t" => Service::Nv,
        "fsp-srv" => Service::FsProxy,
        "fatal:u" => Service::Fatal,
        _ => return system::open(name).or_else(|| audio::open(name)).or_else(|| fonts::open(name)).or_else(|| online::open(name)),
    })
}

/// Een taalcode zoals het systeem hem opslaat: acht tekens in een getal.
fn language(code: &str) -> u64 {
    let mut raw = [0; 8];
    raw[..code.len()].copy_from_slice(code.as_bytes());
    u64::from_le_bytes(raw)
}

fn ok() -> Answer {
    Ok(Reply::default())
}

fn sub(service: Service) -> Answer {
    Ok(Reply::service(service))
}

impl Service {
    fn name(&self) -> &'static str {
        match self {
            Self::Sm => "sm",
            Self::Settings => "set",
            Self::SystemSettings => "set:sys",
            Self::Apm | Self::ApmSession => "apm",
            Self::Applet(_) => "applet",
            Self::Time | Self::Clock | Self::SteadyClock | Self::TimeZone => "time",
            Self::Hid | Self::HidResource | Self::Vibration => "hid",
            Self::Vi | Self::ViDisplay | Self::ViSystem => "vi",
            Self::Binder => "binder",
            Self::Nv => "nvdrv",
            Self::FsProxy | Self::FileSystem(_) | Self::File(..) | Self::Directory(_) | Self::Storage(_) => "fs",
            Self::Fatal => "fatal",
            Self::System(_) => "systeem",
            Self::Audio(part) => part.name(),
            Self::Fonts => "pl",
            Self::Online(part) => part.name(),
        }
    }

    /// Naam met het onderdeel erbij, voor het verslag.
    pub fn label(&self) -> String {
        let part = match self {
            Self::Applet(kind) => format!(" ({kind:?})"),
            // Alleen de naam, niet de gegevens erin.
            Self::System(part) => format!(" ({})", format!("{part:?}").split('(').next().unwrap_or_default()),
            Self::ApmSession | Self::Clock | Self::SteadyClock | Self::TimeZone | Self::HidResource | Self::Vibration | Self::ViDisplay | Self::ViSystem => {
                let part = match self {
                    Self::ApmSession => "sessie",
                    Self::Clock => "klok",
                    Self::SteadyClock => "vaste klok",
                    Self::TimeZone => "tijdzone",
                    Self::HidResource => "geheugen",
                    Self::Vibration => "trillen",
                    Self::ViDisplay => "scherm",
                    _ => "systeem",
                };
                format!(" ({part})")
            }
            Self::FileSystem(_) => " (schijf)".into(),
            Self::File(..) => " (bestand)".into(),
            Self::Directory(_) => " (map)".into(),
            Self::Storage(_) => " (gegevens)".into(),
            Self::Audio(part) => part.detail().into(),
            Self::Online(part) => format!(" ({part:?})"),
            _ => String::new(),
        };
        format!("{}{part}", self.name())
    }

    pub fn call(&self, os: &mut Os, mem: &mut Memory, req: &Request) -> Answer {
        let known = match self {
            Self::Sm => sm(os, req),
            Self::Settings => match req.id {
                0 => Some(Ok(Reply::u64(LANGUAGE))),
                1 | 5 => {
                    let list: Vec<u8> = LANGUAGES.iter().flat_map(|l| language(l).to_le_bytes()).collect();
                    let count = (req.output(0).1 as usize / 8).min(LANGUAGES.len());
                    Some(req.write_output(mem, 0, &list).map_err(|_| BAD_MEMORY).map(|_| Reply::u32(count as u32)))
                }
                2 => Some(LANGUAGES.get(req.u32(0) as usize).map(|l| Reply::u64(language(l))).ok_or(0x1_4669)),
                3 | 6 => Some(Ok(Reply::u32(LANGUAGES.len() as u32))),
                4 => Some(Ok(Reply::u32(2))), // regio Europa
                8 => Some(Ok(Reply::data(&[0]))), // geen winkeldemo
                _ => None,
            },
            Self::SystemSettings => system_settings(mem, req),
            Self::Apm => match req.id {
                0 => Some(sub(Service::ApmSession)),
                1 => Some(Ok(Reply::u32(0))),
                _ => None,
            },
            Self::ApmSession => match req.id {
                0 => Some(ok()),
                1 => Some(Ok(Reply::u32(0x0002_0004))),
                _ => None,
            },
            Self::Applet(kind) => applet(*kind, os, req),
            Self::Time | Self::Clock | Self::SteadyClock | Self::TimeZone => time(self, os, mem, req),
            Self::Hid | Self::HidResource | Self::Vibration => hid(self, os, req),
            Self::Vi | Self::ViDisplay | Self::ViSystem => vi(self, os, mem, req),
            Self::Binder => binder(os, mem, req),
            Self::Nv => nv(os, mem, req),
            Self::FsProxy => fs_proxy(os, req),
            Self::FileSystem(root) => Some(fs::file_system(root, os, mem, req)),
            Self::File(file, mode) => Some(fs::file(file, *mode, os, mem, req)),
            Self::Directory(entries) => Some(fs::directory(entries, mem, req)),
            Self::Storage(data) => Some(fs::storage(data, &mut os.reader, mem, req)),
            Self::System(part) => system::call(part, os, mem, req),
            Self::Audio(part) => part.call(os, mem, req),
            Self::Fonts => fonts::call(os, mem, req),
            Self::Online(part) => part.call(os, mem, req),
            Self::Fatal => {
                os.fatal = Some(req.u32(0));
                Some(ok())
            }
        };
        known.unwrap_or_else(|| {
            os.missing(format!("dienst {}, opdracht {}", self.label(), req.id));
            Err(UNKNOWN_COMMAND)
        })
    }
}

fn sm(os: &mut Os, req: &Request) -> Option<Answer> {
    Some(match req.id {
        0 => ok(),
        1 => {
            let raw = req.u64(0).to_le_bytes();
            let name = String::from_utf8_lossy(&raw);
            let name = name.trim_end_matches('\0');
            match open(name) {
                Some(service) => sub(service),
                None => {
                    os.missing(format!("dienst {name}"));
                    Err(NOT_REGISTERED)
                }
            }
        }
        _ => return None,
    })
}

fn system_settings(mem: &mut Memory, req: &Request) -> Option<Answer> {
    Some(match req.id {
        3 | 4 => {
            let mut out = [0; 0x100];
            out[..3].copy_from_slice(&VERSION);
            out[8..10].copy_from_slice(b"NX");
            let text = VERSION.map(|v| v.to_string()).join(".");
            out[0x68..0x68 + text.len()].copy_from_slice(text.as_bytes());
            out[0x80..0x80 + text.len()].copy_from_slice(text.as_bytes());
            req.write_output(mem, 0, &out).map_err(|_| BAD_MEMORY).map(|_| Reply::default())
        }
        23 => Ok(Reply::u32(0)), // licht thema
        _ => return None,
    })
}

fn applet(kind: Applet, os: &mut Os, req: &Request) -> Option<Answer> {
    use Applet::*;
    let to = |kind| sub(Service::Applet(kind));
    Some(match (kind, req.id) {
        (Root, 0 | 100 | 200 | 201 | 300 | 350) => to(Proxy),
        (Proxy, 0) => to(Common),
        (Proxy, 1) => to(SelfControl),
        (Proxy, 2) => to(Window),
        (Proxy, 3) => to(Audio),
        (Proxy, 4) => to(Display),
        (Proxy, 11) => to(LibraryCreator),
        (Proxy, 20) => to(Functions),
        (Proxy, 10 | 21 | 22 | 23 | 1000) => to(Other),

        (Common, 0) => Ok(Reply::handle(os.event(&os.messages.clone()))),
        (Common, 1) => match os.next_message() {
            Some(message) => Ok(Reply::u32(message)),
            None => Err(NO_MESSAGE),
        },
        // In de hand of aan de tv, en de snelheid die daarbij hoort.
        (Common, 5) => Ok(Reply::data(&[u8::from(os.docked)])),
        (Common, 6) => Ok(Reply::u32(u32::from(os.docked))),
        (Common, 8 | 50 | 55) => Ok(Reply::data(&[0])),
        (Common, 9) => Ok(Reply::data(&[1])), // in beeld
        (Common, 60) => {
            let size = if os.docked { [1920, 1080] } else { [WIDTH, HEIGHT] };
            Ok(Reply::data(&size.map(u32::to_le_bytes).concat()))
        }
        (Common, 61) => Ok(Reply::handle(os.event(&Event::new(false)))),
        (Common, 10 | 12 | 51 | 53 | 54 | 66) => ok(),

        (SelfControl, 0) => {
            os.exit = true;
            ok()
        }
        (SelfControl, 9) => Ok(Reply::handle(os.event(&Event::new(true)))),
        (SelfControl, 40) => Ok(Reply::u64(LAYER_ID)),
        (SelfControl, 90) => Ok(Reply::u64(0)),
        (SelfControl, 91) => Ok(Reply::handle(os.event(&Event::new(false)))),
        (SelfControl, 1..=4 | 10..=19 | 50 | 51 | 60..=65 | 67 | 68 | 70 | 72 | 80 | 100) => ok(),

        (Window, 1) => Ok(Reply::u64(super::kernel::PROCESS_ID)),
        (Window, 10..=12) => ok(),
        (Audio, 0..=4) => ok(),
        (Functions, 1) => {
            const CHOSEN_USER: u32 = 2;
            if req.u32(0) == CHOSEN_USER && std::mem::take(&mut os.user_waiting) {
                sub(system::chosen_user())
            } else {
                Err(system::NOTHING)
            }
        }
        (Functions, 26) => Ok(Reply::data(&[64u64 << 20, 64 << 20].map(u64::to_le_bytes).concat())),
        (Functions, 123) => Ok(Reply::data(&(-1i32).to_le_bytes())),
        (Functions, 140 | 150 | 160) => Ok(Reply::handle(os.event(&Event::new(false)))),
        (Functions, 141 | 151) => Err(system::NOTHING),
        (Functions, 20) => Ok(Reply::u64(0)),
        (Functions, 21) => Ok(Reply::u64(LANGUAGE)),
        (Functions, 22) => {
            os.calls.say(&format!("\nFoutcode die het spel doorgeeft: {:#x}\n", req.u32(0)));
            ok()
        }
        (Functions, 30..=33 | 60 | 65..=68 | 70 | 71 | 80 | 90 | 100..=102 | 120) => ok(),
        (Functions, 23) => Ok(Reply::data(b"1.0.0\0\0\0\0\0\0\0\0\0\0\0")),
        (Functions, 40) => Ok(Reply::data(&[1])),
        (Functions, 50) => Ok(Reply::data(&[1; 16])),
        (Functions, 130) => Ok(Reply::handle(os.event(&Event::new(false)))),
        _ => return None,
    })
}

fn time(service: &Service, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
    let now = Os::unix_time();
    let steady = os.steady_seconds();
    Some(match (service, req.id) {
        (Service::Time, 0 | 1 | 4) => sub(Service::Clock),
        (Service::Time, 2) => sub(Service::SteadyClock),
        (Service::Time, 3) => sub(Service::TimeZone),
        (Service::Time, 20) => {
            let frames = os.time_page.clone();
            Ok(Reply::handle(os.add(Object::Shared(frames))))
        }
        (Service::Time, 100) => Ok(Reply::data(&[1])),
        (Service::Clock, 0) => Ok(Reply::u64(now)),
        (Service::Clock, 2) => {
            let mut out = (now as i64 - steady as i64).to_le_bytes().to_vec();
            out.extend(steady.to_le_bytes());
            out.extend(super::kernel::CLOCK_SOURCE);
            Ok(Reply::data(&out))
        }
        (Service::SteadyClock, 0) => {
            let mut out = steady.to_le_bytes().to_vec();
            out.extend(super::kernel::CLOCK_SOURCE);
            Ok(Reply::data(&out))
        }
        (Service::SteadyClock, 200) => Ok(Reply::u64(0)),
        (Service::TimeZone, 0) => {
            let mut name = [0; 0x24];
            name[..3].copy_from_slice(b"UTC");
            Ok(Reply::data(&name))
        }
        (Service::TimeZone, 202) => {
            let date = req.u64(0).to_le_bytes();
            let seconds = days_since_1970(u16::from_le_bytes([date[0], date[1]]) as i64, date[2] as i64, date[3] as i64) * 86400
                + date[4] as i64 * 3600
                + date[5] as i64 * 60
                + date[6] as i64;
            return Some(req.write_output(mem, 0, &seconds.to_le_bytes()).map_err(|_| BAD_MEMORY).map(|_| Reply::u32(1)));
        }
        (Service::TimeZone, 100 | 101) => Ok(Reply::data(&calendar(req.u64(0) as i64))),
        _ => return None,
    })
}

/// Kalendertijd in UTC: datum, tijd, weekdag, dag van het jaar en de naam van de zone.
fn days_since_1970(year: i64, month: i64, day: i64) -> i64 {
    // Ook hier begint het jaar in maart.
    let year = year - (month <= 2) as i64;
    let yoe = year.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    year.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn calendar(unix: i64) -> Vec<u8> {
    let days = unix.div_euclid(86400);
    let secs = unix.rem_euclid(86400);
    // Rekent vanaf 1 maart van het jaar 0, zodat de schrikkeldag achteraan staat.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + (month <= 2) as i64;
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let before = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334][month as usize - 1];
    let yday = before + day - 1 + (leap && month > 2) as i64;
    let mut out = (year as u16).to_le_bytes().to_vec();
    out.extend([month as u8, day as u8, (secs / 3600) as u8, (secs / 60 % 60) as u8, (secs % 60) as u8, 0]);
    out.extend(((days + 4).rem_euclid(7) as u32).to_le_bytes());
    out.extend((yday as u32).to_le_bytes());
    out.extend(b"UTC\0\0\0\0\0");
    out.extend([0; 8]);
    out
}

fn hid(service: &Service, os: &mut Os, req: &Request) -> Option<Answer> {
    Some(match (service, req.id) {
        (Service::Hid, 0) => sub(Service::HidResource),
        (Service::HidResource, 0) => {
            let frames = os.input_pages.clone();
            Ok(Reply::handle(os.add(Object::Shared(frames))))
        }
        (Service::Hid, 100) => {
            os.styles = req.u32(0);
            ok()
        }
        (Service::Hid, 101) => Ok(Reply::u32(os.styles)),
        (Service::Hid, 106) => Ok(Reply::handle(os.event(&Event::new(true)))),
        (Service::Hid, 120) => {
            os.hold_type = req.u64(0);
            ok()
        }
        (Service::Hid, 121) => Ok(Reply::u64(os.hold_type)),
        (Service::Hid, 68 | 82 | 131 | 205) => Ok(Reply::data(&[0])),
        // Aanzetten van invoer die toch al altijd aanstaat.
        (Service::Hid, 1 | 11 | 21 | 31 | 32 | 40 | 41 | 91 | 102 | 103 | 104 | 107 | 109 | 122..=128 | 130 | 132 | 134 | 135) => ok(),
        // Bewegingssensoren: aanzetten mag, er komen alleen nog geen metingen.
        (Service::Hid, 60 | 61 | 66 | 67 | 69 | 70 | 72 | 74 | 79 | 81) => ok(),
        (Service::Hid, 129) => Ok(Reply::u64(0)),
        (Service::Hid, 200) => Ok(Reply::data(&[1, 0, 0, 0, 0, 0, 0, 0])),
        (Service::Hid, 201 | 204 | 206) => ok(),
        (Service::Hid, 202) => Ok(Reply::data(&[0; 16])),
        (Service::Hid, 203) => sub(Service::Vibration),
        (Service::Vibration, 0) => ok(),
        _ => return None,
    })
}

fn vi(service: &Service, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
    let size = [WIDTH as u64, HEIGHT as u64];
    Some(match (service, req.id) {
        (Service::Vi, 0..=2) => sub(Service::ViDisplay),
        (Service::ViDisplay, 100 | 103) => sub(Service::Binder),
        (Service::ViDisplay, 101 | 102) => sub(Service::ViSystem),
        (Service::ViDisplay, 1010) => Ok(Reply::u64(DISPLAY_ID)),
        (Service::ViDisplay, 1011) => Ok(Reply::u64(DISPLAY_ID)),
        (Service::ViDisplay, 1020 | 2021 | 2031 | 2101) => ok(),
        (Service::ViDisplay, 1102) | (Service::ViSystem, 1203) => Ok(Reply::data(&size.map(u64::to_le_bytes).concat())),
        (Service::ViDisplay, 2020 | 2030) | (Service::ViSystem, 2312) | (Service::ViSystem, 2012) => {
            // Pakketje met daarin het nummer van de beeldwachtrij. Achteraan staat een lijst met waar
            // objecten beginnen (één, op plek 0); zonder die lijst weigert de officiële code het nummer.
            let mut parcel = [0u32; 15];
            parcel[..4].copy_from_slice(&[0x28, 0x10, 4, 0x38]);
            parcel[4..7].copy_from_slice(&[2, 1, BINDER_ID]);
            parcel[10..12].copy_from_slice(&[u32::from_le_bytes(*b"disp"), u32::from_le_bytes(*b"drv\0")]);
            let raw: Vec<u8> = parcel.iter().flat_map(|w| w.to_le_bytes()).collect();
            if req.write_output(mem, 0, &raw).is_err() {
                return Some(Err(BAD_MEMORY));
            }
            let len = raw.len() as u64;
            Ok(if req.id == 2020 { Reply::u64(len) } else { Reply::data(&[LAYER_ID, len].map(u64::to_le_bytes).concat()) })
        }
        (Service::ViDisplay, 5202) => Ok(Reply::handle(os.event(&os.display.vsync.clone()))),
        (Service::ViDisplay, 2102) => Ok(Reply::u64(1)),
        (Service::ViSystem, 1200) => Ok(Reply::u64(0)),
        (Service::ViSystem, 1202) => Ok(Reply::u64(255)),
        (Service::ViSystem, 2010) => Ok(Reply::u64(LAYER_ID)),
        (Service::ViSystem, 1204 | 2011 | 2201 | 2203 | 2205 | 2207 | 2209 | 4201 | 4203 | 4205 | 6000 | 6002 | 7000) => ok(),
        _ => return None,
    })
}

fn binder(os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
    Some(match req.id {
        0 | 3 => {
            let Ok(parcel) = req.read_input(mem, 0) else { return Some(Err(BAD_MEMORY)) };
            let code = req.u32(4);
            let Some(reply) = os.display.transact(code, &parcel) else {
                os.missing(format!("beeldwachtrij, opdracht {code}"));
                return Some(Err(UNKNOWN_COMMAND));
            };
            os.calls.add(format!("beeldwachtrij, opdracht {code}"), 0);
            if let Some(addr) = os.display.offered() {
                os.gpu.present(mem, addr);
            }
            req.write_output(mem, 0, &reply).map_err(|_| BAD_MEMORY).map(|_| Reply::default())
        }
        1 => ok(),
        2 => Ok(Reply::handle(os.event(&os.display.free.clone()))),
        _ => return None,
    })
}

fn nv(os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
    Some(match req.id {
        0 => {
            let Ok(path) = req.read_input(mem, 0) else { return Some(Err(BAD_MEMORY)) };
            let path = String::from_utf8_lossy(&path);
            let path = path.trim_end_matches('\0');
            let fd = os.gpu.open(path);
            if fd.is_none() {
                os.missing(format!("videodriver {path}"));
            }
            let out = [fd.unwrap_or(u32::MAX), if fd.is_some() { gpu::OK } else { gpu::NOT_IMPLEMENTED }];
            Ok(Reply::data(&out.map(u32::to_le_bytes).concat()))
        }
        // 11 heeft losse invoer erbij, 12 losse uitvoer.
        1 | 11 | 12 => {
            let Ok(mut data) = req.read_input(mem, 0) else { return Some(Err(BAD_MEMORY)) };
            let (fd, request) = (req.u32(0), req.u32(4));
            data.resize(data.len().max(req.output(0).1.min(0x4000) as usize), 0);
            let extra = if req.id == 11 { req.read_input(mem, 1) } else { Ok(Vec::new()) };
            let Ok(extra) = extra else { return Some(Err(BAD_MEMORY)) };
            os.postponed = os.gpu.postpone(fd, request, &data);
            if os.postponed.is_some() {
                return Some(Ok(Reply::default()));
            }
            let status = os.gpu.ioctl(mem, &mut os.display.maps, fd, request, &mut data, &extra);
            os.calls.add(format!("videodriver {}, opdracht {:#06x}", os.gpu.device(fd), request & 0xFFFF), status);
            if req.output(0).1 != 0 && req.write_output(mem, 0, &data).is_err() {
                return Some(Err(BAD_MEMORY));
            }
            if req.id == 12 && req.write_output(mem, 1, gpu::extra_output(request, &data)).is_err() {
                return Some(Err(BAD_MEMORY));
            }
            Ok(Reply::u32(status))
        }
        2 => {
            os.gpu.close(req.u32(0));
            Ok(Reply::u32(gpu::OK))
        }
        3 | 8 | 13 => Ok(Reply::u32(gpu::OK)),
        4 => {
            let handle = os.event(&os.gpu.event());
            Ok(Reply { copy: vec![handle], ..Reply::u32(gpu::OK) })
        }
        _ => return None,
    })
}

fn folder(path: PathBuf) -> Answer {
    std::fs::create_dir_all(&path).map_err(|_| fs::NOT_FOUND)?;
    sub(Service::FileSystem(Arc::new(path)))
}

fn fs_proxy(os: &mut Os, req: &Request) -> Option<Answer> {
    Some(match req.id {
        1 | 1003 | 1004 | 1006 | 1011 => ok(),
        18 => folder(os.sd.clone()),
        51 | 53 => {
            // Opgeslagen voortgang: eerst de plek, dan van welk spel, welke gebruiker en welk soort.
            let (owner, kind) = (req.u64(8), req.part::<1>(0x28)[0]);
            let owner = if owner == 0 { os.program } else { owner };
            let name = ["systeem", "speler", "post", "apparaat", "tijdelijk", "cache"].get(kind as usize);
            match (&os.saves, name) {
                (Some(root), Some(name)) => folder(root.join(format!("{owner:016x}")).join(name)),
                _ => Err(fs::NOT_FOUND),
            }
        }
        200 => match &os.romfs {
            Some(data) => sub(Service::Storage(data.clone())),
            None => Err(fs::NOT_FOUND),
        },
        // Gegevens van het systeem zelf, uit de firmware van de gebruiker.
        202 => match os.system.get(&req.u64(8)) {
            Some(data) => sub(Service::Storage(data.clone())),
            None => {
                os.missing(format!("systeembestand {:016x} (zit in je firmware)", req.u64(8)));
                Err(fs::NOT_FOUND)
            }
        },
        // Een los updatepakket hebben we niet.
        203 => Err(fs::NOT_FOUND),
        1005 => Ok(Reply::u32(0)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_dates() {
        let fields = |t: i64| {
            let c = calendar(t);
            (u16::from_le_bytes([c[0], c[1]]), c[2], c[3], c[4], c[5], c[6], c[8], u16::from_le_bytes([c[12], c[13]]))
        };
        for days in (-1000..60_000).step_by(17) {
            let f = fields(days * 86400);
            assert_eq!(days_since_1970(f.0 as i64, f.1 as i64, f.2 as i64), days);
        }
        assert_eq!(fields(0), (1970, 1, 1, 0, 0, 0, 4, 0));
        assert_eq!(fields(951_782_399), (2000, 2, 28, 23, 59, 59, 1, 58));
        assert_eq!(fields(951_782_400), (2000, 2, 29, 0, 0, 0, 2, 59));
        assert_eq!(fields(1_735_689_599), (2024, 12, 31, 23, 59, 59, 2, 365));
    }
}
