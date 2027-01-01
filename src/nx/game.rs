//! Haalt het programma uit een spelpakket (.nsp of .xci) van de gebruiker.

use super::nca::{game_files, listing, Error as NcaError, Keys, Layout, Nca, Source};
use super::PAGE;
use std::sync::Arc;

/// Ruim boven het grootste programma; een kapot bestand mag geen gigabytes vragen.
const MAX_MODULE: u64 = 512 << 20;

/// Hoe het programma wil starten.
#[derive(Clone, Debug, PartialEq)]
pub struct Start {
    pub id: u64,
    pub stack: u64,
    pub priority: u32,
    pub core: usize,
    /// Geheugen dat het programma voor het systeem opzij laat zetten.
    pub reserved: u64,
}

impl Default for Start {
    /// Zoals het homebrewmenu programma's start.
    fn default() -> Self {
        Self { id: 0x0100_0000_0000_1000, stack: 0x10_0000, priority: 0x2C, core: 0, reserved: 0 }
    }
}

/// Eén van de drie delen van een module: code, vaste gegevens, gegevens.
#[derive(Debug, Default, PartialEq)]
pub struct Segment {
    pub offset: u64,
    pub data: Vec<u8>,
    /// Met de lege ruimte erachter, in hele pagina's.
    pub size: u64,
}

pub type Module = [Segment; 3];

pub struct Game {
    pub start: Start,
    /// In de volgorde waarin ze in het geheugen komen.
    pub modules: Vec<(String, Module)>,
    pub romfs: Option<Arc<dyn Source>>,
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn long(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// Pakt een LZ4-blok uit tot precies `size` bytes.
fn lz4(data: &[u8], size: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    let mut at = 0;
    let length = |at: &mut usize, start: usize| -> Option<usize> {
        let mut total = start;
        if start == 15 {
            loop {
                let more = *data.get(*at)?;
                *at += 1;
                total += more as usize;
                if more != 255 {
                    break;
                }
            }
        }
        Some(total)
    };
    while at < data.len() {
        let token = data[at];
        at += 1;
        let literals = length(&mut at, (token >> 4) as usize)?;
        out.extend_from_slice(data.get(at..at.checked_add(literals)?)?);
        at += literals;
        if at == data.len() {
            break; // het laatste stuk heeft geen verwijzing
        }
        let back = u16::from_le_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize;
        at += 2;
        let count = length(&mut at, (token & 15) as usize)? + 4;
        let from = out.len().checked_sub(back).filter(|_| back != 0)?;
        if out.len() + count > size {
            return None;
        }
        if back >= count {
            out.extend_from_within(from..from + count);
        } else {
            // Overlapt zichzelf: zo herhaalt LZ4 een patroon.
            (from..from + count).for_each(|i| out.push(out[i]));
        }
    }
    (out.len() == size).then_some(out)
}

/// Leest één module (NSO).
fn nso(data: &[u8]) -> Option<Module> {
    if !data.starts_with(b"NSO0") {
        return None;
    }
    let flags = word(data, 0xC)?;
    let bss = word(data, 0x3C)? as u64;
    let mut out = Module::default();
    for (i, segment) in out.iter_mut().enumerate() {
        let [from, offset, size] = [0, 4, 8].map(|n| word(data, 0x10 + i * 0x10 + n).unwrap_or(u32::MAX));
        let packed = flags >> i & 1 != 0;
        let stored = if packed { word(data, 0x60 + i * 4)? } else { size } as usize;
        let raw = data.get(from as usize..(from as usize).checked_add(stored)?)?;
        let total = size as u64 + if i == 2 { bss } else { 0 };
        if !(offset as u64).is_multiple_of(PAGE) || total > MAX_MODULE {
            return None;
        }
        segment.data = if packed { lz4(raw, size as usize)? } else { raw.to_vec() };
        (segment.offset, segment.size) = (offset as u64, total.next_multiple_of(PAGE));
    }
    // De delen moeten op volgorde staan en mogen elkaar niet raken.
    let fits = |a: &Segment, b: &Segment| a.offset + a.size <= b.offset;
    (fits(&out[0], &out[1]) && fits(&out[1], &out[2])).then_some(out)
}

/// Leest de beschrijving van het programma (main.npdm).
fn npdm(data: &[u8]) -> Result<Start, String> {
    let damaged = || "De beschrijving van het programma is beschadigd".to_string();
    if !data.starts_with(b"META") {
        return Err(damaged());
    }
    let read = || {
        let info = word(data, 0x70)? as usize;
        Some((*data.get(0xC)?, *data.get(0xE)?, *data.get(0xF)?, word(data, 0x14)?, word(data, 0x1C)?, long(data, info.checked_add(0x10)?)?))
    };
    let (flags, priority, core, reserved, stack, id) = read().ok_or_else(damaged)?;
    if flags & 1 == 0 {
        return Err("Dit is een 32-bits spel; dat kan onze Switch-kern nog niet".into());
    }
    if priority > 0x3F || core > 2 || stack == 0 || stack > 64 << 20 {
        return Err(damaged());
    }
    let stack = (stack as u64).next_multiple_of(PAGE);
    Ok(Start { id, stack, priority: priority as u32, core: core as usize, reserved: reserved as u64 })
}

impl Game {
    pub fn open(source: Arc<dyn Source>, keys: &Keys) -> Result<Self, String> {
        let files = game_files(&source).map_err(|e| format!("Dit spelbestand {}", if e == NcaError::Damaged { "is beschadigd".into() } else { format!("is niet leesbaar: {e}") }))?;
        const PROGRAM: u8 = 0;
        let (mut problem, mut update, mut best) = (None, false, None::<Nca>);
        for (_, file) in files.iter().filter(|(name, _)| name.to_lowercase().ends_with(".nca")) {
            match Nca::open(file.clone(), keys) {
                Ok(nca) if nca.content() != PROGRAM => {}
                Ok(nca) if nca.is_update() => update = true,
                // Soms zitten er meer programma's in; het spel zelf heeft het laagste nummer.
                Ok(nca) if best.as_ref().is_none_or(|b| nca.program_id() < b.program_id()) => best = Some(nca),
                Ok(_) => {}
                Err(e) => problem = Some(e),
            }
        }
        let Some(nca) = best else {
            return Err(match problem {
                _ if update => "Dit is een update, geen heel spel. Kies het spel zelf.".into(),
                Some(e) => format!("Het spel is niet te openen: {e}"),
                None => "Hier zit geen speelbaar programma in".into(),
            });
        };
        let failed = |e: NcaError| format!("Het spel is niet te openen: {e}");
        let code = nca.content_of(Layout::Files, keys, &files).map_err(failed)?.ok_or("Hier zit geen programmacode in")?;
        // Klopt de key niet, dan komt er ruis uit en is dit geen lijst bestanden.
        let code = listing(&code, 0).map_err(|_| "Het spel is niet te ontsleutelen: de key van dit spel klopt niet")?;
        let romfs = nca.content_of(Layout::RomFs, keys, &files).map_err(failed)?;
        let read = |name: &str| {
            let (_, file) = code.iter().find(|(n, _)| n == name)?;
            Some(if file.size() > MAX_MODULE { Err(NcaError::Damaged) } else { file.bytes(0, file.size()) }.map_err(failed))
        };
        let start = npdm(&read("main.npdm").ok_or("De beschrijving van het programma ontbreekt")??)?;
        let names = ["rtld".to_string(), "main".into()].into_iter().chain((0..10).map(|i| format!("subsdk{i}"))).chain(["sdk".into()]);
        let mut modules = Vec::new();
        for name in names {
            if let Some(data) = read(&name) {
                let module = nso(&data?).ok_or_else(|| format!("Onderdeel {name} van het spel is beschadigd"))?;
                modules.push((name, module));
            }
        }
        if !modules.iter().any(|(name, _)| name == "main") {
            return Err("Hier zit geen programmacode in".into());
        }
        Ok(Self { start, modules, romfs })
    }
}

#[cfg(test)]
mod tests {
    use super::super::nca::tests::{cartridge, pack, romfs, seal, ticket, TEST_KEYS};
    use super::super::{Host, Machine, Pad};
    use super::*;
    use std::sync::atomic::AtomicBool;

    const ID: u64 = 0x0100_ABCD_0000_0000;
    const RIGHTS: [u8; 16] = [0xAB; 16];

    /// Maakt van homebrew een module zoals die in een spel zit, met de code "gecomprimeerd".
    fn to_nso(nro: &[u8]) -> Vec<u8> {
        let word = |at| word(nro, at).unwrap();
        let mut out = vec![0; 0x100];
        let put = |at: usize, v: u32, out: &mut Vec<u8>| out[at..at + 4].copy_from_slice(&v.to_le_bytes());
        out[..4].copy_from_slice(b"NSO0");
        put(0xC, 1, &mut out);
        put(0x3C, word(0x38), &mut out);
        for i in 0..3 {
            let (offset, size) = (word(0x20 + i * 8), word(0x24 + i * 8));
            let data = &nro[offset as usize..][..size as usize];
            let at = out.len() as u32;
            if i == 0 {
                // LZ4 zonder verwijzingen: alleen letterlijke bytes.
                out.push(0xF0);
                let left = data.len() - 15;
                out.extend(vec![255; left / 255]);
                out.push((left % 255) as u8);
            }
            out.extend(data);
            let stored = out.len() as u32 - at;
            [(0x10, at), (0x14, offset), (0x18, size)].into_iter().for_each(|(p, v)| put(p + i * 0x10, v, &mut out));
            put(0x60 + i * 4, stored, &mut out);
        }
        out
    }

    fn description(flags: u8) -> Vec<u8> {
        let mut out = vec![0; 0x100];
        out[..4].copy_from_slice(b"META");
        (out[0xC], out[0xE]) = (flags, 0x2C);
        out[0x1C..0x20].copy_from_slice(&0x8_0000u32.to_le_bytes());
        out[0x70..0x74].copy_from_slice(&0x80u32.to_le_bytes());
        out[0x90..0x98].copy_from_slice(&ID.to_le_bytes());
        out
    }

    fn package(flags: u8, title: bool) -> Vec<u8> {
        let main = to_nso(include_bytes!("../../tests/nx/data/demo.nro"));
        let code = pack(b"PFS0", 0x18, &[("main.npdm", &description(flags)), ("main", &main)]);
        let parts = [(Layout::Files, code), (Layout::RomFs, romfs("level", b"inhoud van het spel"))];
        seal(0, ID, 0x10, title.then_some(([0x77; 16], RIGHTS)), &parts)
    }

    fn open(data: Vec<u8>, keys: &str) -> Result<Game, String> {
        Game::open(Arc::new(data), &Keys::parse(keys))
    }

    #[derive(Default)]
    struct Player(String, usize);

    impl Host for Player {
        fn text(&mut self, bytes: &[u8]) {
            self.0.push_str(std::str::from_utf8(bytes).unwrap());
        }
        fn frame(&mut self, _: super::super::Frame) {
            self.1 += 1;
        }
        fn pad(&mut self) -> Pad {
            Pad { buttons: if self.1 > 2 { super::super::input::button::PLUS } else { 0 }, ..Pad::default() }
        }
    }

    /// Van versleuteld pakket tot draaiend programma, met verzonnen keys.
    #[test]
    fn encrypted_games_run() {
        let tik = format!("{}.tik", "ab".repeat(16));
        let (own, titled) = (package(1, false), package(1, true));
        let (ticket, other) = (ticket([0x77; 16], false), seal(1, ID, 0x10, None, &[]));
        let loose = pack(b"PFS0", 0x18, &[("1.cnmt.nca", &other), ("2.nca", &own)]);
        let bought = pack(b"PFS0", 0x18, &[(&tik, &ticket), ("2.nca", &titled)]);
        let card = cartridge(&pack(b"HFS0", 0x40, &[("2.nca", &own)]));
        for file in [loose, bought, card] {
            let game = open(file, TEST_KEYS).unwrap();
            assert_eq!(game.start, Start { id: ID, stack: 0x8_0000, priority: 0x2C, core: 0, reserved: 0 });
            let romfs = game.romfs.clone().unwrap();
            // Op een plek die niet op een blok begint of eindigt.
            assert_eq!(romfs.bytes(0x107, 9).unwrap(), b"van het s");
            let dir = tempfile::tempdir().unwrap();
            let mut machine = Machine::load_game(game, dir.path().join("sd"), dir.path().join("saves")).unwrap();
            let mut player = Player::default();
            machine.run(&AtomicBool::new(false), &mut player).unwrap();
            assert!(player.0.starts_with("teller 8000\n") && player.0.ends_with("tot ziens\n"), "{}", player.0);
        }
    }

    #[test]
    fn problems_are_explained() {
        let titled = package(1, true);
        let bare = pack(b"PFS0", 0x18, &[("2.nca", &titled)]);
        let error = |data: Vec<u8>, keys: &str| open(data, keys).err().unwrap();
        assert!(error(bare.clone(), TEST_KEYS).contains("ticket"));
        // De key mag ook uit title.keys komen.
        assert!(open(bare.clone(), &format!("{TEST_KEYS}{} = {}\n", "ab".repeat(16), "77".repeat(16))).is_ok());
        assert!(error(bare.clone(), &format!("{TEST_KEYS}{} = {}\n", "ab".repeat(16), "78".repeat(16))).contains("klopt niet"));
        let personal = pack(b"PFS0", 0x18, &[(&format!("{}.tik", "ab".repeat(16)), &ticket([0x77; 16], true)), ("2.nca", &titled)]);
        assert!(error(personal, TEST_KEYS).contains("ticket"));
        assert!(error(pack(b"PFS0", 0x18, &[("2.nca", &package(0, false))]), TEST_KEYS).contains("32-bits"));
        assert!(error(pack(b"PFS0", 0x18, &[("a.txt", b"x")]), TEST_KEYS).contains("geen speelbaar"));
        // Schade mag nooit tot vastlopen leiden.
        let good = pack(b"PFS0", 0x18, &[("2.nca", &package(1, false))]);
        for at in (0..0x1400).step_by(37).chain((0x1400..good.len()).step_by(9973)) {
            let mut bad = good.clone();
            bad[at] ^= 0x91;
            let _ = open(bad, TEST_KEYS);
            let _ = open(good[..at].to_vec(), TEST_KEYS);
        }
    }

    #[test]
    fn lz4_blocks() {
        // "abcabcabcabcabcabcabcX": drie tekens, een verwijzing die zichzelf herhaalt, en een rest.
        assert_eq!(lz4(&[0x3E, b'a', b'b', b'c', 3, 0, 0x10, b'X'], 22), Some(b"abcabcabcabcabcabcabcX".to_vec()));
        // Lange lengtes lopen door in extra bytes.
        let mut long = vec![0xF0, 255, 30];
        long.extend([7; 300]);
        assert_eq!(lz4(&long, 300), Some(vec![7; 300]));
        for bad in [&[0x10][..], &[0x00, 0, 0], &[0x10, 1, 9, 0], &[0xF0], &[0x1F, 1, 1, 0, 255]] {
            assert_eq!(lz4(bad, 20), None, "{bad:?}");
        }
    }
}
