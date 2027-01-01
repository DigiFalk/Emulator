//! Leest de versleutelde pakketten (NCA) van de Switch met de keys van de gebruiker.
//! Wij leveren zelf geen enkele key; zonder het eigen bestand van de gebruiker werkt dit niet.

use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes128;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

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
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unreadable => f.write_str("niet te openen met deze keys"),
            Error::MissingKey(n) => write!(f, "de keys zijn te oud: generatie {n} ontbreekt"),
            Error::Damaged => f.write_str("bestand is beschadigd"),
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

pub struct Nca<F> {
    file: F,
    header: Vec<u8>,
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).ok_or(Error::Damaged)
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, Error> {
    b.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).ok_or(Error::Damaged)
}

impl<F: Read + Seek> Nca<F> {
    pub fn open(mut file: F, keys: &Keys) -> Result<Self, Error> {
        let key = keys.get("header_key").ok_or(Error::Unreadable)?;
        let mut header = vec![0; HEADER];
        file.read_exact(&mut header)?;
        xts_decrypt(&key, 0, UNIT as usize, &mut header);
        if &header[0x200..0x204] != b"NCA3" {
            return Err(Error::Unreadable);
        }
        Ok(Self { file, header })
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

    fn section_key(&self, keys: &Keys) -> Result<Block, Error> {
        let kind = ["application", "ocean", "system"].get(self.header[0x207] as usize).ok_or(Error::Damaged)?;
        let generation = self.generation();
        let area = keys.get(&format!("key_area_key_{kind}_{generation:02x}")).ok_or(Error::MissingKey(generation))?;
        let mut key: Block = self.header[0x320..0x330].try_into().unwrap();
        decrypt(&Aes128::new(&Array::from(area)), &mut key);
        Ok(key)
    }

    /// Leest het eerste bestand uit het eerste RomFS-deel waarvan de naam voldoet.
    pub fn romfs_file(&mut self, keys: &Keys, wanted: impl Fn(&str) -> bool) -> Result<Vec<u8>, Error> {
        let fs: Vec<u8> = self.header[0x400..0x600].to_vec();
        if Sha256::digest(&fs)[..] != self.header[0x280..0x2A0] {
            return Err(Error::Damaged);
        }
        const CTR: u8 = 3;
        if fs[2] != 0 || &fs[8..12] != b"IVFC" || fs[4] != CTR {
            return Err(Error::Damaged);
        }
        let cipher = Aes128::new(&Array::from(self.section_key(keys)?));
        let start = u32_at(&self.header, 0x240)? as u64 * UNIT;
        // Alleen de laatste laag bevat de bestanden, de andere zijn controlegetallen.
        let base = start.checked_add(u64_at(&fs, 0x90)?).ok_or(Error::Damaged)?;
        let mut upper: [u8; 8] = fs[0x140..0x148].try_into().unwrap();
        upper.reverse();
        let mut read = |offset: u64, size: u64| -> Result<Vec<u8>, Error> {
            if size > MAX_FILE {
                return Err(Error::Damaged);
            }
            let at = base.checked_add(offset).ok_or(Error::Damaged)?;
            let skip = (at % 16) as usize;
            let mut data = vec![0; (skip + size as usize).next_multiple_of(16)];
            self.file.seek(SeekFrom::Start(at - skip as u64))?;
            self.file.read_exact(&mut data)?;
            for (i, block) in data.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                let mut pad = [0; 16];
                pad[..8].copy_from_slice(&upper);
                pad[8..].copy_from_slice(&(at / 16 + i as u64).to_be_bytes());
                encrypt(&cipher, &mut pad);
                xor(block, &pad);
            }
            Ok(data[skip..skip + size as usize].to_vec())
        };
        let head = read(0, 0x50)?;
        if u64_at(&head, 0)? != 0x50 {
            return Err(Error::Damaged);
        }
        let table = read(u64_at(&head, 0x38)?, u64_at(&head, 0x40)?)?;
        let mut at = 0;
        while at < table.len() {
            let length = u32_at(&table, at + 0x1C)? as usize;
            let name = table.get(at + 0x20..at + 0x20 + length).ok_or(Error::Damaged)?;
            if std::str::from_utf8(name).is_ok_and(&wanted) {
                let offset = u64_at(&head, 0x48)?.checked_add(u64_at(&table, at + 8)?).ok_or(Error::Damaged)?;
                return read(offset, u64_at(&table, at + 0x10)?);
            }
            at += (0x20 + length).next_multiple_of(4);
        }
        Err(Error::Damaged)
    }
}

/// Een stuk van een groter bestand, alsof het een los bestand is.
struct Part<'a, F> {
    file: &'a mut F,
    start: u64,
    size: u64,
    at: u64,
}

impl<F: Read + Seek> Read for Part<'_, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let left = self.size.saturating_sub(self.at).min(buffer.len() as u64) as usize;
        self.file.seek(SeekFrom::Start(self.start.checked_add(self.at).ok_or(io::ErrorKind::InvalidInput)?))?;
        let n = self.file.read(&mut buffer[..left])?;
        self.at += n as u64;
        Ok(n)
    }
}

impl<F: Read + Seek> Seek for Part<'_, F> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(at) = to else { return Err(io::ErrorKind::Unsupported.into()) };
        self.at = at;
        Ok(at)
    }
}

/// Inhoud van een NSP (PFS0) of een deel van een XCI (HFS0): naam, plek en grootte.
fn listing(file: &mut (impl Read + Seek), base: u64) -> Result<Vec<(String, u64, u64)>, Error> {
    let mut head = [0; 0x10];
    file.seek(SeekFrom::Start(base))?;
    file.read_exact(&mut head)?;
    let entry = match &head[..4] {
        b"PFS0" => 0x18,
        b"HFS0" => 0x40,
        _ => return Err(Error::Unreadable),
    };
    let (count, names) = (u32_at(&head, 4)? as usize, u32_at(&head, 8)? as usize);
    if count > 0x4000 || names > 1 << 20 {
        return Err(Error::Damaged);
    }
    let mut table = vec![0; count * entry + names];
    file.read_exact(&mut table)?;
    let (entries, names) = table.split_at(count * entry);
    let data = base + 0x10 + table.len() as u64;
    let one = |e: &[u8]| {
        let name = names.get(u32_at(e, 0x10)? as usize..).ok_or(Error::Damaged)?;
        let name = name.split(|b| *b == 0).next().unwrap_or_default();
        let at = data.checked_add(u64_at(e, 0)?).ok_or(Error::Damaged)?;
        Ok((String::from_utf8_lossy(name).into_owned(), at, u64_at(e, 8)?))
    };
    entries.chunks(entry).map(one).collect()
}

/// Het pictogram (JPEG) uit een .nsp of .xci, met de keys van de gebruiker.
pub fn game_icon<F: Read + Seek>(mut file: F, keys: &Keys) -> Result<Vec<u8>, Error> {
    let mut head = [0; 0x138];
    file.read_exact(&mut head)?;
    let files = if &head[0x100..0x104] == b"HEAD" {
        let root = listing(&mut file, u64_at(&head, 0x130)?)?;
        let secure = root.iter().find(|(name, ..)| name == "secure").ok_or(Error::Damaged)?.1;
        listing(&mut file, secure)?
    } else {
        listing(&mut file, 0)?
    };
    const CONTROL: u8 = 2;
    let mut problem = Error::Damaged;
    for (_, start, size) in files.into_iter().filter(|(name, ..)| name.ends_with(".nca")) {
        match Nca::open(Part { file: &mut file, start, size, at: 0 }, keys) {
            Ok(mut nca) if nca.content() == CONTROL => {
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
pub fn firmware_version<F: Read + Seek>(file: F, keys: &Keys) -> Result<Option<String>, Error> {
    let mut nca = Nca::open(file, keys)?;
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
    use std::io::Cursor;

    /// Verzonnen keys, alleen voor de test.
    pub const TEST_KEYS: &str = "; eigen keys\nheader_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\nkey_area_key_system_10 = 202122232425262728292a2b2c2d2e2f\nmaster_key_10=00000000000000000000000000000001\nkapot = xyz\n";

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
        let mut romfs = vec![0; (0x100 + data.len()).next_multiple_of(16)];
        let mut put = |at: usize, v: &[u8]| romfs[at..at + v.len()].copy_from_slice(v);
        for (at, v) in [(0, 0x50u64), (0x38, 0x50), (0x40, 0x20 + name.len().next_multiple_of(4) as u64), (0x48, 0x100), (0x50 + 8, 0), (0x50 + 16, data.len() as u64)] {
            put(at, &v.to_le_bytes());
        }
        put(0x50 + 0x1C, &(name.len() as u32).to_le_bytes());
        put(0x50 + 0x20, name.as_bytes());
        put(0x100, data);
        let section_key = [0x55; 16];
        let counter = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let cipher = Aes128::new(&Array::from(section_key));
        let (start, level) = (HEADER as u64, 0x200);
        for (i, block) in romfs.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let mut pad = [8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0];
            pad[8..].copy_from_slice(&((start + level) / 16 + i as u64).to_be_bytes());
            encrypt(&cipher, &mut pad);
            xor(block, &pad);
        }

        let mut head = vec![0; HEADER];
        let mut put = |at: usize, v: &[u8]| head[at..at + v.len()].copy_from_slice(v);
        put(0x400 + 4, &[3]);
        put(0x408, b"IVFC");
        put(0x490, &level.to_le_bytes());
        put(0x540, &counter);
        put(0x200, b"NCA3");
        put(0x205, &[content, 2, 2]);
        put(0x210, &SYSTEM_VERSION.to_le_bytes());
        put(0x220, &[generation + 1]);
        put(0x240, &(start as u32 / 0x200).to_le_bytes());
        let mut area = section_key;
        encrypt(&Aes128::new(&Array::from(std::array::from_fn(|i| 0x20 + i as u8))), &mut area);
        put(0x320, &area);
        let hash = Sha256::digest(&head[0x400..0x600]);
        head[0x280..0x2A0].copy_from_slice(&hash);
        xts_encrypt(&std::array::from_fn(|i| i as u8), &mut head);
        head.extend(vec![0; level as usize]);
        head.extend(romfs);
        head
    }

    /// Verpakt bestanden als NSP (PFS0) of als deel van een XCI (HFS0).
    fn pack(magic: &[u8; 4], entry: usize, files: &[(&str, &[u8])]) -> Vec<u8> {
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

    #[test]
    fn finds_icon_in_nsp_and_xci() {
        let keys = Keys::parse(TEST_KEYS);
        let control = nca(2, "icon_AmericanEnglish.dat", b"plaatje!", 0x10);
        let other = version_nca("1.0", 0x10);
        let files: [(&str, &[u8]); 3] = [("a.tik", b"x"), ("b.nca", &other), ("c.nca", &control)];
        let nsp = pack(b"PFS0", 0x18, &files);
        assert_eq!(game_icon(Cursor::new(&nsp), &keys), Ok(b"plaatje!".to_vec()));
        let secure = pack(b"HFS0", 0x40, &files);
        let root = pack(b"HFS0", 0x40, &[("update", b""), ("secure", &secure)]);
        let mut xci = vec![0; 0x200];
        xci[0x100..0x104].copy_from_slice(b"HEAD");
        xci[0x130..0x138].copy_from_slice(&0x200u64.to_le_bytes());
        xci.extend(root);
        assert_eq!(game_icon(Cursor::new(&xci), &keys), Ok(b"plaatje!".to_vec()));
        for (i, good) in [&nsp, &xci].into_iter().enumerate() {
            for at in (0..good.len()).step_by(7 + i) {
                let mut bad = good.to_vec();
                bad[at] ^= 0xA5;
                let _ = game_icon(Cursor::new(&bad), &keys);
                let _ = game_icon(Cursor::new(&good[..at]), &keys);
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
        assert_eq!(format!("{keys:?}"), "Keys(3)");
        let open = |data: Vec<u8>, keys: &Keys| firmware_version(Cursor::new(data), keys);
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
