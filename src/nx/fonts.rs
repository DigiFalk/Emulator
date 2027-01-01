//! De lettertypen van het systeem (`pl:u`). Ze komen uit de firmware van de gebruiker; wat daar niet
//! in zit vervangen we door ons eigen lettertype, zodat een spel altijd tekst kan tonen.

use super::ipc::{Reply, Request};
use super::kernel::{Object, Os};
use super::mem::{Frame, Memory, PAGE};
use super::nca::romfs_file;
use super::services::Service;
use std::sync::Arc;

/// Zo groot is het gedeelde geheugen op de console; programma's rekenen daarop.
const SIZE: usize = 0x110_0000;
const MAGIC: [u8; 4] = [0x7F, 0x9A, 0x02, 0x18];
/// Waarmee het systeem zijn lettertypen versluiert.
const MASK: [u8; 4] = [0x49, 0x62, 0x18, 0x06];
/// Nummer van het firmwarepakket en een stukje van de naam, in de volgorde van het systeem.
const FONTS: [(u64, &str); 6] = [
    (0x0100_0000_0000_0811, "_std_"),
    (0x0100_0000_0000_0814, "_org_zh-cn"),
    (0x0100_0000_0000_0814, "_ext_zh-cn"),
    (0x0100_0000_0000_0813, "zh-tw"),
    (0x0100_0000_0000_0812, "_ko_"),
    (0x0100_0000_0000_0810, "_ext_"),
];

const BAD_MEMORY: u32 = 0xCC01;
const BAD_FONT: u32 = 0x4_80;

pub struct Fonts {
    pages: Arc<Vec<Frame>>,
    /// Plek en lengte van elk lettertype.
    places: [(u32, u32); FONTS.len()],
}

pub fn open(name: &str) -> Option<Service> {
    ["pl:u", "pl:a"].contains(&name).then_some(Service::Fonts)
}

/// Haalt een lettertype uit zijn verpakking. Leeg als dit er geen is.
fn unpack(mut data: Vec<u8>) -> Option<Vec<u8>> {
    if !data.starts_with(&MAGIC) {
        return None;
    }
    data.drain(..8);
    data.iter_mut().zip(MASK.iter().cycle()).for_each(|(b, m)| *b ^= m);
    let known = [[0, 1, 0, 0], *b"OTTO", *b"true"];
    known.iter().any(|k| data.starts_with(k)).then_some(data)
}

impl Fonts {
    fn load(os: &Os, mem: &mut Memory) -> Self {
        let pages = mem.new_frames(SIZE / PAGE as usize);
        let (mut at, mut places, mut spare) = (0, [(0, 0); FONTS.len()], None);
        for ((id, name), place) in FONTS.iter().zip(&mut places) {
            let own = os.system.get(id).and_then(|s| unpack(romfs_file(&**s, |n| n.contains(name)).ok()?)).filter(|f| at + 8 + f.len() <= SIZE);
            if own.is_none() {
                if let Some(old) = spare {
                    *place = old;
                    continue;
                }
            }
            let missing = own.is_none();
            let font = own.unwrap_or_else(|| os.font.clone());
            if at + 8 + font.len() > SIZE {
                continue;
            }
            mem.write_frames(&pages, at, &MAGIC);
            mem.write_frames(&pages, at + 4, &(font.len() as u32).to_le_bytes());
            mem.write_frames(&pages, at + 8, &font);
            *place = (at as u32 + 8, font.len() as u32);
            if missing {
                spare = Some(*place);
            }
            at = (at + 8 + font.len()).next_multiple_of(16);
        }
        Self { pages: Arc::new(pages), places }
    }
}

pub fn call(os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Result<Reply, u32>> {
    let fonts = match os.fonts.take() {
        Some(fonts) => fonts,
        None => Fonts::load(os, mem),
    };
    let answer = answer(&fonts, os, mem, req);
    os.fonts = Some(fonts);
    answer
}

fn answer(fonts: &Fonts, os: &mut Os, mem: &mut Memory, req: &Request) -> Option<Result<Reply, u32>> {
    let place = fonts.places.get(req.u32(0) as usize).copied().ok_or(BAD_FONT);
    Some(match req.id {
        0 => Ok(Reply::default()),
        1 => Ok(Reply::u32(1)), // geladen
        2 => place.map(|p| Reply::u32(p.1)),
        3 => place.map(|p| Reply::u32(p.0)),
        4 => Ok(Reply::handle(os.add(Object::Shared(fonts.pages.clone())))),
        5 | 6 => {
            let count = (req.output(0).1 as usize / 4).min(FONTS.len());
            let lists: [Vec<u32>; 3] = [(0..count as u32).collect(), fonts.places[..count].iter().map(|p| p.0).collect(), fonts.places[..count].iter().map(|p| p.1).collect()];
            for (n, list) in lists.iter().enumerate() {
                let raw: Vec<u8> = list.iter().flat_map(|v| v.to_le_bytes()).collect();
                if req.write_output(mem, n, &raw).is_err() {
                    return Some(Err(BAD_MEMORY));
                }
            }
            Ok(Reply::data(&[1, count as u32].map(u32::to_le_bytes).concat()))
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpacks_system_fonts() {
        let plain = [0, 1, 0, 0, 9, 8, 7, 6, 5];
        let mut packed = [&MAGIC[..], &[0; 4]].concat();
        packed.extend(plain.iter().enumerate().map(|(i, b)| b ^ MASK[i % 4]));
        assert_eq!(unpack(packed.clone()), Some(plain.to_vec()));
        packed[8] ^= 1;
        assert_eq!(unpack(packed), None);
        assert_eq!(unpack(vec![1, 2]), None);
    }
}
