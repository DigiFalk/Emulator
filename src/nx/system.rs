//! Diensten die elk spel bij het opstarten aanspreekt, maar waar weinig achter zit: de gebruiker,
//! gekochte extra's, ouderlijk toezicht, netwerk (altijd offline) en meldingen aan Nintendo (gaan nergens heen).

use super::ipc::{Reply, Request};
use super::kernel::{Event, Os};
use super::mem::Memory;
use super::services::Service;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum Part {
    Log,
    Logger,
    Accounts,
    Profile,
    AccountManager,
    Extras,
    Purchases,
    ParentalControl,
    ParentalSession,
    Network,
    NetworkState,
    NetworkRequest,
    Reports,
    Friends,
    FriendList,
    FriendNews,
    Speed,
    Random,
    Screenshots,
    Battery,
    /// Gegevens die het systeem en het spel aan elkaar doorgeven.
    Parcel(Arc<Vec<u8>>),
    ParcelData(Arc<Vec<u8>>),
}

type Answer = Result<Reply, u32>;

/// De enige gebruiker. Het nummer is verzonnen, maar moet altijd hetzelfde blijven.
pub const USER: [u8; 16] = *b"HolyRetroGrail 1";
const NAME: &[u8] = b"HRG";
const BAD_MEMORY: u32 = 0xCC01;
const OFFLINE: u32 = 0x2_586E;
/// Er staat niets klaar.
pub const NOTHING: u32 = 0x480;
const NO_NEWS: u32 = 0x1E7A;

/// De tekst uit een logbericht: na 24 bytes kop volgen stukken met een soort en een lengte.
fn log_text(packet: &[u8]) -> String {
    const TEXT: usize = 2;
    let mut rest = packet.get(0x18..).unwrap_or(&[]).iter().copied();
    let mut out = Vec::new();
    let number = |rest: &mut dyn Iterator<Item = u8>| {
        let mut value = 0;
        for shift in (0..28).step_by(7) {
            let b = rest.next()? as usize;
            value |= (b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    };
    while let (Some(kind), Some(len)) = (number(&mut rest), number(&mut rest)) {
        let part: Vec<u8> = rest.by_ref().take(len).collect();
        if kind == TEXT {
            out.extend(part);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn open(name: &str) -> Option<Service> {
    Some(Service::System(match name {
        "lm" => Part::Log,
        "acc:u0" | "acc:u1" => Part::Accounts,
        "aoc:u" => Part::Extras,
        "pctl" | "pctl:a" | "pctl:s" | "pctl:r" => Part::ParentalControl,
        "nifm:u" | "nifm:a" | "nifm:s" => Part::Network,
        "prepo:a" | "prepo:a2" | "prepo:m" | "prepo:u" | "prepo:s" => Part::Reports,
        "friend:u" | "friend:a" | "friend:m" | "friend:v" | "friend:s" => Part::Friends,
        "mm:u" => Part::Speed,
        "csrng" => Part::Random,
        "caps:u" | "caps:su" => Part::Screenshots,
        "psm" => Part::Battery,
        _ => return None,
    }))
}

/// De gebruiker die bij het starten al gekozen is; zo hoeft het spel het niet te vragen.
pub fn chosen_user() -> Service {
    let mut data = vec![0; 0x88];
    data[..4].copy_from_slice(&0xC794_97CAu32.to_le_bytes());
    data[4] = 1;
    data[8..0x18].copy_from_slice(&USER);
    Service::System(Part::Parcel(Arc::new(data)))
}

fn random(size: usize) -> Vec<u8> {
    use std::hash::{BuildHasher, RandomState};
    let state = RandomState::new();
    (0..size.div_ceil(8)).flat_map(|i| state.hash_one(i).to_le_bytes()).take(size).collect()
}

pub fn call(part: &Part, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Answer> {
    let ok = || Ok(Reply::default());
    let sub = |part| Ok(Reply::service(Service::System(part)));
    let flag = |on: bool| Ok(Reply::data(&[on as u8]));
    let write = |mem: &mut Memory, data: &[u8], reply: Reply| req.write_output(mem, 0, data).map_err(|_| BAD_MEMORY).map(|_| reply);
    let profile = || {
        let mut base = USER.to_vec();
        base.extend(1u64.to_le_bytes());
        base.extend(NAME);
        base.resize(0x38, 0);
        Reply::data(&base)
    };
    Some(match (part, req.id) {
        (Part::Log, 0) => sub(Part::Logger),
        (Part::Logger, 0) => {
            if let Ok(packet) = req.read_input(mem, 0) {
                os.calls.say(&log_text(&packet));
            }
            ok()
        }
        (Part::Logger, 1) => ok(),

        (Part::Accounts, 0) => Ok(Reply::u32(1)),
        (Part::Accounts, 1) => flag(req.data.get(..16) == Some(&USER)),
        (Part::Accounts, 2 | 3 | 141) => {
            // Lijst van gebruikers; de rest van de ruimte blijft leeg.
            let mut list = vec![0; (req.output(0).1 as usize).min(0x80)];
            if let Some(first) = list.get_mut(..16) {
                first.copy_from_slice(&USER);
            }
            write(mem, &list, Reply::default())
        }
        (Part::Accounts, 4 | 51) => Ok(Reply::data(&USER)),
        (Part::Accounts, 5) => sub(Part::Profile),
        (Part::Accounts, 50 | 150) => flag(false),
        (Part::Accounts, 100 | 110 | 111 | 140 | 160) => ok(),
        (Part::Accounts, 101) => sub(Part::AccountManager),
        (Part::Profile, 0) => {
            let size = (req.output(0).1 as usize).min(0x80);
            write(mem, &vec![0; size], profile())
        }
        (Part::Profile, 1) => Ok(profile()),
        (Part::Profile, 10) => Ok(Reply::u32(0)),
        (Part::AccountManager, 0 | 160) => ok(),
        (Part::AccountManager, 1) => Ok(Reply::u64(1)),

        (Part::Extras, 0 | 2 | 3) => Ok(Reply::u32(0)),
        (Part::Extras, 1 | 5) => Ok(Reply::u64(os.program + 0x1000)),
        (Part::Extras, 7) => ok(),
        (Part::Extras, 8 | 10) | (Part::Purchases, 2) | (Part::FriendList, 0) | (Part::FriendNews, 0) => {
            Ok(Reply::handle(os.event(&Event::new(false))))
        }
        (Part::Extras, 100 | 101) => sub(Part::Purchases),
        (Part::Purchases, 0 | 1) => ok(),

        (Part::ParentalControl, 0 | 1) => sub(Part::ParentalSession),
        (Part::ParentalSession, 1 | 1001..=1005 | 1013 | 1017 | 1018 | 1061 | 1064) => ok(),
        (Part::ParentalSession, 1006 | 1031 | 1062 | 1403 | 1455) => flag(false),
        (Part::ParentalSession, 1065) => flag(true),
        (Part::ParentalSession, 1032) => Ok(Reply::u32(0)),

        (Part::Network, 4 | 5) => sub(Part::NetworkState),
        (Part::NetworkState, 1) => write(mem, &1u32.to_le_bytes(), Reply::default()),
        (Part::NetworkState, 4) => sub(Part::NetworkRequest),
        (Part::NetworkState, 5 | 12 | 15 | 18) => Err(OFFLINE),
        (Part::NetworkState, 17 | 20 | 21 | 22) => flag(false),
        (Part::NetworkRequest, 0) => Ok(Reply::u32(1)), // niet verbonden
        (Part::NetworkRequest, 1) => Err(OFFLINE),
        (Part::NetworkRequest, 2) => {
            let events = [true, true].map(|on| os.event(&Event::new(on)));
            Ok(Reply { copy: events.to_vec(), ..Reply::default() })
        }
        (Part::NetworkRequest, 3..=11 | 23..=25) => ok(),

        (Part::Reports, 10100..=10105 | 20100 | 20101) => ok(),

        (Part::Friends, 0) => sub(Part::FriendList),
        (Part::Friends, 1) => sub(Part::FriendNews),
        (Part::FriendList, 10100 | 10101 | 10400) => Ok(Reply::u32(0)),
        (Part::FriendList, 10600 | 10601 | 10610) => ok(),
        (Part::FriendNews, 1) => ok(),
        (Part::FriendNews, 2) => Err(NO_NEWS),

        (Part::Speed, 0..=2 | 5 | 6) => ok(),
        (Part::Speed, 3 | 7) => Ok(Reply::u32(0)),
        (Part::Speed, 4) => Ok(Reply::u32(1)),

        (Part::Random, 0) => {
            let data = random((req.output(0).1 as usize).min(0x1_0000));
            write(mem, &data, Reply::default())
        }
        (Part::Screenshots, 32) => ok(),
        (Part::Battery, 0) => Ok(Reply::u32(100)),
        (Part::Battery, 1) => Ok(Reply::u32(1)),

        (Part::Parcel(data), 0) => sub(Part::ParcelData(data.clone())),
        (Part::ParcelData(data), 0) => Ok(Reply::u64(data.len() as u64)),
        (Part::ParcelData(data), 11) => match data.get(req.u64(0) as usize..) {
            Some(rest) => write(mem, rest, Reply::default()),
            None => Err(0x3F680),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_packets() {
        let mut packet = vec![0; 0x18];
        packet.extend([3, 1, 9, 2, 5]);
        packet.extend(b"hallo");
        assert_eq!(log_text(&packet), "hallo");
        packet.truncate(0x1F);
        assert_eq!(log_text(&packet), "ha");
        assert_eq!(log_text(&[2; 9]) + &log_text(&[0xFF; 64]), "");
    }
}
