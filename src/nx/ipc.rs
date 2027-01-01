//! Berichten tussen een programma en de systeemdiensten: de HIPC-verpakking met daarin CMIF.

use super::mem::{Fault, Memory};
use super::services::Service;

const IN_MAGIC: u32 = 0x4943_4653; // "SFCI"
const OUT_MAGIC: u32 = 0x4F43_4653; // "SFCO"
pub const MESSAGE: usize = 0x100;

const TYPE_CLOSE: u16 = 2;
const TYPE_CONTROL: [u16; 2] = [5, 7];
const TYPE_REQUEST: [u16; 2] = [4, 6];

pub type Buffer = (u64, u64);

#[derive(Debug, Default)]
pub struct Request {
    pub id: u32,
    /// De parameters na de CMIF-kop.
    pub data: Vec<u8>,
    pub handles: Vec<u32>,
    pointer_in: Vec<Buffer>,
    map_in: Vec<Buffer>,
    map_out: Vec<Buffer>,
    pointer_out: Vec<Buffer>,
}

#[derive(Debug)]
pub enum Message {
    Close,
    Control(Request),
    Request(Request),
    /// Binnen een domein: opdracht voor (of sluiten van) een deelobject.
    Domain { object: u32, request: Request },
    DomainClose(u32),
}

impl Request {
    pub fn part<const N: usize>(&self, at: usize) -> [u8; N] {
        let mut out = [0; N];
        if let Some(from) = self.data.get(at..at + N) {
            out.copy_from_slice(from);
        }
        out
    }
    pub fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.part(at))
    }
    pub fn u64(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.part(at))
    }

    fn pick(first: &[Buffer], second: &[Buffer], n: usize) -> Buffer {
        let filled = |list: &[Buffer]| list.get(n).copied().filter(|b| b.1 != 0);
        filled(first).or_else(|| filled(second)).unwrap_or((0, 0))
    }
    /// De n-de invoerbuffer, op welke van de twee manieren hij ook is meegegeven.
    pub fn input(&self, n: usize) -> Buffer {
        Self::pick(&self.pointer_in, &self.map_in, n)
    }
    pub fn output(&self, n: usize) -> Buffer {
        Self::pick(&self.pointer_out, &self.map_out, n)
    }
    pub fn read_input(&self, mem: &mut Memory, n: usize) -> Result<Vec<u8>, Fault> {
        let (addr, len) = self.input(n);
        if len == 0 { Ok(Vec::new()) } else { mem.bytes(addr, len) }
    }
    /// Schrijft zoveel als er in de buffer past.
    pub fn write_output(&self, mem: &mut Memory, n: usize, bytes: &[u8]) -> Result<(), Fault> {
        let (addr, len) = self.output(n);
        mem.write(addr, &bytes[..bytes.len().min(len as usize)])
    }
}

struct Words<'a> {
    raw: &'a [u8],
    at: usize,
}

impl Words<'_> {
    fn next(&mut self) -> Option<u32> {
        let b = self.raw.get(self.at..self.at + 4)?;
        self.at += 4;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

pub fn parse(raw: &[u8]) -> Option<Message> {
    let mut w = Words { raw, at: 0 };
    let (a, b) = (w.next()?, w.next()?);
    let kind = a as u16;
    let count = |shift: u32| (a >> shift & 0xF) as usize;
    let mut request = Request::default();
    if b >> 31 != 0 {
        let special = w.next()?;
        if special & 1 != 0 {
            w.at += 8;
        }
        for _ in 0..(special >> 1 & 0xF) + (special >> 5 & 0xF) {
            request.handles.push(w.next()?);
        }
    }
    for _ in 0..count(16) {
        let (d, low) = (w.next()? as u64, w.next()? as u64);
        request.pointer_in.push((low | (d >> 12 & 0xF) << 32 | (d >> 6 & 0x3F) << 36, d >> 16));
    }
    for (list, n) in [(0, count(20)), (1, count(24)), (2, count(28))] {
        for _ in 0..n {
            let (size, low, d) = (w.next()? as u64, w.next()? as u64, w.next()? as u64);
            let buffer = (low | (d >> 28) << 32 | (d >> 2 & 0x3F_FFFF) << 36, size | (d >> 24 & 0xF) << 32);
            if list != 1 {
                request.map_in.push(buffer);
            }
            if list != 0 {
                request.map_out.push(buffer);
            }
        }
    }
    let data_start = w.at;
    let data_end = data_start + (b & 0x3FF) as usize * 4;
    w.at = data_end;
    for _ in 0..match b >> 10 & 0xF {
        0 | 1 => 0,
        2 => 1,
        n => n - 2,
    } {
        let (low, d) = (w.next()? as u64, w.next()? as u64);
        request.pointer_out.push((low | (d & 0xFFFF) << 32, d >> 16));
    }
    if kind == TYPE_CLOSE {
        return Some(Message::Close);
    }
    let control = TYPE_CONTROL.contains(&kind);
    if !control && !TYPE_REQUEST.contains(&kind) {
        return None;
    }
    let mut at = data_start.next_multiple_of(16);
    let word = |at: usize| raw.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let mut object = None;
    if word(at)? != IN_MAGIC {
        // Domeinkop: soort (1 = opdracht, 2 = sluiten), aantal objecten, lengte, object.
        object = Some(word(at + 4)?);
        match word(at)? & 0xFF {
            1 => at += 16,
            2 => return Some(Message::DomainClose(object?)),
            _ => return None,
        }
        if word(at)? != IN_MAGIC {
            return None;
        }
    }
    request.id = word(at + 8)?;
    request.data = raw.get(at + 16..data_end.max(at + 16))?.to_vec();
    Some(match object {
        Some(object) => Message::Domain { object, request },
        None if control => Message::Control(request),
        None => Message::Request(request),
    })
}

#[derive(Default)]
pub struct Reply {
    pub data: Vec<u8>,
    pub copy: Vec<u32>,
    pub moved: Vec<u32>,
    pub services: Vec<Service>,
}

impl Reply {
    pub fn data(bytes: &[u8]) -> Self {
        Self { data: bytes.to_vec(), ..Self::default() }
    }
    pub fn u32(v: u32) -> Self {
        Self::data(&v.to_le_bytes())
    }
    pub fn u64(v: u64) -> Self {
        Self::data(&v.to_le_bytes())
    }
    pub fn handle(h: u32) -> Self {
        Self { copy: vec![h], ..Self::default() }
    }
    pub fn service(s: Service) -> Self {
        Self { services: vec![s], ..Self::default() }
    }
}

/// Maakt het antwoordbericht. `objects` is er alleen voor een domein.
pub fn build(result: Result<Reply, u32>, objects: Option<&[u32]>) -> Vec<u8> {
    let (code, reply) = match result {
        Ok(reply) => (0, reply),
        Err(code) => (code, Reply::default()),
    };
    let mut out = Vec::with_capacity(MESSAGE);
    let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
    let domain = if objects.is_some() { 16 } else { 0 };
    let objects = objects.unwrap_or(&[]);
    let words = (16 + domain + 16 + reply.data.len() + objects.len() * 4).div_ceil(4) as u32;
    let special = !reply.copy.is_empty() || !reply.moved.is_empty();
    put(0);
    put(words | (special as u32) << 31);
    if special {
        put((reply.copy.len() as u32) << 1 | (reply.moved.len() as u32) << 5);
    }
    reply.copy.iter().chain(&reply.moved).for_each(|h| put(*h));
    let end = out.len() + words as usize * 4;
    out.resize(out.len().next_multiple_of(16), 0);
    let mut put = |v: u32| out.extend_from_slice(&v.to_le_bytes());
    if domain != 0 {
        [objects.len() as u32, 0, 0, 0].into_iter().for_each(&mut put);
    }
    [OUT_MAGIC, 0, code, 0].into_iter().for_each(&mut put);
    out.extend_from_slice(&reply.data);
    objects.iter().for_each(|o| out.extend_from_slice(&o.to_le_bytes()));
    out.resize(end, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0xFF; MESSAGE]).is_none());
        assert!(parse(&[0; MESSAGE]).is_none());
        let mut seed = 1u32;
        for _ in 0..20_000 {
            let raw: Vec<u8> = (0..MESSAGE)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let _ = parse(&raw);
            let mut typed = raw;
            typed[..4].copy_from_slice(&(4 | (seed & 0x1111) << 16).to_le_bytes());
            let _ = parse(&typed);
        }
    }
}
