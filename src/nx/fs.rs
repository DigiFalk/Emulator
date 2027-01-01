//! De geheugenkaart van de Switch als gewone map op dit apparaat.

use super::ipc::{Reply, Request};
use super::kernel::Os;
use super::mem::Memory;
use super::nca::Source;
use super::services::Service;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

pub const NOT_FOUND: u32 = 0x202;
const EXISTS: u32 = 0x402;
const NO_SPACE: u32 = 0x4602;
const INVALID: u32 = 0x2E_E202;
const UNSUPPORTED: u32 = 0x31_7802;
const MAX_IO: u64 = 64 << 20;
/// Meer dan dit lezen we op de achtergrond, in stukjes van deze maat.
const QUICK: u64 = 16 << 10;
const PIECE: u64 = 512 << 10;
const READERS: usize = 3;

/// Een stuk dat op de achtergrond gelezen wordt. De thread die het vroeg wacht erop, de rest gaat door.
pub struct Reading {
    pieces: Receiver<Result<Vec<u8>, u32>>,
    addr: u64,
    left: u64,
}

impl Reading {
    /// Zet hooguit een klaar stukje in het geheugen. Geeft de uitkomst als alles er staat.
    pub fn step(&mut self, mem: &mut Memory) -> Option<Result<(), u32>> {
        let piece = match self.pieces.try_recv() {
            Ok(Ok(piece)) => piece,
            Ok(Err(e)) => return Some(Err(e)),
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => return Some(Err(INVALID)),
        };
        if mem.write(self.addr, &piece).is_err() {
            return Some(Err(INVALID));
        }
        self.addr += piece.len() as u64;
        self.left -= piece.len() as u64;
        (self.left == 0).then_some(Ok(()))
    }
}

struct Job {
    data: Arc<dyn Source>,
    at: u64,
    size: u64,
    to: SyncSender<Result<Vec<u8>, u32>>,
}

/// Leest spelbestanden naast het spel. Lezen en ontsleutelen duurt soms honderden milliseconden,
/// en zolang mogen beeld en geluid niet stilstaan.
#[derive(Default)]
pub struct Reader {
    jobs: Option<Sender<Job>>,
    /// Wat de lopende aanroep in gang zette.
    pub started: Option<Reading>,
}

impl Reader {
    fn start(&mut self, data: &Arc<dyn Source>, at: u64, size: u64, addr: u64) {
        let jobs = self.jobs.get_or_insert_with(|| {
            let (jobs, list) = mpsc::channel::<Job>();
            let list = Arc::new(Mutex::new(list));
            for _ in 0..READERS {
                let list = list.clone();
                std::thread::spawn(move || loop {
                    let Ok(job) = list.lock().unwrap().recv() else { return };
                    read_pieces(&job);
                });
            }
            jobs
        });
        // Hooguit een paar stukjes vooruit, zodat een groot bestand niet al het geheugen vult.
        let (to, pieces) = mpsc::sync_channel(4);
        let _ = jobs.send(Job { data: data.clone(), at, size, to });
        self.started = Some(Reading { pieces, addr, left: size });
    }
}

fn read_pieces(job: &Job) {
    let (mut at, end) = (job.at, job.at + job.size);
    while at < end {
        let mut piece = vec![0; (end - at).min(PIECE) as usize];
        let result = job.data.read_at(at, &mut piece).map_err(code);
        at += piece.len() as u64;
        let failed = result.is_err();
        // Luistert er niemand meer, dan is het spel gestopt.
        if job.to.send(result.map(|()| piece)).is_err() || failed {
            return;
        }
    }
}

fn code(e: io::Error) -> u32 {
    match e.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => NOT_FOUND,
        ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty => EXISTS,
        ErrorKind::StorageFull => NO_SPACE,
        _ => INVALID,
    }
}

/// Vertaalt een pad van het programma. Een programma kan de map nooit uit.
fn resolve(root: &Path, raw: &[u8]) -> Result<PathBuf, u32> {
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    let text = std::str::from_utf8(&raw[..end]).map_err(|_| INVALID)?;
    let mut path = root.to_path_buf();
    for part in text.split('/').filter(|p| !p.is_empty() && *p != ".") {
        // Ook namen die op Windows een ander station, een stream of een apparaat zouden aanwijzen.
        let reserved = |p: &str| {
            let stem = p.split('.').next().unwrap_or(p).trim_end().to_ascii_uppercase();
            matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")))
        };
        if part.contains(['\\', ':', '*', '?', '"', '<', '>', '|']) || part.ends_with(['.', ' ']) || (cfg!(windows) && reserved(part)) {
            return Err(INVALID);
        }
        let exact = path.join(part);
        // De echte kaart (FAT) maakt geen verschil tussen hoofd- en kleine letters.
        path = if exact.symlink_metadata().is_ok() {
            exact
        } else {
            let same = |e: &fs::DirEntry| e.file_name().to_str().is_some_and(|n| n.to_lowercase() == part.to_lowercase());
            fs::read_dir(&path).into_iter().flatten().flatten().find(same).map_or(exact, |e| e.path())
        };
    }
    // Een koppeling in de map mag er niet alsnog buiten wijzen.
    let existing = path.ancestors().find(|p| p.exists()).unwrap_or(root);
    if let (Ok(real), Ok(base)) = (existing.canonicalize(), root.canonicalize()) {
        if !real.starts_with(base) {
            return Err(INVALID);
        }
    }
    Ok(path)
}

pub fn file_system(root: &Path, os: &mut Os, mem: &mut Memory, req: &Request) -> Result<Reply, u32> {
    let path = |mem: &mut Memory, n| resolve(root, &req.read_input(mem, n).map_err(|_| INVALID)?);
    match req.id {
        0 => {
            let file = OpenOptions::new().write(true).create_new(true).open(path(mem, 0)?).map_err(code)?;
            file.set_len(req.u64(8)).map_err(code)?;
        }
        1 => fs::remove_file(path(mem, 0)?).map_err(code)?,
        2 => fs::create_dir(path(mem, 0)?).map_err(code)?,
        3..=4 => {
            let path = path(mem, 0)?;
            if path == root {
                return Err(INVALID);
            }
            if req.id == 3 { fs::remove_dir(path) } else { fs::remove_dir_all(path) }.map_err(code)?
        }
        5 | 6 => {
            let (from, to) = (path(mem, 0)?, path(mem, 1)?);
            if to.exists() {
                return Err(EXISTS);
            }
            fs::rename(from, to).map_err(code)?;
        }
        7 => {
            let meta = fs::metadata(path(mem, 0)?).map_err(code)?;
            return Ok(Reply::u32(!meta.is_dir() as u32));
        }
        8 => {
            let (path, mode) = (path(mem, 0)?, req.u32(0));
            if fs::metadata(&path).map_err(code)?.is_dir() {
                return Err(NOT_FOUND);
            }
            let file = OpenOptions::new().read(true).write(mode & 2 != 0).open(path).map_err(code)?;
            return Ok(Reply::service(Service::File(Arc::new(Mutex::new(file)), mode)));
        }
        9 => {
            let (path, mode) = (path(mem, 0)?, req.u32(0));
            let mut entries = Vec::new();
            for entry in fs::read_dir(path).map_err(code)?.flatten() {
                let Ok(meta) = fs::metadata(entry.path()) else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                if mode & if meta.is_dir() { 1 } else { 2 } == 0 || name.len() > 0x300 {
                    continue;
                }
                let mut raw = vec![0; 0x310];
                raw[..name.len()].copy_from_slice(name.as_bytes());
                raw[0x304] = !meta.is_dir() as u8;
                raw[0x308..].copy_from_slice(&if meta.is_dir() { 0 } else { meta.len() }.to_le_bytes());
                entries.push(raw);
            }
            entries.sort();
            entries.reverse(); // `Directory` geeft ze van achter naar voren uit
            return Ok(Reply::service(Service::Directory(Arc::new(Mutex::new(entries)))));
        }
        10 => {}
        // Vrije en totale ruimte: Rust kent de schijf niet, dus een ruime vaste waarde.
        11 => return Ok(Reply::u64(32 << 30)),
        12 => return Ok(Reply::u64(64 << 30)),
        13 => {
            for entry in fs::read_dir(path(mem, 0)?).map_err(code)?.flatten() {
                let dir = entry.file_type().map_err(code)?.is_dir();
                if dir { fs::remove_dir_all(entry.path()) } else { fs::remove_file(entry.path()) }.map_err(code)?;
            }
        }
        14 => {
            let meta = fs::metadata(path(mem, 0)?).map_err(code)?;
            let mut out = Vec::new();
            for time in [meta.created(), meta.modified(), meta.accessed()] {
                let secs = time.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
                out.extend(secs.to_le_bytes());
            }
            out.extend(1u64.to_le_bytes());
            return Ok(Reply::data(&out));
        }
        id => {
            os.missing(format!("IFileSystem opdracht {id}"));
            return Err(UNSUPPORTED);
        }
    }
    Ok(Reply::default())
}

pub fn file(file: &Mutex<File>, mode: u32, os: &mut Os, mem: &mut Memory, req: &Request) -> Result<Reply, u32> {
    let mut file = file.lock().unwrap();
    let size = file.metadata().map_err(code)?.len();
    match req.id {
        0 => {
            let (offset, want) = (req.u64(8), req.u64(16));
            if offset > size {
                return Err(0x2F_5A02); // buiten bereik
            }
            let (mut addr, room) = req.output(0);
            let total = want.min(room).min(size - offset);
            file.seek(SeekFrom::Start(offset)).map_err(code)?;
            let mut left = total;
            let mut buffer = vec![0; left.min(MAX_IO) as usize];
            while left > 0 {
                let part = &mut buffer[..left.min(MAX_IO) as usize];
                file.read_exact(part).map_err(code)?;
                mem.write(addr, part).map_err(|_| INVALID)?;
                addr += part.len() as u64;
                left -= part.len() as u64;
            }
            return Ok(Reply::u64(total));
        }
        1 => {
            let data = req.read_input(mem, 0).map_err(|_| INVALID)?;
            let data = &data[..data.len().min(req.u64(16) as usize)];
            let end = req.u64(8).checked_add(data.len() as u64).ok_or(INVALID)?;
            // Zonder "aanvullen" mag schrijven een bestand niet laten groeien.
            if end > size && mode & 4 == 0 {
                return Err(0x31_7202);
            }
            file.seek(SeekFrom::Start(req.u64(8))).map_err(code)?;
            file.write_all(data).map_err(code)?;
            if req.u32(0) & 1 != 0 {
                file.sync_data().map_err(code)?;
            }
        }
        2 => file.sync_data().map_err(code)?,
        3 => file.set_len(req.u64(0)).map_err(code)?,
        4 => return Ok(Reply::u64(size)),
        5 => return Ok(Reply::data(&[0; 0x40])),
        id => {
            os.missing(format!("IFile opdracht {id}"));
            return Err(UNSUPPORTED);
        }
    }
    Ok(Reply::default())
}

pub fn directory(entries: &Mutex<Vec<Vec<u8>>>, mem: &mut Memory, req: &Request) -> Result<Reply, u32> {
    let mut entries = entries.lock().unwrap();
    if req.id == 1 {
        return Ok(Reply::u64(entries.len() as u64));
    }
    let room = req.output(0).1 as usize / 0x310;
    let rest = entries.len().saturating_sub(room);
    let now: Vec<Vec<u8>> = entries.split_off(rest).into_iter().rev().collect();
    req.write_output(mem, 0, &now.concat()).map_err(|_| INVALID)?;
    Ok(Reply::u64(now.len() as u64))
}

fn read_now(data: &dyn Source, at: u64, size: u64, mem: &mut Memory, addr: u64) -> Result<Reply, u32> {
    // Niets lezen mag altijd, ook zonder geldige plek om het neer te zetten.
    if size > 0 {
        let mut buffer = vec![0; size as usize];
        data.read_at(at, &mut buffer).map_err(code)?;
        mem.write(addr, &buffer).map_err(|_| INVALID)?;
    }
    Ok(Reply::default())
}

/// Alleen-lezen gegevens die bij het programma horen (RomFS).
pub fn storage(data: &Arc<dyn Source>, reader: &mut Reader, mem: &mut Memory, req: &Request) -> Result<Reply, u32> {
    match req.id {
        0 => {
            let (offset, size) = (req.u64(0), req.u64(8).min(req.output(0).1));
            offset.checked_add(size).filter(|e| *e <= data.size()).ok_or(0x2F_5A02u32)?;
            if size > QUICK {
                reader.start(data, offset, size, req.output(0).0);
                return Ok(Reply::default());
            }
            read_now(&**data, offset, size, mem, req.output(0).0)
        }
        4 => Ok(Reply::u64(data.size())),
        _ => Err(UNSUPPORTED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Aan het eind van een bestand vraagt een spel soms 0 bytes, zonder plek erbij.
    #[test]
    fn reading_nothing_is_fine() {
        let (data, mut mem) = (vec![1u8; 32], Memory::default());
        assert!(read_now(&data, 32, 0, &mut mem, 0).is_ok());
        assert!(read_now(&data, 0, 4, &mut mem, 0).is_err());
    }

    /// Een groot stuk komt in delen binnen en staat daarna helemaal goed; een fout komt ook aan.
    #[test]
    fn big_reads_happen_aside() {
        struct Broken;
        impl Source for Broken {
            fn read_at(&self, _: u64, _: &mut [u8]) -> io::Result<()> {
                Err(ErrorKind::UnexpectedEof.into())
            }
            fn size(&self) -> u64 {
                1 << 20
            }
        }
        use crate::nx::mem::{Kind, R, W};
        let bytes: Vec<u8> = (0..3_000_000u32).map(|i| ((i * 7) >> 3) as u8).collect();
        let good: Arc<dyn Source> = Arc::new(bytes.clone());
        let (mut reader, mut mem) = (Reader::default(), Memory::default());
        assert!(mem.map(0x10_0000, 0x40_0000, Kind::Heap, R | W));
        let mut run = |data: &Arc<dyn Source>, size| {
            reader.start(data, 5, size, 0x10_0003);
            let mut reading = reader.started.take().unwrap();
            loop {
                match reading.step(&mut mem) {
                    Some(result) => break result,
                    None => std::thread::yield_now(),
                }
            }
        };
        assert_eq!(run(&good, 2_900_000), Ok(()));
        assert!(run(&(Arc::new(Broken) as Arc<dyn Source>), 900_000).is_err());
        assert!(mem.bytes(0x10_0003, 2_900_000).unwrap() == bytes[5..2_900_005]);
    }

    #[test]
    fn paths_stay_inside() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("sd");
        fs::create_dir_all(root.join("Map")).unwrap();
        fs::write(tmp.path().join("geheim"), "x").unwrap();
        // Op Windows mag de schrijfwijze verschillen; het gaat erom dat het dezelfde map is.
        let new = resolve(&root, b"/map/./nieuw.txt\0rest").unwrap();
        assert_eq!(new.parent().unwrap().canonicalize().unwrap(), root.join("Map").canonicalize().unwrap());
        assert!(new.ends_with("nieuw.txt"));
        for bad in ["/../geheim", "/map/../../geheim", "/c:/x", "/a\\..\\..\\b", "/.. /x"] {
            assert_eq!(resolve(&root, bad.as_bytes()), Err(INVALID), "{bad}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), root.join("link")).unwrap();
            assert_eq!(resolve(&root, b"/link/geheim"), Err(INVALID));
        }
    }
}
