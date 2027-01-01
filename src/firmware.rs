//! Eigen keys en firmware van de gebruiker toevoegen en controleren.
//! Alles blijft op dit apparaat; er gaat niets naar buiten en keys komen nooit in een logboek.

use crate::nx::nca::{self, Keys, Layout, Nca, Source};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Ruim boven elke bekende firmware (ongeveer 350 MB); vangt verkeerde bestanden af.
const MAX_TOTAL: u64 = 2 << 30;

/// Waar keys en firmware staan. Zelf neerzetten mag ook.
#[derive(Clone)]
pub struct Store {
    pub dir: PathBuf,
}

/// Wat er nu aanwezig is, in woorden voor op het scherm.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub keys: Result<String, String>,
    pub firmware: Result<String, String>,
}

pub struct Import {
    pub done: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    pub stop: Arc<AtomicBool>,
    pub result: JoinHandle<Result<String, String>>,
}

impl Store {
    pub fn keys_file(&self) -> PathBuf {
        self.dir.join("keys").join("prod.keys")
    }
    pub fn firmware_dir(&self) -> PathBuf {
        self.dir.join("firmware")
    }

    pub fn keys(&self) -> Result<Keys, String> {
        read_keys(&self.keys_file())
            .map(|mut keys| {
                // Keys van losse spellen, als de gebruiker die heeft.
                let titles = File::open(self.keys_file().with_file_name("title.keys"));
                let mut text = Vec::new();
                if titles.is_ok_and(|f| f.take(16 << 20).read_to_end(&mut text).is_ok()) {
                    keys.add(&String::from_utf8_lossy(&text));
                }
                keys
            })
            .map_err(|e| if self.keys_file().exists() { e } else { "nog niet toegevoegd".into() })
    }

    /// Gegevens uit de firmware die spellen mogen opvragen, op nummer van het pakket.
    pub fn system_data(&self, keys: &Keys) -> HashMap<u64, Arc<dyn Source>> {
        const DATA: [u8; 2] = [4, 5];
        let open = |path: PathBuf| {
            let nca = Nca::open(nca::from_file(File::open(path).ok()?).ok()?, keys).ok().filter(|n| DATA.contains(&n.content()))?;
            Some((nca.program_id(), nca.content_of(Layout::RomFs, keys, &Vec::new()).ok()??))
        };
        ncas(&self.firmware_dir()).into_iter().filter_map(open).collect()
    }

    pub fn status(&self) -> Status {
        let keys = self.keys();
        let firmware = match (&keys, has_ncas(&self.firmware_dir())) {
            (_, false) => Err("nog niet toegevoegd".into()),
            (Err(_), true) => Err("aanwezig, voeg nog keys toe".into()),
            (Ok(keys), true) => find_version(&self.firmware_dir(), keys).map(|v| format!("versie {v}")),
        };
        let keys = keys.map(|k| k.newest().map_or("in orde".into(), |n| format!("in orde, tot en met generatie {n}")));
        Status { keys, firmware }
    }

    /// Neemt een `prod.keys` over, met `title.keys` als die ernaast staat.
    pub fn import_keys(&self, source: &Path) -> Result<String, String> {
        read_keys(source)?;
        let target = self.keys_file();
        let failed = |e: io::Error| format!("Keys opslaan mislukt: {e}");
        fs::create_dir_all(self.dir.join("keys")).map_err(failed)?;
        let mut files = vec![(source.to_path_buf(), target.clone())];
        let titles = source.with_file_name("title.keys");
        if titles.is_file() && titles != source {
            files.push((titles, target.with_file_name("title.keys")));
        }
        for (from, to) in files {
            if from.canonicalize().ok().is_some_and(|f| to.canonicalize().ok() == Some(f)) {
                continue; // het bestand dat er al staat opnieuw gekozen
            }
            write_private(&to, &fs::read(from).map_err(failed)?).map_err(failed)?;
        }
        Ok("De keys zijn toegevoegd".into())
    }

    /// Neemt firmware over uit een zipbestand of een map met .nca-bestanden.
    pub fn import_firmware(&self, source: PathBuf) -> Import {
        let (done, total, stop) = (Arc::<AtomicU64>::default(), Arc::<AtomicU64>::default(), Arc::<AtomicBool>::default());
        let job = Job { done: done.clone(), total: total.clone(), stop: stop.clone() };
        let store = self.clone();
        let result = std::thread::spawn(move || {
            let staging = store.dir.join("firmware.nieuw");
            let result = store.replace_firmware(&source, &staging, &job);
            let _ = fs::remove_dir_all(&staging);
            result
        });
        Import { done, total, stop, result }
    }

    fn replace_firmware(&self, source: &Path, staging: &Path, job: &Job) -> Result<String, String> {
        let keys = self.keys().map_err(|e| format!("Voeg eerst je keys toe (keys: {e})"))?;
        let failed = |e: io::Error| match e.kind() {
            io::ErrorKind::Interrupted => "Toevoegen gestopt".to_string(),
            io::ErrorKind::StorageFull => "De schijf is vol".into(),
            _ => format!("Firmware overnemen mislukt: {e}"),
        };
        let _ = fs::remove_dir_all(staging); // rest van een afgebroken poging
        fs::create_dir_all(staging).map_err(failed)?;
        if source.is_dir() { job.copy_folder(source, staging) } else { job.copy_zip(source, staging) }.map_err(failed)?;
        if !has_ncas(staging) {
            return Err("Hier zit geen firmware in: er zijn geen .nca-bestanden gevonden".into());
        }
        let version = find_version(staging, &keys).map_err(|e| format!("Deze firmware kan niet gebruikt worden: {e}"))?;
        // Pas nu de oude vervangen; mislukt dat, dan komt de oude terug.
        let (target, old) = (self.firmware_dir(), self.dir.join("firmware.oud"));
        let _ = fs::remove_dir_all(&old);
        let had = target.exists();
        if had {
            fs::rename(&target, &old).map_err(failed)?;
        }
        if let Err(e) = fs::rename(staging, &target) {
            if had {
                let _ = fs::rename(&old, &target);
            }
            return Err(failed(e));
        }
        let _ = fs::remove_dir_all(&old);
        Ok(format!("Firmware {version} is toegevoegd"))
    }
}

fn read_keys(path: &Path) -> Result<Keys, String> {
    let mut text = Vec::new();
    File::open(path).and_then(|f| f.take(4 << 20).read_to_end(&mut text)).map_err(|e| format!("Keys zijn niet leesbaar: {e}"))?;
    let keys = Keys::parse(&String::from_utf8_lossy(&text));
    if keys.usable() { Ok(keys) } else { Err("Dit is geen bruikbaar prod.keys-bestand: header_key ontbreekt".into()) }
}

/// Alleen leesbaar voor de gebruiker zelf.
fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let part = path.with_extension("deel");
    let mut options = File::options();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&part)?.write_all(data)?;
    fs::rename(part, path)
}

/// Naam van een firmwarepakket: 32 hexadecimale tekens en `.nca` of `.cnmt.nca`.
/// Op de console zelf is het soms een map met die naam en daarin een bestand `00`.
fn nca_name(path: &Path) -> Option<String> {
    let last = path.file_name()?.to_str()?;
    let name = if last == "00" { path.parent()?.file_name()?.to_str()? } else { last };
    let id = name.strip_suffix(".nca")?;
    let id = id.strip_suffix(".cnmt").unwrap_or(id);
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| name.to_lowercase())
}

fn ncas(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    crate::library::walk(dir, 3, &mut files);
    files.retain(|f| nca_name(f).is_some());
    files
}

fn has_ncas(dir: &Path) -> bool {
    !ncas(dir).is_empty()
}

fn find_version(dir: &Path, keys: &Keys) -> Result<String, String> {
    let (mut readable, mut problem) = (0, None);
    for path in ncas(dir) {
        match File::open(&path).and_then(nca::from_file).map_err(nca::Error::from).and_then(|f| nca::firmware_version(f, keys)) {
            Ok(Some(version)) => return Ok(version),
            Ok(None) => readable += 1,
            // Een te oude key zegt meer dan een los onleesbaar bestand.
            Err(e @ nca::Error::MissingKey(_)) => return Err(e.to_string()),
            Err(e) => problem = problem.or(Some(e)),
        }
    }
    Err(match problem {
        Some(e) if readable == 0 => e.to_string(),
        _ => "niet compleet, het versiebestand ontbreekt".into(),
    })
}

struct Job {
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

impl Job {
    fn copy_folder(&self, source: &Path, target: &Path) -> io::Result<()> {
        let files = ncas(source);
        let sizes = files.iter().map(|f| Ok(fs::metadata(f)?.len())).collect::<io::Result<Vec<_>>>()?;
        self.expect(sizes.iter().sum())?;
        for file in files {
            let name = nca_name(&file).ok_or(io::ErrorKind::InvalidInput)?;
            self.copy(File::open(&file)?, &target.join(name))?;
        }
        Ok(())
    }

    fn copy_zip(&self, source: &Path, target: &Path) -> io::Result<()> {
        let mut zip = zip::ZipArchive::new(io::BufReader::new(File::open(source)?))
            .map_err(|_| io::Error::other("dit is geen geldig zipbestand"))?;
        let mut found = Vec::new();
        for i in 0..zip.len() {
            let entry = zip.by_index_raw(i).map_err(io::Error::other)?;
            // Alleen de herkende naam telt; de map in de zip bepaalt nooit waar iets terechtkomt.
            if let Some(name) = nca_name(Path::new(&entry.name().map_err(io::Error::other)?.replace('\\', "/"))) {
                found.push((i, name, entry.size()));
            }
        }
        self.expect(found.iter().fold(0, |all, (.., size)| all.saturating_add(*size)))?;
        for (i, name, size) in found {
            let entry = zip.by_index(i).map_err(io::Error::other)?;
            // Niet meer uitpakken dan de zip belooft.
            self.copy(entry.take(size), &target.join(name))?;
        }
        Ok(())
    }

    fn expect(&self, total: u64) -> io::Result<()> {
        self.total.store(total, Ordering::Relaxed);
        if total > MAX_TOTAL { Err(io::Error::other("dit is te groot voor firmware")) } else { Ok(()) }
    }

    fn copy(&self, mut from: impl Read, to: &Path) -> io::Result<()> {
        let mut to = File::create(to)?;
        let mut buffer = vec![0; 1 << 20];
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = from.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            to.write_all(&buffer[..n])?;
            self.done.fetch_add(n as u64, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nx::nca::tests::{version_nca, TEST_KEYS};
    use zip::write::SimpleFileOptions;

    #[test]
    fn imports_keys_then_firmware() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store { dir: tmp.path().join("switch") };
        let run = |source: &Path| store.import_firmware(source.into()).result.join().unwrap();
        let (a, b) = ("0123456789abcdef0123456789abcdef.nca", "ffffffffffffffffffffffffffffffff.nca");

        let zip = tmp.path().join("fw.zip");
        let mut out = zip::ZipWriter::new(File::create(&zip).unwrap());
        for (name, data) in [(format!("../../{a}"), version_nca("17.0.1", 0x10)), ("../../kwaad.txt".into(), vec![1])] {
            out.start_file(name, SimpleFileOptions::default()).unwrap();
            out.write_all(&data).unwrap();
        }
        out.finish().unwrap();
        assert!(run(&zip).unwrap_err().contains("eerst je keys"));

        let keys = tmp.path().join("prod.keys");
        fs::write(&keys, "iets = 00").unwrap();
        assert!(store.import_keys(&keys).unwrap_err().contains("header_key"));
        fs::write(&keys, TEST_KEYS).unwrap();
        fs::write(tmp.path().join("title.keys"), "").unwrap();
        store.import_keys(&keys).unwrap();
        store.import_keys(&store.keys_file()).unwrap();
        assert!(store.dir.join("keys/title.keys").exists());

        assert_eq!(run(&zip), Ok("Firmware 17.0.1 is toegevoegd".into()));
        assert!(store.firmware_dir().join(a).exists() && !tmp.path().join("kwaad.txt").exists());
        let status = store.status();
        assert_eq!((status.keys.unwrap().as_str(), status.firmware.unwrap().as_str()), ("in orde, tot en met generatie 16", "versie 17.0.1"));

        // Spellen mogen de gegevens opvragen op het nummer van het pakket.
        let data = store.system_data(&store.keys().unwrap());
        assert_eq!(data.keys().collect::<Vec<_>>(), [&0x0100_0000_0000_0809]);
        assert_eq!(&nca::romfs_file(&*data[&0x0100_0000_0000_0809], |n| n == "file").unwrap()[0x68..0x6E], b"17.0.1");
        drop(data); // Windows vervangt geen map met open bestanden

        // Mislukt een nieuwe poging, dan blijft de oude firmware staan.
        let folder = tmp.path().join("nieuw");
        fs::create_dir_all(folder.join(b)).unwrap();
        fs::write(folder.join(b).join("00"), version_nca("18.0.0", 0x11)).unwrap();
        assert!(run(&folder).unwrap_err().contains("te oud"));
        assert!(run(&tmp.path().join("switch/keys")).unwrap_err().contains("geen .nca"));
        assert_eq!(store.status().firmware, Ok("versie 17.0.1".into()));

        fs::write(folder.join(b).join("00"), version_nca("17.0.2", 0x10)).unwrap();
        assert_eq!(run(&folder), Ok("Firmware 17.0.2 is toegevoegd".into()));
        assert!(store.firmware_dir().join(b).is_file() && !store.firmware_dir().join(a).exists());
        assert!(!store.dir.join("firmware.nieuw").exists() && !store.dir.join("firmware.oud").exists());
    }
}
