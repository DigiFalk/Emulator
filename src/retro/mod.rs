//! Onze eigen kernen voor oude consoles.

pub mod gb;
pub mod gba;
mod psg;
mod sound;

pub use psg::RATE;
pub use sound::Sound;
use std::io::Read;
use std::path::Path;

/// Het grootste spel voor deze consoles is 32 MB.
const MAX_ROM: u64 = 32 << 20;

/// Ingedrukte knoppen, in de volgorde van de Game Boy Advance.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Keys(pub u16);

impl Keys {
    pub const A: u16 = 1;
    pub const B: u16 = 2;
    pub const SELECT: u16 = 4;
    pub const START: u16 = 8;
    pub const RIGHT: u16 = 16;
    pub const LEFT: u16 = 32;
    pub const UP: u16 = 64;
    pub const DOWN: u16 = 128;
    pub const R: u16 = 256;
    pub const L: u16 = 512;
}

pub trait Core: Send {
    /// Laat de console één beeld verder lopen (1/59,73 seconde).
    fn frame(&mut self, keys: Keys);
    fn size(&self) -> (usize, usize);
    /// Het laatste volledige beeld in 15-bits kleuren, rood in de laagste bits.
    fn screen(&self) -> &[u16];
    /// Geluid sinds de vorige keer, `RATE` monsters per seconde, -1 tot 1.
    fn take_sound(&mut self, out: &mut Vec<[f32; 2]>);
    /// Opgeslagen spel als er iets is veranderd, of altijd met `force`.
    fn take_save(&mut self, force: bool) -> Option<Vec<u8>>;
    /// Het echte scherm toonde kleuren fletser dan een modern scherm.
    fn washed(&self) -> bool {
        false
    }
    /// Wat het spel over de linkkabel stuurt.
    fn sent(&self) -> &[u8] {
        &[]
    }
}

/// Kiest de kern; aan het begin van het spel staat voor welke console het is.
pub fn open(rom: Vec<u8>, save: Option<&[u8]>) -> Result<Box<dyn Core>, String> {
    let advance = rom.get(0xB2) == Some(&0x96) && rom.get(0x104..0x108) != Some(&[0xCE, 0xED, 0x66, 0x66]);
    Ok(if advance { Box::new(gba::Gba::new(rom, save)?) } else { Box::new(gb::Gb::new(rom, save)?) })
}

/// Leest een spel, ook als het in een zipbestand zit.
pub fn read_rom(path: &Path) -> Result<Vec<u8>, String> {
    let bad = |e: &dyn std::fmt::Display| format!("Bestand is niet leesbaar: {e}");
    let is = |name: &Path, wanted: &[&str]| name.extension().is_some_and(|e| wanted.iter().any(|w| e.eq_ignore_ascii_case(w)));
    if !is(path, &["zip"]) {
        let size = std::fs::metadata(path).map_err(|e| bad(&e))?.len();
        if size > MAX_ROM {
            return Err("Dit bestand is te groot voor deze console".into());
        }
        return std::fs::read(path).map_err(|e| bad(&e));
    }
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).map_err(|e| bad(&e))?).map_err(|e| bad(&e))?;
    let name = zip.file_names().flatten().map(|n| n.into_owned()).find(|n| is(Path::new(n), &["gb", "gbc", "gba"]));
    let file = zip.by_name(&name.ok_or("In dit zipbestand zit geen spel voor deze console")?).map_err(|e| bad(&e))?;
    let mut rom = Vec::new();
    file.take(MAX_ROM).read_to_end(&mut rom).map_err(|e| bad(&e))?;
    Ok(rom)
}

/// Zet de 15-bits kleuren van een kern om naar RGBA.
pub struct Colors(Vec<[u8; 4]>);

impl Colors {
    /// `washed` bootst het fletse scherm van de Game Boy Color na; spellen zijn daarop gekleurd.
    pub fn new(washed: bool) -> Self {
        Self((0..1u32 << 15).map(|c| {
            let [r, g, b] = [c & 31, c >> 5 & 31, c >> 10 & 31];
            if washed {
                let mix = |v: u32| (v.min(960) >> 2) as u8;
                [mix(r * 26 + g * 4 + b * 2) , mix(g * 24 + b * 8), mix(r * 6 + g * 4 + b * 22), 255].map(|v| if v == 240 { 255 } else { v })
            } else {
                let full = |v: u32| (v << 3 | v >> 2) as u8;
                [full(r), full(g), full(b), 255]
            }
        }).collect())
    }

    pub fn convert(&self, screen: &[u16]) -> Vec<u8> {
        screen.iter().flat_map(|c| self.0[*c as usize & 0x7FFF]).collect()
    }
}
