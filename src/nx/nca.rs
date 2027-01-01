//! Leest de versleutelde pakketten (NCA) van de Switch met de keys van de gebruiker.
//! Wij leveren zelf geen enkele key; zonder het eigen bestand van de gebruiker werkt dit niet.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes128;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex};

type Block = [u8; 16];

/// Inhoud van `prod.keys`. Toont zijn inhoud bewust nooit, ook niet in een logboek.
pub struct Keys(HashMap<String, Vec<u8>>);

impl fmt::Debug for Keys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keys({})", self.0.len())
    }
}

impl Keys {
    pub fn parse(text: &str) -> Self {
        let line = |l: &str| {
            let (name, value) = l.split_once(['=', ','])?;
            let value = value.trim();
            if value.is_empty() || !value.is_ascii() || value.len() % 2 != 0 {
                return None;
            }
            let bytes = (0..value.len()).step_by(2).map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok()).collect::<Option<_>>()?;
            Some((name.trim().to_lowercase(), bytes))
        };
        Self(text.lines().filter_map(line).collect())
    }

    /// Neemt ook de regels van `title.keys` op: per spel een eigen key, op naam van het recht.
    pub fn add(&mut self, text: &str) {
        for (name, value) in Self::parse(text).0 {
            self.0.entry(name).or_insert(value);
        }
    }

    fn get<const N: usize>(&self, name: &str) -> Option<[u8; N]> {
        self.0.get(name)?.as_slice().try_into().ok()
    }

    /// De key waarmee elk pakket begint; zonder deze is het bestand onbruikbaar.
    pub fn usable(&self) -> bool {
        self.get::<32>("header_key").is_some()
    }

    /// Nieuwste generatie waarvoor een hoofdkey aanwezig is.
    pub fn newest(&self) -> Option<u8> {
        (0..=0xFF).rev().find(|n| self.0.contains_key(&format!("master_key_{n:02x}")))
    }
}

fn decrypt(cipher: &Aes128, block: &mut Block) {
    let mut b = Array::from(*block);
    cipher.decrypt_block(&mut b);
    *block = b.into();
}

fn encrypt(cipher: &Aes128, block: &mut Block) {
    let mut b = Array::from(*block);
    cipher.encrypt_block(&mut b);
    *block = b.into();
}

fn xor(a: &mut Block, b: &Block) {
    a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
}

/// AES-XTS. Nintendo telt de sectoren big-endian, anders dan de standaard.
fn xts_decrypt(key: &[u8; 32], first_sector: u64, sector_size: usize, data: &mut [u8]) {
    let half = |at: usize| Aes128::new(&Array::from(<Block>::try_from(&key[at..at + 16]).unwrap()));
    let (cipher, tweaker) = (half(0), half(16));
    for (i, sector) in data.chunks_mut(sector_size).enumerate() {
        let mut tweak = ((first_sector + i as u64) as u128).to_be_bytes();
        encrypt(&tweaker, &mut tweak);
        for block in sector.as_chunks_mut::<16>().0 {
            xor(block, &tweak);
            decrypt(&cipher, block);
            xor(block, &tweak);
            let t = u128::from_le_bytes(tweak);
            tweak = (t << 1 ^ if t >> 127 == 1 { 0x87 } else { 0 }).to_le_bytes();
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Error {
    /// Verkeerde keys, of geen NCA.
    Unreadable,
    /// Deze generatie ontbreekt in de keys.
    MissingKey(u8),
    Damaged,
    /// De key die alleen bij dit spel hoort ontbreekt.
    MissingTitleKey,
    Unsupported(&'static str),
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unreadable => f.write_str("niet te openen met deze keys"),
            Error::MissingKey(n) => write!(f, "de keys zijn te oud: generatie {n} ontbreekt"),
            Error::Damaged => f.write_str("bestand is beschadigd"),
            Error::MissingTitleKey => f.write_str("de key van dit spel ontbreekt: er zit geen bruikbaar ticket (.tik) in, en title.keys kent hem niet"),
            Error::Unsupported(what) => f.write_str(what),
            Error::Io(e) => write!(f, "bestand is niet leesbaar: {e}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof { Error::Damaged } else { Error::Io(e.to_string()) }
    }
}

const HEADER: usize = 0xC00;
const UNIT: u64 = 0x200;
/// Grootste bestand dat we in één keer uit een pakket halen.
const MAX_FILE: u64 = 16 << 20;

/// Iets waar je op elke plek uit kunt lezen, zonder het eerst helemaal in het geheugen te zetten.
pub trait Source: Send + Sync {
    /// Vult `out` helemaal, of geeft een fout.
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()>;
    fn size(&self) -> u64;

    fn bytes(&self, at: u64, size: u64) -> Result<Vec<u8>, Error> {
        // Eerst kijken of het past, zodat een kapot bestand nooit om gigabytes geheugen vraagt.
        if at.checked_add(size).is_none_or(|end| end > self.size()) {
            return Err(Error::Damaged);
        }
        let mut out = vec![0; size as usize];
        self.read_at(at, &mut out)?;
        Ok(out)
    }
}

impl Source for Vec<u8> {
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        let from = usize::try_from(at).ok().and_then(|at| self.get(at..at.checked_add(out.len())?));
        out.copy_from_slice(from.ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
    fn size(&self) -> u64 {
        self.len() as u64
    }
}

struct Disk {
    file: Mutex<File>,
    size: u64,
}

impl Source for Disk {
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        let mut file = self.file.lock().unwrap();
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(out)
    }
    fn size(&self) -> u64 {
        self.size
    }
}

pub fn from_file(file: File) -> io::Result<Arc<dyn Source>> {
    let size = file.metadata()?.len();
    Ok(Arc::new(Disk { file: Mutex::new(file), size }))
}

/// Een stuk van iets groters.
struct Part {
    source: Arc<dyn Source>,
    start: u64,
    size: u64,
}

impl Source for Part {
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        if at.checked_add(out.len() as u64).is_none_or(|end| end > self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.source.read_at(self.start + at, out)
    }
    fn size(&self) -> u64 {
        self.size
    }
}

fn part(source: &Arc<dyn Source>, start: u64, size: u64) -> Result<Arc<dyn Source>, Error> {
    if start.checked_add(size).is_none_or(|end| end > source.size()) {
        return Err(Error::Damaged);
    }
    Ok(Arc::new(Part { source: source.clone(), start, size }))
}

/// Ontsleutelt tijdens het lezen (AES-CTR); de teller volgt uit de plek in het pakket.
struct Ctr {
    source: Arc<dyn Source>,
    cipher: Aes128,
    upper: [u8; 8],
}

impl Ctr {
    fn apply(&self, first: u64, data: &mut [u8]) {
        const BATCH: usize = 64;
        for (n, part) in data.chunks_mut(BATCH * 16).enumerate() {
            let mut pads = [Array::from([0; 16]); BATCH];
            let pads = &mut pads[..part.len().div_ceil(16)];
            for (i, pad) in pads.iter_mut().enumerate() {
                pad[..8].copy_from_slice(&self.upper);
                pad[8..].copy_from_slice(&(first + (n * BATCH + i) as u64).to_be_bytes());
            }
            self.cipher.encrypt_blocks(pads);
            part.iter_mut().zip(pads.iter().flatten()).for_each(|(d, p)| *d ^= p);
        }
    }
}

impl Source for Ctr {
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        // Een stukje tot de eerste hele blokgrens, dan de rest in één keer.
        let skip = (at % 16) as usize;
        let head = if skip == 0 { 0 } else { (16 - skip).min(out.len()) };
        self.source.read_at(at, out)?;
        let (first, rest) = out.split_at_mut(head);
        if head > 0 {
            let mut block = [0; 16];
            block[skip..skip + head].copy_from_slice(first);
            self.apply(at / 16, &mut block);
            first.copy_from_slice(&block[skip..skip + head]);
        }
        self.apply((at + head as u64) / 16, rest);
        Ok(())
    }
    fn size(&self) -> u64 {
        self.source.size()
    }
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or(Error::Damaged)
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, Error> {
    b.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or(Error::Damaged)
}

/// Waaruit een deel van een pakket bestaat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Layout {
    /// Map met bestanden (RomFS).
    RomFs,
    /// Eenvoudige lijst bestanden (PFS0).
    Files,
}

pub struct Nca {
    source: Arc<dyn Source>,
    header: Vec<u8>,
}

impl Nca {
    pub fn open(source: Arc<dyn Source>, keys: &Keys) -> Result<Self, Error> {
        let key = keys.get("header_key").ok_or(Error::Unreadable)?;
        let mut header = source.bytes(0, HEADER as u64)?;
        xts_decrypt(&key, 0, UNIT as usize, &mut header);
        if &header[0x200..0x204] != b"NCA3" {
            return Err(Error::Unreadable);
        }
        Ok(Self { source, header })
    }

    pub fn program_id(&self) -> u64 {
        u64_at(&self.header, 0x210).unwrap()
    }
    /// 0 programma, 1 beschrijving, 2 bediening, 3 handleiding, 4 en 5 gegevens.
    pub fn content(&self) -> u8 {
        self.header[0x205]
    }
    fn generation(&self) -> u8 {
        self.header[0x206].max(self.header[0x220]).saturating_sub(1)
    }
    /// Naam van het ticket dat nodig is; leeg als de key in het pakket zelf zit.
    fn rights(&self) -> Option<String> {
        let id = &self.header[0x230..0x240];
        id.iter().any(|b| *b != 0).then(|| id.iter().map(|b| format!("{b:02x}")).collect())
    }

    fn section_key(&self, keys: &Keys, tickets: &Files) -> Result<Block, Error> {
        let generation = self.generation();
        let Some(rights) = self.rights() else {
            let kind = ["application", "ocean", "system"].get(self.header[0x207] as usize).ok_or(Error::Damaged)?;
            let area = keys.get(&format!("key_area_key_{kind}_{generation:02x}")).ok_or(Error::MissingKey(generation))?;
            let mut key: Block = self.header[0x320..0x330].try_into().unwrap();
            decrypt(&Aes128::new(&Array::from(area)), &mut key);
            return Ok(key);
        };
        let name = format!("{rights}.tik");
        let ticket = tickets.iter().find(|(n, _)| n.eq_ignore_ascii_case(&name)).map(|(_, t)| title_key(&**t));
        let mut key = match ticket {
            Some(Ok(key)) => key,
            _ => keys.get(&rights).ok_or(Error::MissingTitleKey)?,
        };
        let outer = keys.get(&format!("titlekek_{generation:02x}")).ok_or(Error::MissingKey(generation))?;
        decrypt(&Aes128::new(&Array::from(outer)), &mut key);
        Ok(key)
    }

    /// De kop van deel `index`, als dat deel bestaat.
    fn section(&self, index: usize) -> Result<Option<&[u8]>, Error> {
        if index >= 4 || u32_at(&self.header, 0x244 + index * 0x10)? == 0 {
            return Ok(None);
        }
        let fs = &self.header[0x400 + index * 0x200..][..0x200];
        if Sha256::digest(fs)[..] != self.header[0x280 + index * 0x20..][..0x20] {
            return Err(Error::Damaged);
        }
        Ok(Some(fs))
    }

    /// Een update bevat alleen wat er veranderd is en werkt niet zonder het spel zelf.
    pub fn is_update(&self) -> bool {
        (0..4).any(|i| matches!(self.section(i), Ok(Some(fs)) if fs[4] == 4))
    }

    /// Het eerste deel met deze indeling, klaar om te lezen. `tickets` zijn de bestanden ernaast.
    pub fn content_of(&self, layout: Layout, keys: &Keys, tickets: &Files) -> Result<Option<Arc<dyn Source>>, Error> {
        for index in 0..4 {
            let Some(fs) = self.section(index)? else { continue };
            // Alleen de laatste laag bevat de bestanden, de andere zijn controlegetallen.
            let (start, size) = match (fs[2], fs[3]) {
                (0, 3) if layout == Layout::RomFs && &fs[8..12] == b"IVFC" => (u64_at(fs, 0x90)?, u64_at(fs, 0x98)?),
                (1, 2) if layout == Layout::Files => (u64_at(fs, 0x40)?, u64_at(fs, 0x48)?),
                _ => continue,
            };
            if u64_at(fs, 0x150)? != 0 {
                return Err(Error::Unsupported("dit pakket laat lege stukken weg (sparse); dat kan onze kern nog niet lezen"));
            }
            if u64_at(fs, 0x180)? != 0 {
                return Err(Error::Unsupported("dit pakket is gecomprimeerd; dat kan onze kern nog niet lezen"));
            }
            let base = u32_at(&self.header, 0x240 + index * 0x10)? as u64 * UNIT;
            let source = match fs[4] {
                1 => self.source.clone(),
                3 => {
                    let mut upper: [u8; 8] = fs[0x140..0x148].try_into().unwrap();
                    upper.reverse();
                    let cipher = Aes128::new(&Array::from(self.section_key(keys, tickets)?));
                    Arc::new(Ctr { source: self.source.clone(), cipher, upper })
                }
                4 => return Err(Error::Unsupported("dit is een update, geen heel spel")),
                _ => return Err(Error::Unsupported("dit pakket is op een onbekende manier versleuteld")),
            };
            return part(&source, base.checked_add(start).ok_or(Error::Damaged)?, size).map(Some);
        }
        Ok(None)
    }

    /// Leest het eerste bestand uit de RomFS waarvan de naam voldoet.
    pub fn romfs_file(&self, keys: &Keys, wanted: impl Fn(&str) -> bool) -> Result<Vec<u8>, Error> {
        let data = self.content_of(Layout::RomFs, keys, &Files::new())?.ok_or(Error::Damaged)?;
        romfs_file(&*data, wanted)
    }
}

pub fn romfs_file(data: &dyn Source, wanted: impl Fn(&str) -> bool) -> Result<Vec<u8>, Error> {
    let small = |at: u64, size: u64| if size > MAX_FILE { Err(Error::Damaged) } else { data.bytes(at, size) };
    let head = small(0, 0x50)?;
    if u64_at(&head, 0)? != 0x50 {
        return Err(Error::Damaged);
    }
    let table = small(u64_at(&head, 0x38)?, u64_at(&head, 0x40)?)?;
    let mut at = 0;
    while at < table.len() {
        let length = u32_at(&table, at + 0x1C)? as usize;
        let name = table.get(at + 0x20..at + 0x20 + length).ok_or(Error::Damaged)?;
        if std::str::from_utf8(name).is_ok_and(&wanted) {
            let offset = u64_at(&head, 0x48)?.checked_add(u64_at(&table, at + 8)?).ok_or(Error::Damaged)?;
            return small(offset, u64_at(&table, at + 0x10)?);
        }
        at += (0x20 + length).next_multiple_of(4);
    }
    Err(Error::Damaged)
}

/// De nog versleutelde key uit een ticket.
fn title_key(ticket: &dyn Source) -> Result<Block, Error> {
    // Hoe lang de handtekening is hangt af van het soort.
    let body = match u32_at(&ticket.bytes(0, 4)?, 0)? {
        0x1_0000 | 0x1_0003 => 0x240,
        0x1_0001 | 0x1_0004 => 0x140,
        0x1_0002 | 0x1_0005 => 0x80,
        _ => return Err(Error::Damaged),
    };
    const COMMON: u8 = 0;
    if ticket.bytes(body + 0x141, 1)?[0] != COMMON {
        return Err(Error::Unsupported("het ticket hoort bij één bepaalde console"));
    }
    Ok(ticket.bytes(body + 0x40, 16)?.try_into().unwrap())
}

/// Bestanden uit een pakket, met hun naam.
pub type Files = Vec<(String, Arc<dyn Source>)>;

/// Inhoud van een NSP (PFS0) of een deel van een XCI (HFS0).
pub fn listing(source: &Arc<dyn Source>, base: u64) -> Result<Files, Error> {
    let head = source.bytes(base, 0x10)?;
    let entry = match &head[..4] {
        b"PFS0" => 0x18,
        b"HFS0" => 0x40,
        _ => return Err(Error::Unreadable),
    };
    let (count, names) = (u32_at(&head, 4)? as usize, u32_at(&head, 8)? as usize);
    if count > 0x4000 || names > 1 << 20 {
        return Err(Error::Damaged);
    }
    let table = source.bytes(base + 0x10, (count * entry + names) as u64)?;
    let (entries, names) = table.split_at(count * entry);
    let data = base + 0x10 + table.len() as u64;
    let one = |e: &[u8]| {
        let name = names.get(u32_at(e, 0x10)? as usize..).ok_or(Error::Damaged)?;
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        let at = data.checked_add(u64_at(e, 0)?).ok_or(Error::Damaged)?;
        Ok((String::from_utf8_lossy(name).into_owned(), part(source, at, u64_at(e, 8)?)?))
    };
    entries.chunks(entry).map(one).collect()
}

/// De bestanden in een .nsp of .xci.
pub fn game_files(source: &Arc<dyn Source>) -> Result<Files, Error> {
    let head = source.bytes(0, 0x138.min(source.size()))?;
    if head.get(0x100..0x104) != Some(b"HEAD") {
        return listing(source, 0);
    }
    let root = listing(source, u64_at(&head, 0x130)?)?;
    let secure = root.iter().find(|(name, ..)| name == "secure").ok_or(Error::Damaged)?;
    listing(&secure.1, 0)
}

/// Het pictogram (JPEG) uit een .nsp of .xci, met de keys van de gebruiker.
pub fn game_icon(source: Arc<dyn Source>, keys: &Keys) -> Result<Vec<u8>, Error> {
    const CONTROL: u8 = 2;
    let mut problem = Error::Damaged;
    for (_, file) in game_files(&source)?.into_iter().filter(|(name, _)| name.ends_with(".nca")) {
        match Nca::open(file, keys) {
            Ok(nca) if nca.content() == CONTROL => {
                return nca
                    .romfs_file(keys, |n| n == "icon_AmericanEnglish.dat" || n == "icon_BritishEnglish.dat")
                    .or_else(|_| nca.romfs_file(keys, |n| n.starts_with("icon_")));
            }
            Ok(_) => {}
            Err(e) => problem = e,
        }
    }
    Err(problem)
}

const SYSTEM_VERSION: u64 = 0x0100_0000_0000_0809;

/// Versie van de firmware ("17.0.0"), als dit het pakket is waar die in staat.
pub fn firmware_version(file: Arc<dyn Source>, keys: &Keys) -> Result<Option<String>, Error> {
    let nca = Nca::open(file, keys)?;
    if nca.program_id() != SYSTEM_VERSION || !matches!(nca.content(), 4 | 5) {
        return Ok(None);
    }
    let data = nca.romfs_file(keys, |n| n == "file")?;
    let text = data.get(0x68..0x80).ok_or(Error::Damaged)?;
    let text: String = text.iter().take_while(|b| **b != 0).map(|b| *b as char).collect();
    if text.is_empty() || !text.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return Err(Error::Damaged);
    }
    Ok(Some(text))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn hold(data: &[u8]) -> Arc<dyn Source> {
        Arc::new(data.to_vec())
    }

    /// Verzonnen keys, alleen voor de test.
    pub const TEST_KEYS: &str = "; eigen keys\nheader_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\ntitlekek_10 = 66666666666666666666666666666666\nkey_area_key_system_10 = 202122232425262728292a2b2c2d2e2f\nmaster_key_10=00000000000000000000000000000001\nkapot = xyz\n";

    fn xts_encrypt(key: &[u8; 32], data: &mut [u8]) {
        let (cipher, tweaker) = (Aes128::new_from_slice(&key[..16]).unwrap(), Aes128::new_from_slice(&key[16..]).unwrap());
        for (i, sector) in data.chunks_mut(0x200).enumerate() {
            let mut tweak = (i as u128).to_be_bytes();
            encrypt(&tweaker, &mut tweak);
            for block in sector.as_chunks_mut::<16>().0 {
                xor(block, &tweak);
                encrypt(&cipher, block);
                xor(block, &tweak);
                let t = u128::from_le_bytes(tweak);
                tweak = (t << 1 ^ if t >> 127 == 1 { 0x87 } else { 0 }).to_le_bytes();
            }
        }
    }

    /// Een nagemaakt versiepakket volgens de beschreven indeling, met verzonnen keys.
    pub fn version_nca(version: &str, generation: u8) -> Vec<u8> {
        let mut file = [0; 0x100];
        file[0x68..0x68 + version.len()].copy_from_slice(version.as_bytes());
        nca(4, "file", &file, generation)
    }

    fn nca(content: u8, name: &str, data: &[u8], generation: u8) -> Vec<u8> {
        seal(content, SYSTEM_VERSION, generation, None, &[(Layout::RomFs, romfs(name, data))])
    }

    pub fn romfs(name: &str, data: &[u8]) -> Vec<u8> {
        let mut romfs = vec![0; (0x100 + data.len()).next_multiple_of(16)];
        let mut put = |at: usize, v: &[u8]| romfs[at..at + v.len()].copy_from_slice(v);
        for (at, v) in [(0, 0x50u64), (0x38, 0x50), (0x40, 0x20 + name.len().next_multiple_of(4) as u64), (0x48, 0x100), (0x50 + 8, 0), (0x50 + 16, data.len() as u64)] {
            put(at, &v.to_le_bytes());
        }
        put(0x50 + 0x1C, &(name.len() as u32).to_le_bytes());
        put(0x50 + 0x20, name.as_bytes());
        put(0x100, data);
        romfs
    }

    /// Het ticket bij `seal` met een eigen key.
    pub fn ticket(key: [u8; 16], personal: bool) -> Vec<u8> {
        let mut ticket = vec![0; 0x2C0];
        ticket[..4].copy_from_slice(&0x1_0004u32.to_le_bytes());
        ticket[0x180..0x190].copy_from_slice(&key);
        ticket[0x140 + 0x141] = personal as u8;
        ticket
    }

    /// Maakt een pakket volgens de beschreven indeling. `title` is de (versleutelde) key uit een
    /// ticket en de naam van het recht; anders zit de key in het pakket zelf.
    pub fn seal(content: u8, id: u64, generation: u8, title: Option<([u8; 16], [u8; 16])>, sections: &[(Layout, Vec<u8>)]) -> Vec<u8> {
        let mut section_key = [0x55; 16];
        if let Some((key, _)) = title {
            section_key = key;
            decrypt(&Aes128::new(&Array::from([0x66; 16])), &mut section_key);
        }
        let cipher = Aes128::new(&Array::from(section_key));
        let (mut head, mut body) = (vec![0; HEADER], Vec::new());
        let level = 0x200u64;
        for (n, (layout, data)) in sections.iter().enumerate() {
            let start = HEADER + body.len();
            let mut data = data.clone();
            data.resize(data.len().next_multiple_of(0x200), 0);
            for (i, block) in data.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                let mut pad = [8, 7, 6, 5, 4, 3, 2, 1 + n as u8, 0, 0, 0, 0, 0, 0, 0, 0];
                pad[8..].copy_from_slice(&((start as u64 + level) / 16 + i as u64).to_be_bytes());
                encrypt(&cipher, &mut pad);
                xor(block, &pad);
            }
            let fs = 0x400 + n * 0x200;
            let mut put = |at: usize, v: &[u8]| head[at..at + v.len()].copy_from_slice(v);
            let place = match layout {
                Layout::RomFs => {
                    put(fs + 2, &[0, 3, 3]);
                    put(fs + 8, b"IVFC");
                    0x90
                }
                Layout::Files => {
                    put(fs + 2, &[1, 2, 3]);
                    0x40
                }
            };
            put(fs + place, &level.to_le_bytes());
            put(fs + place + 8, &(data.len() as u64).to_le_bytes());
            put(fs + 0x140, &[1 + n as u8, 2, 3, 4, 5, 6, 7, 8]);
            body.extend(vec![0; level as usize]);
            body.extend(data);
            put(0x240 + n * 0x10, &(start as u32 / 0x200).to_le_bytes());
            put(0x244 + n * 0x10, &((HEADER + body.len()) as u32 / 0x200).to_le_bytes());
            let hash = Sha256::digest(&head[fs..fs + 0x200]);
            head[0x280 + n * 0x20..][..0x20].copy_from_slice(&hash);
        }
        let mut put = |at: usize, v: &[u8]| head[at..at + v.len()].copy_from_slice(v);
        put(0x200, b"NCA3");
        put(0x205, &[content, 2, 2]);
        put(0x210, &id.to_le_bytes());
        put(0x220, &[generation + 1]);
        if let Some((_, rights)) = title {
            put(0x230, &rights);
        }
        let mut area = section_key;
        encrypt(&Aes128::new(&Array::from(std::array::from_fn(|i| 0x20 + i as u8))), &mut area);
        put(0x320, &area);
        xts_encrypt(&std::array::from_fn(|i| i as u8), &mut head);
        head.extend(body);
        head
    }

    /// Verpakt bestanden als NSP (PFS0) of als deel van een XCI (HFS0).
    pub fn pack(magic: &[u8; 4], entry: usize, files: &[(&str, &[u8])]) -> Vec<u8> {
        let names = files.iter().map(|(n, _)| format!("{n}\0")).collect::<String>();
        let mut out = magic.to_vec();
        out.extend([files.len() as u32, names.len() as u32, 0].map(u32::to_le_bytes).concat());
        let (mut data, mut name) = (0u64, 0u32);
        for (n, d) in files {
            let mut e = [data, d.len() as u64].map(u64::to_le_bytes).concat();
            e.extend(name.to_le_bytes());
            e.resize(entry, 0);
            out.extend(e);
            (data, name) = (data + d.len() as u64, name + n.len() as u32 + 1);
        }
        out.extend(names.as_bytes());
        files.iter().for_each(|(_, d)| out.extend(*d));
        out
    }

    pub fn cartridge(secure: &[u8]) -> Vec<u8> {
        let mut xci = vec![0; 0x200];
        xci[0x100..0x104].copy_from_slice(b"HEAD");
        xci[0x130..0x138].copy_from_slice(&0x200u64.to_le_bytes());
        xci.extend(pack(b"HFS0", 0x40, &[("update", b""), ("secure", secure)]));
        xci
    }

    #[test]
    fn finds_icon_in_nsp_and_xci() {
        let keys = Keys::parse(TEST_KEYS);
        let control = nca(2, "icon_AmericanEnglish.dat", b"plaatje!", 0x10);
        let other = version_nca("1.0", 0x10);
        let files: [(&str, &[u8]); 3] = [("a.tik", b"x"), ("b.nca", &other), ("c.nca", &control)];
        let nsp = pack(b"PFS0", 0x18, &files);
        assert_eq!(game_icon(hold(&nsp), &keys), Ok(b"plaatje!".to_vec()));
        let secure = pack(b"HFS0", 0x40, &files);
        let xci = cartridge(&secure);
        assert_eq!(game_icon(hold(&xci), &keys), Ok(b"plaatje!".to_vec()));
        for (i, good) in [&nsp, &xci].into_iter().enumerate() {
            for at in (0..good.len()).step_by(7 + i) {
                let mut bad = good.to_vec();
                bad[at] ^= 0xA5;
                let _ = game_icon(hold(&bad), &keys);
                let _ = game_icon(hold(&good[..at]), &keys);
            }
        }
    }

    #[test]
    fn xts_matches_ieee_vectors() {
        // IEEE 1619-2007, vector 1 en 4 (sector 0, waar de telrichting niet uitmaakt).
        let hex = |s: &str| (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect::<Vec<_>>();
        let mut data = hex("917cf69ebd68b2ec9b9fe9a3eadda692cd43d2f59598ed858c02c2652fbf922e");
        xts_decrypt(&[0; 32], 0, 512, &mut data);
        assert_eq!(data, [0; 32]);
        let key = hex("2718281828459045235360287471352631415926535897932384626433832795");
        let mut data = hex("27a7479befa1d476489f308cd4cfa6e2a96e4bbe3208ff25287dd3819616e89c");
        xts_decrypt(&key.try_into().unwrap(), 0, 512, &mut data);
        assert_eq!(data, (0..32).collect::<Vec<u8>>());
    }

    #[test]
    fn reads_version_and_explains_problems() {
        let keys = Keys::parse(TEST_KEYS);
        assert!(keys.usable() && keys.newest() == Some(0x10));
        assert_eq!(format!("{keys:?}"), "Keys(4)");
        let open = |data: Vec<u8>, keys: &Keys| firmware_version(hold(&data), keys);
        assert_eq!(open(version_nca("17.0.1", 0x10), &keys), Ok(Some("17.0.1".into())));
        assert_eq!(open(version_nca("18.0.0", 0x11), &keys), Err(Error::MissingKey(0x11)));
        let other = Keys::parse(&TEST_KEYS.replace("0001020304", "ff01020304"));
        assert_eq!(open(version_nca("17.0.1", 0x10), &other), Err(Error::Unreadable));
        let good = version_nca("17.0.1", 0x10);
        for cut in (0..good.len() - 0x100).step_by(97) {
            assert!(open(good[..cut].to_vec(), &keys).is_err());
        }
        // Willekeurige schade mag nooit tot vastlopen leiden.
        for at in (0..good.len()).step_by(5) {
            let mut bad = good.clone();
            bad[at] ^= 0x91;
            let _ = open(bad, &keys);
        }
    }
}
