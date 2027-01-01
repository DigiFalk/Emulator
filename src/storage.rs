//! Games van een netwerkschijf of uit de cloud naar de eigen schijf kopiëren. Dat gebeurt als het
//! netwerk te traag is om rechtstreeks te spelen; zie `network`.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::SystemTime;

/// Mappen van bekende synchronisatieprogramma's; die lijken op een gewone schijf.
const CLOUD_NAMES: [&str; 8] = ["onedrive", "google drive", "googledrive", "my drive", "mijn drive", "dropbox", "nextcloud", "icloud"];

/// Of een map op het netwerk of in de cloud staat, voor zover dat te zien is.
pub fn is_remote(path: &Path) -> bool {
    let cloud = path.components().any(|c| {
        let Component::Normal(name) = c else { return false };
        let name = name.to_string_lossy().to_lowercase();
        CLOUD_NAMES.iter().any(|n| name.strip_prefix(n).is_some_and(|rest| !rest.starts_with(char::is_alphanumeric)))
    });
    cloud || on_network(path)
}

#[cfg(windows)]
fn on_network(path: &Path) -> bool {
    use std::path::Prefix;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const DRIVE_REMOTE: u32 = 4;
    let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
    match prefix.kind() {
        Prefix::UNC(..) | Prefix::VerbatimUNC(..) => true,
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
            // SAFETY: `root` is een met nul afgesloten tekst die tijdens de aanroep blijft bestaan.
            unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
        }
        _ => false,
    }
}

#[cfg(not(windows))]
fn on_network(path: &Path) -> bool {
    remote_mount(&fs::read_to_string("/proc/self/mounts").unwrap_or_default(), path)
}

#[cfg(any(not(windows), test))]
fn remote_mount(mounts: &str, path: &Path) -> bool {
    let kind = mounts
        .lines()
        .filter_map(|line| {
            let mut parts = line.split(' ').skip(1);
            let at = parts.next()?.replace("\\040", " ");
            Some((at, parts.next()?))
        })
        .filter(|(at, _)| path.starts_with(at))
        // Bij gelijke lengte ligt de laatste koppeling bovenop.
        .max_by_key(|(at, _)| at.len())
        .map_or("", |(_, kind)| kind);
    ["nfs", "nfs4", "cifs", "smb3", "smbfs", "davfs", "afs", "ceph"].contains(&kind) || kind.starts_with("fuse.") && kind != "fuse.mergerfs"
}

/// Bestand dat nog helemaal in de cloud staat (OneDrive en dergelijke). Openen zou het downloaden.
pub fn online_only(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE: u32 = 0x1000;
        const RECALL_ON_OPEN: u32 = 0x4_0000;
        const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
        fs::metadata(path).is_ok_and(|m| m.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

/// Een game die op de achtergrond wordt gekopieerd.
pub struct Copy {
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    pub stop: Arc<AtomicBool>,
    /// Pad van de kopie.
    pub result: JoinHandle<Result<PathBuf, String>>,
}

pub fn start_copy(source: PathBuf, cache: PathBuf, limit: u64) -> Copy {
    let (done, total, stop) = (Arc::<AtomicU64>::default(), Arc::<AtomicU64>::default(), Arc::<AtomicBool>::default());
    let shared = (done.clone(), total.clone(), stop.clone());
    let result = std::thread::spawn(move || {
        copy(&source, &cache, limit, &shared.0, &shared.1, &shared.2).map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted => "Kopiëren gestopt".into(),
            io::ErrorKind::StorageFull => "De schijf is vol. Maak ruimte vrij en probeer het opnieuw".into(),
            _ => format!("Kopiëren van de game mislukt: {e}"),
        })
    });
    Copy { done, total, stop, result }
}

/// Een disc-game bestaat vaak uit een lijstje met verwijzingen. Geeft alle bestanden die erbij horen.
fn parts(path: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    if out.iter().any(|p| p == path) {
        return Ok(());
    }
    out.push(path.to_path_buf());
    let ext = path.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    if !["m3u", "cue", "gdi"].contains(&ext.as_str()) {
        return Ok(());
    }
    let mut text = Vec::new();
    File::open(path)?.take(1 << 20).read_to_end(&mut text)?;
    for line in String::from_utf8_lossy(&text).lines().map(str::trim) {
        let name = match ext.as_str() {
            "m3u" if !line.starts_with('#') => line,
            "cue" if line.starts_with("FILE ") => line[5..].rsplit_once(' ').map_or("", |(n, _)| n.trim_matches('"')),
            "gdi" if line.contains('"') => line.split('"').nth(1).unwrap_or(""),
            "gdi" => line.split_whitespace().nth(4).unwrap_or(""),
            _ => "",
        };
        if name.is_empty() {
            continue;
        }
        // Alleen gewone namen: een lijstje mag niet naar andere mappen wijzen.
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return Err(io::Error::other(format!("{} verwijst naar een andere map: {name}", path.display())));
        }
        parts(&path.with_file_name(name), out)?;
    }
    Ok(())
}

/// Vaste naam per bronbestand (FNV-1a).
fn key(path: &Path) -> String {
    let hash = path.to_string_lossy().bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01B3));
    format!("{hash:016x}")
}

fn folder_size(dir: &Path) -> u64 {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()
}

const USED: &str = ".gebruikt";

/// Verwijdert de langst niet gespeelde kopieën tot er `needed` bytes bij kunnen.
fn make_room(cache: &Path, keep: &str, needed: u64, limit: u64) {
    let mut old: Vec<_> = fs::read_dir(cache)
        .into_iter()
        .flatten()
        .flatten()
        // Alleen onze eigen mappen: 16 hexadecimale tekens met een markering erin.
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name != keep && name.len() == 16 && name.bytes().all(|b| b.is_ascii_hexdigit()) && e.path().join(USED).is_file()
        })
        .map(|e| {
            let used = fs::metadata(e.path().join(USED)).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            (used, folder_size(&e.path()), e.path())
        })
        .collect();
    old.sort();
    let mut total: u64 = old.iter().map(|(_, size, _)| size).sum();
    for (_, size, path) in old {
        if total + needed <= limit {
            break;
        }
        if fs::remove_dir_all(path).is_ok() {
            total -= size;
        }
    }
}

pub fn all_parts(path: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    parts(path, &mut files)?;
    Ok(files)
}

fn same(from: &fs::Metadata, to: &Path) -> bool {
    fs::metadata(to).is_ok_and(|m| m.len() == from.len() && m.modified().ok() == from.modified().ok())
}

/// De kopie van deze game, als die er compleet is en nog klopt.
pub fn copied(source: &Path, cache: &Path) -> io::Result<Option<PathBuf>> {
    let dir = cache.join(key(source));
    for from in all_parts(source)? {
        let info = fs::metadata(&from)?;
        if !same(&info, &dir.join(from.file_name().ok_or(io::ErrorKind::InvalidInput)?)) {
            return Ok(None);
        }
    }
    // Bijhouden dat hij weer gespeeld is, zodat hij niet als eerste wordt opgeruimd.
    let _ = fs::write(dir.join(USED), source.to_string_lossy().as_bytes());
    Ok(source.file_name().map(|name| dir.join(name)))
}

fn copy(source: &Path, cache: &Path, limit: u64, done: &AtomicU64, total: &AtomicU64, stop: &AtomicBool) -> io::Result<PathBuf> {
    let files = all_parts(source)?;
    let name = key(source);
    let dir = cache.join(&name);
    let mut todo = Vec::new();
    for from in files {
        let info = fs::metadata(&from)?;
        let to = dir.join(from.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        if !same(&info, &to) {
            total.fetch_add(info.len(), Ordering::Relaxed);
            todo.push((from, to, info));
        }
    }
    make_room(cache, &name, total.load(Ordering::Relaxed), limit);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(USED), source.to_string_lossy().as_bytes())?;
    for (from, to, info) in todo {
        let part = to.with_extension("deel");
        let result = copy_file(&from, &part, done, stop).and_then(|size| {
            if size != info.len() {
                return Err(io::Error::other("het bestand is niet compleet aangekomen"));
            }
            let file = File::options().write(true).open(&part)?;
            if let Ok(time) = info.modified() {
                file.set_modified(time)?;
            }
            fs::rename(&part, &to)
        });
        if result.is_err() {
            let _ = fs::remove_file(&part);
            result?;
        }
    }
    Ok(dir.join(source.file_name().ok_or(io::ErrorKind::InvalidInput)?))
}

fn copy_file(from: &Path, to: &Path, done: &AtomicU64, stop: &AtomicBool) -> io::Result<u64> {
    let (mut from, mut to) = (File::open(from)?, File::create(to)?);
    let mut buffer = vec![0; 1 << 20];
    let mut size = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = match from.read(&mut buffer) {
            Ok(0) => return Ok(size),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            n => n?,
        };
        to.write_all(&buffer[..n])?;
        size += n as u64;
        done.fetch_add(n as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_network_and_cloud() {
        let mounts = "/dev/sda1 / ext4 rw 0 0\n//nas/roms /mnt/mijn\\040nas cifs rw 0 0\n/dev/sdb1 /mnt/mijn\\040nas/usb ext4 rw 0 0\ngdrive: /home/a/drive fuse.rclone rw 0 0\n/dev/sdc1 /run/media/kaart fuseblk rw 0 0\n";
        for (path, remote) in [("/home/a", false), ("/mnt/mijn nas/switch", true), ("/mnt/mijn nas/usb/x", false), ("/home/a/drive/ps1", true), ("/run/media/kaart", false)] {
            assert_eq!(remote_mount(mounts, Path::new(path)), remote, "{path}");
        }
        assert!(is_remote(Path::new("/x/OneDrive - Thuis/games")));
        assert!(!is_remote(Path::new("/x/dropboxes")));
    }

    fn run(source: &Path, cache: &Path, limit: u64) -> Result<(PathBuf, u64), String> {
        let copy = start_copy(source.to_path_buf(), cache.to_path_buf(), limit);
        let done = copy.done.clone();
        copy.result.join().unwrap().map(|p| (p, done.load(Ordering::Relaxed)))
    }

    #[test]
    fn copies_once_and_keeps_within_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, cache) = (tmp.path().join("nas"), tmp.path().join("cache"));
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("a.cue"), "FILE \"a (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n").unwrap();
        fs::write(from.join("a (Track 1).bin"), vec![7; 3000]).unwrap();
        fs::write(from.join("b.nsp"), vec![8; 3000]).unwrap();
        fs::write(from.join("fout.m3u"), "../../geheim\n").unwrap();

        let (a, bytes) = run(&from.join("a.cue"), &cache, 5000).unwrap();
        assert_eq!(fs::read(a.with_file_name("a (Track 1).bin")).unwrap(), vec![7; 3000]);
        assert!(bytes > 3000);
        assert_eq!(run(&from.join("a.cue"), &cache, 5000).unwrap(), (a.clone(), 0), "tweede keer staat hij er al");

        // Een vreemde map in de cache blijft staan, onze oude kopie maakt plaats.
        fs::create_dir_all(cache.join("0123456789abcdef")).unwrap();
        let (b, _) = run(&from.join("b.nsp"), &cache, 5000).unwrap();
        assert!(b.exists() && !a.exists() && cache.join("0123456789abcdef").exists());

        fs::write(from.join("b.nsp"), vec![9; 3001]).unwrap();
        run(&from.join("b.nsp"), &cache, 5000).unwrap();
        assert_eq!(fs::read(&b).unwrap(), vec![9; 3001], "nieuwere versie wordt opnieuw gehaald");
        assert!(run(&from.join("fout.m3u"), &cache, 5000).unwrap_err().contains("andere map"));
        assert!(run(&from.join("weg.nsp"), &cache, 5000).is_err());
    }
}
