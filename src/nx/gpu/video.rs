//! De onderdelen van de chip voor films: uitpakken (`nvdec`), omzetten (`vic`) en foto's (`nvjpg`).
//!
//! Ze zijn aanwezig en melden elke opdracht meteen af, want een spel dat ze niet vindt loopt vast.
//! Het uitpakken zelf ontbreekt nog: het beeld van zo'n film blijft leeg.

use super::{put, u32_at, Map, BAD_PARAMETER, BIG_PAGE, OK};
use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write;

/// Zoveel aanroepen staan er in het verslag, met zoveel getallen.
const SHOWN: usize = 40;
const WORDS: usize = 24;
/// Het eerste wachtpunt van deze onderdelen; 0 betekent vaak "geen".
const FIRST: u32 = 1;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Engine {
    Decoder,
    Composer,
    Photos,
}

impl Engine {
    pub fn new(path: &str) -> Option<Self> {
        Some(match path {
            "/dev/nvhost-nvdec" => Self::Decoder,
            "/dev/nvhost-vic" => Self::Composer,
            "/dev/nvhost-nvjpg" => Self::Photos,
            _ => return None,
        })
    }

    /// Elk onderdeel heeft een eigen wachtpunt. Laag, net als op een echte Switch: spellen houden er
    /// een korte lijst van bij. Tekenkanalen gebruiken hogere nummers.
    fn syncpoint(self) -> u32 {
        FIRST + self as u32
    }
}

/// Buffers die een adres bij deze onderdelen hebben: (nummer, adres, grootte).
#[derive(Default)]
pub struct Video {
    maps: Vec<(u32, u32, u32)>,
    /// De laatste aanroepen, voor het verslag: alleen nummers en adressen.
    log: VecDeque<String>,
}

impl Video {
    pub fn ioctl(&mut self, engine: Engine, points: &mut [u32], gaps: &mut BTreeSet<String>, maps: &[Option<Map>], request: u32, data: &mut [u8]) -> Option<u32> {
        let words = |data: &[u8]| data.as_chunks::<4>().0.iter().take(WORDS).map(|w| format!("{:x}", u32::from_le_bytes(*w))).collect::<Vec<_>>().join(" ");
        let before = words(data);
        let status = self.answer(engine, points, gaps, maps, request, data);
        if self.log.len() == SHOWN {
            self.log.pop_front();
        }
        self.log.push_back(format!("{engine:?} {request:#x}: {before} -> {} ({status:x?})", words(data)));
        status
    }

    pub fn report(&self, out: &mut String) {
        if !self.log.is_empty() {
            out.push_str("Filmonderdelen:\n");
        }
        for line in &self.log {
            let _ = writeln!(out, "  {line}");
        }
    }

    fn answer(&mut self, engine: Engine, points: &mut [u32], gaps: &mut BTreeSet<String>, maps: &[Option<Map>], request: u32, data: &mut [u8]) -> Option<u32> {
        match request {
            0x01 | 0x24 => {
                gaps.insert(format!("film afspelen ({engine:?}): het beeld blijft leeg"));
                return Some(submit(points, data));
            }
            0x02 => put(data, 4, engine.syncpoint()),
            0x03 => put(data, 4, 0),
            0x04 | 0x07 | 0x08 | 0x13 | 0x4801 | 0x4803 => {}
            0x14 | 0x23 => put(data, 0, 0),
            0x09 | 0x25 => {
                for entry in handles(data) {
                    let handle = u32_at(entry, 0);
                    let Some(map) = maps.get((handle as usize).wrapping_sub(1)).copied().flatten() else { return Some(BAD_PARAMETER) };
                    put(entry, 4, self.map(handle, map.size));
                }
            }
            0x0A | 0x26 => {
                for entry in handles(data) {
                    let handle = u32_at(entry, 0);
                    self.maps.retain(|m| m.0 != handle);
                }
            }
            _ => return None,
        }
        Some(OK)
    }

    fn map(&mut self, handle: u32, size: u32) -> u32 {
        if let Some(at) = self.maps.iter().position(|m| m.0 == handle) {
            if self.maps[at].2 == size {
                return self.maps[at].1;
            }
            // Het nummer is intussen van een andere buffer.
            self.maps.remove(at);
        }
        let page = BIG_PAGE as u32;
        let addr = self.maps.iter().map(|m| (m.1 + m.2).next_multiple_of(page)).max().unwrap_or(page);
        self.maps.push((handle, addr, size));
        addr
    }
}

/// Een aantal, dan vanaf byte 12 steeds een nummer en een plek voor het adres.
fn handles(data: &mut [u8]) -> impl Iterator<Item = &mut [u8; 8]> {
    let count = u32_at(data, 0) as usize;
    data.get_mut(12..).unwrap_or_default().as_chunks_mut::<8>().0.iter_mut().take(count)
}

/// Hoogt de wachtpunten op zoals de opdracht vraagt, en vertelt waarop gewacht moet worden.
fn submit(points: &mut [u32], data: &mut [u8]) -> u32 {
    let [buffers, moves, raises, fences] = std::array::from_fn(|i| u32_at(data, i * 4) as usize);
    // Opdrachtbuffers van 12 bytes, verwijzingen van 16 + 4, ophogingen van 20, antwoorden van 4.
    let parts = [(buffers, 12), (moves, 20), (raises, 20), (fences, 4)];
    if parts.iter().try_fold(16usize, |at, (count, size)| at.checked_add(count.checked_mul(*size)?)).is_none_or(|end| end > data.len()) {
        return BAD_PARAMETER;
    }
    let first = 16 + buffers * 12 + moves * 20;
    for i in 0..raises {
        let at = first + i * 20;
        let Some(point) = points.get_mut(u32_at(data, at) as usize) else { return BAD_PARAMETER };
        *point = point.wrapping_add(u32_at(data, at + 4));
        if i < fences {
            put(data, first + raises * 20 + i * 4, *point);
        }
    }
    OK
}

#[cfg(test)]
mod tests {
    use super::super::SYNCPOINTS;
    use super::*;

    #[test]
    fn work_is_reported_done_at_once() {
        let mut video = Video::default();
        let (mut points, mut gaps) = ([0; SYNCPOINTS], BTreeSet::new());
        let maps = [Some(Map { size: 0x1_2000, ..Map::default() }), Some(Map { size: 0x1000, ..Map::default() })];
        let mut go = |request, words: &mut [u32]| {
            let mut data: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            let status = video.ioctl(Engine::Decoder, &mut points, &mut gaps, &maps, request, &mut data);
            words.iter_mut().zip(data.as_chunks::<4>().0).for_each(|(w, b)| *w = u32::from_le_bytes(*b));
            status
        };
        let mut point = [0, 0];
        assert_eq!(go(0x02, &mut point), Some(OK));
        let point = point[1];
        // Spellen houden maar een korte lijst van wachtpunten bij.
        assert!((1..8).contains(&point));
        // Twee buffers krijgen elk een eigen plek, en houden die.
        let mut list = [2, 0, 0, 1, 0, 2, 0];
        assert_eq!(go(0x09, &mut list), Some(OK));
        assert!(list[4] != 0 && list[6] >= list[4] + 0x1_2000);
        let before = list;
        assert_eq!(go(0x09, &mut list), Some(OK));
        assert_eq!(list, before);
        assert_eq!(go(0x09, &mut [1, 0, 0, 9, 0]), Some(BAD_PARAMETER));
        // Eén opdrachtbuffer, één ophoging van 2, één antwoord
        let mut work = [1, 0, 1, 1, 1, 0, 8, point, 2, 0, 0, 0, 0];
        assert_eq!(go(0x01, &mut work), Some(OK));
        assert_eq!(work[12], 2);
        // Aantallen die niet in de opdracht passen
        assert_eq!(go(0x01, &mut [u32::MAX, 0, 1, 1]), Some(BAD_PARAMETER));
        assert_eq!(go(0x7777, &mut [0]), None);
        assert_eq!(gaps.len(), 1);
    }
}
