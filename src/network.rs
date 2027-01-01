//! Rechtstreeks spelen vanaf het netwerk: vooraf meten of het snel genoeg is, en tijdens het
//! spelen merken dat het hapert.

use crate::nx::nca::Source;
use crate::storage;
use std::collections::VecDeque;
use std::fs::{self, File};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MB: f64 = 1e6;
const BLOCK: usize = 1 << 20;
/// Zo lang meten we hooguit, en zoveel blokken minstens.
const TEST_TIME: Duration = Duration::from_millis(2500);
const MIN_BLOCKS: usize = 6;
const MAX_BLOCKS: usize = 64;
/// Kleine bestanden zijn zo binnen; daarvoor is meten zonde van de tijd.
const SMALL: u64 = 16 << 20;
/// Duurt één blok zo lang, dan merk je dat in het spel.
const LONG_BLOCK: Duration = Duration::from_millis(400);

/// Hoeveel megabyte per seconde een console van zijn eigen schijf of kaart leest, met wat speling.
/// Leeg als het spel bij het starten in één keer in het geheugen gaat.
fn needed(system: &str) -> Option<f64> {
    Some(match system {
        "switch" => 25.0,
        "wiiu" => 22.0,
        "wii" | "xbox" => 12.0,
        "ps2" => 10.0,
        "gamecube" => 6.0,
        "psp" | "dreamcast" => 4.0,
        "ps1" => 2.0,
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
pub enum Advice {
    /// Snel genoeg: speel vanaf het netwerk.
    Direct,
    /// Er staat al een kopie op de eigen schijf.
    Copied(PathBuf),
    /// Eerst kopiëren, met de reden.
    Copy(String),
}

pub struct Test {
    pub stop: Arc<AtomicBool>,
    pub result: JoinHandle<Result<Advice, String>>,
}

pub fn start_test(system: &'static str, game: PathBuf, cache: PathBuf) -> Test {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let result = std::thread::spawn(move || {
        test(system, &game, &cache, &stopped).map_err(|e| format!("De game is niet te lezen vanaf het netwerk: {e}\n{}", game.display()))
    });
    Test { stop, result }
}

fn test(system: &str, game: &Path, cache: &Path, stop: &AtomicBool) -> io::Result<Advice> {
    if let Some(copy) = storage::copied(game, cache)? {
        return Ok(Advice::Copied(copy));
    }
    let Some(needed) = needed(system) else { return Ok(Advice::Direct) };
    // Bij een disc-game staat de inhoud vaak in een ander bestand dan het lijstje.
    let mut size = (0, game.to_path_buf());
    for part in storage::all_parts(game)? {
        size = size.max((fs::metadata(&part)?.len(), part));
    }
    let (size, file) = size;
    if size < SMALL {
        return Ok(Advice::Direct);
    }
    Ok(judge(system, needed, &measure(&mut File::open(file)?, size, stop)?))
}

/// Leest blokken op willekeurige plekken, zoals een spel doet. Zo telt ook niet mee wat nog in het
/// geheugen van dit apparaat of het begin van het bestand staat.
fn measure(file: &mut (impl Read + Seek), size: u64, stop: &AtomicBool) -> io::Result<Vec<Duration>> {
    let random = RandomState::new();
    let mut buffer = vec![0; BLOCK];
    let (start, mut times) = (Instant::now(), Vec::new());
    while times.len() < MIN_BLOCKS || start.elapsed() < TEST_TIME && times.len() < MAX_BLOCKS {
        if stop.load(Ordering::Relaxed) || times.len() > 1 && start.elapsed() > 3 * TEST_TIME {
            break;
        }
        let at = random.hash_one(times.len()) % (size / BLOCK as u64) * BLOCK as u64;
        let begin = Instant::now();
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut buffer)?;
        times.push(begin.elapsed());
    }
    Ok(times)
}

fn judge(system: &str, needed: f64, times: &[Duration]) -> Advice {
    let name = crate::systems::get(system).map_or(system, |s| s.name);
    let total: f64 = times.iter().map(Duration::as_secs_f64).sum();
    let speed = (times.len() * BLOCK) as f64 / MB / total.max(1e-6);
    let longest = times.iter().max().copied().unwrap_or_default();
    let number = |v: f64| format!("{v:.1}").replace('.', ",");
    if speed < needed {
        return Advice::Copy(format!(
            "Je netwerk haalt nu {} MB per seconde; {name} heeft er {needed:.0} nodig. Rechtstreeks spelen zou haperen, daarom komt de game eerst op je eigen schijf.",
            number(speed)
        ));
    }
    if longest > LONG_BLOCK {
        return Advice::Copy(format!(
            "Je netwerk is snel genoeg, maar valt af en toe stil (tot {} seconden). Dat zou je merken tijdens het spelen, daarom komt de game eerst op je eigen schijf.",
            number(longest.as_secs_f64())
        ));
    }
    Advice::Direct
}

/// Zo vaak haperen binnen deze tijd is te veel.
const TOO_OFTEN: usize = 3;
const WITHIN: Duration = Duration::from_secs(30);
/// Zo lang wachten op één stukje valt direct op.
const STALLED: Duration = Duration::from_secs(2);
/// Kiest de speler voor doorspelen, dan vragen we het voorlopig niet weer.
const QUIET: Duration = Duration::from_secs(300);

/// Houdt tijdens het spelen bij of het netwerk het bijhoudt.
#[derive(Default)]
pub struct Watch(Mutex<Seen>);

#[derive(Default)]
struct Seen {
    slow: VecDeque<Instant>,
    /// Begin van het stukje waar het spel nu op wacht.
    waiting: Option<Instant>,
    quiet_until: Option<Instant>,
    /// De game staat intussen op de eigen schijf.
    local: Option<PathBuf>,
}

impl Watch {
    fn begin(&self, now: Instant) {
        self.0.lock().unwrap().waiting = Some(now);
    }

    fn end(&self, now: Instant, bytes: usize) {
        let mut seen = self.0.lock().unwrap();
        let Some(begin) = seen.waiting.take() else { return };
        // Een groot stuk mag langer duren.
        let allowed = Duration::from_millis(250) + Duration::from_secs_f64(bytes as f64 / (10.0 * MB));
        if now - begin > allowed {
            seen.slow.push_back(now);
            if seen.slow.len() > TOO_OFTEN {
                seen.slow.pop_front();
            }
        }
    }

    /// Hapert het zo dat we de speler een keuze moeten geven?
    pub fn trouble(&self, now: Instant) -> bool {
        let seen = self.0.lock().unwrap();
        if seen.local.is_some() || seen.quiet_until.is_some_and(|t| now < t) {
            return false;
        }
        let often = seen.slow.len() >= TOO_OFTEN && seen.slow.front().is_some_and(|t| now - *t < WITHIN);
        often || seen.waiting.is_some_and(|t| now - t > STALLED)
    }

    pub fn play_on(&self, now: Instant) {
        let mut seen = self.0.lock().unwrap();
        seen.slow.clear();
        seen.quiet_until = Some(now + QUIET);
    }

    /// Laat het lopende spel voortaan uit deze kopie lezen.
    pub fn move_to(&self, copy: PathBuf) {
        self.0.lock().unwrap().local = Some(copy);
    }
}

/// Een bestand op het netwerk. Valt de verbinding weg, dan proberen we het opnieuw in plaats van
/// het spel te laten vastlopen.
pub struct Remote {
    /// Waar het nu staat, en het open bestand als de verbinding er is.
    file: Mutex<(PathBuf, Option<File>)>,
    size: u64,
    watch: Arc<Watch>,
    stop: Arc<AtomicBool>,
}

/// Zo lang blijven we het proberen als de verbinding weg is.
const PATIENCE: Duration = Duration::from_secs(600);
const RETRY: Duration = Duration::from_millis(500);

impl Remote {
    pub fn open(path: &Path, watch: Arc<Watch>, stop: Arc<AtomicBool>) -> io::Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { file: Mutex::new((path.into(), Some(file))), size, watch, stop })
    }

    fn try_read(&self, (path, file): &mut (PathBuf, Option<File>), at: u64, out: &mut [u8]) -> io::Result<()> {
        if let Some(copy) = self.watch.0.lock().unwrap().local.as_ref().filter(|copy| *copy != path) {
            (*path, *file) = (copy.clone(), None);
        }
        if file.is_none() {
            let new = File::open(path)?;
            if new.metadata()?.len() != self.size {
                return Err(io::Error::other("het bestand is intussen veranderd"));
            }
            *file = Some(new);
        }
        let open = file.as_mut().expect("net geopend");
        open.seek(SeekFrom::Start(at))?;
        open.read_exact(out)
    }
}

impl Source for Remote {
    fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<()> {
        if at.checked_add(out.len() as u64).is_none_or(|end| end > self.size) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut file = self.file.lock().unwrap();
        for (i, part) in out.chunks_mut(4 * BLOCK).enumerate() {
            let begin = Instant::now();
            self.watch.begin(begin);
            let result = loop {
                match self.try_read(&mut file, at + (i * 4 * BLOCK) as u64, part) {
                    Err(e) if self.stop.load(Ordering::Relaxed) || begin.elapsed() > PATIENCE => break Err(e),
                    Err(_) => {
                        file.1 = None;
                        std::thread::sleep(RETRY);
                    }
                    ok => break ok,
                }
            };
            self.watch.end(Instant::now(), part.len());
            result?;
        }
        Ok(())
    }
    fn size(&self) -> u64 {
        self.size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_or_shaky_networks_copy_first_and_say_why() {
        let ms = Duration::from_millis;
        assert_eq!(judge("switch", 25.0, &[ms(10); 20]), Advice::Direct);
        let Advice::Copy(why) = judge("switch", 25.0, &[ms(100); 20]) else { panic!() };
        assert!(why.contains("10,5 MB") && why.contains("25 nodig") && why.contains("Nintendo Switch"), "{why}");
        // Dezelfde snelheid is voor een PlayStation ruim genoeg.
        assert_eq!(judge("ps1", 2.0, &[ms(100); 20]), Advice::Direct);
        let mut shaky = [ms(5); 40];
        shaky[7] = ms(800);
        let Advice::Copy(why) = judge("switch", 25.0, &shaky) else { panic!() };
        assert!(why.contains("valt af en toe stil (tot 0,8 seconden)"), "{why}");
    }

    #[test]
    fn test_prefers_an_existing_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (game, cache) = (tmp.path().join("spel.nsp"), tmp.path().join("cache"));
        let run = |system| start_test(system, game.clone(), cache.clone()).result.join().unwrap();
        assert!(run("switch").unwrap_err().contains("niet te lezen"));
        fs::write(&game, vec![1; SMALL as usize + 5]).unwrap();
        assert!(matches!(run("switch"), Ok(Advice::Direct | Advice::Copy(_))));
        assert_eq!(run("gba"), Ok(Advice::Direct));
        let copy = storage::start_copy(game.clone(), cache.clone(), 1 << 30).result.join().unwrap().unwrap();
        assert_eq!(run("switch"), Ok(Advice::Copied(copy)));
    }

    #[test]
    fn notices_hiccups_but_does_not_nag() {
        let (watch, start) = (Watch::default(), Instant::now());
        let at = |ms: u64| start + Duration::from_millis(ms);
        let read = |from: u64, to: u64, bytes| {
            watch.begin(at(from));
            watch.end(at(to), bytes);
        };
        read(0, 100, BLOCK);
        read(100, 500, 4 * BLOCK); // groot stuk, dus dit mag
        read(1000, 1900, BLOCK);
        read(2000, 2900, BLOCK);
        assert!(!watch.trouble(at(3000)));
        read(3000, 3900, BLOCK);
        assert!(watch.trouble(at(4000)));
        assert!(!watch.trouble(at(40_000)), "lang geleden telt niet meer");
        watch.play_on(at(40_000));
        watch.begin(at(50_000));
        assert!(!watch.trouble(at(60_000)));
        assert!(watch.trouble(at(400_000)), "na een tijd mag het weer");
    }

    #[test]
    fn survives_a_lost_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("spel.nsp");
        fs::write(&path, b"abcdef").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let remote = Remote::open(&path, Arc::default(), stop.clone()).unwrap();
        // Verbinding weg en even later weer terug.
        remote.file.lock().unwrap().1 = None;
        fs::rename(&path, tmp.path().join("weg")).unwrap();
        let back = std::thread::spawn({
            let (from, to) = (tmp.path().join("weg"), path.clone());
            move || {
                std::thread::sleep(Duration::from_millis(100));
                fs::rename(from, to).unwrap();
            }
        });
        let mut out = [0; 3];
        remote.read_at(2, &mut out).unwrap();
        assert_eq!(&out, b"cde");
        back.join().unwrap();
        // Naar een kopie op de eigen schijf, zonder dat het spel iets merkt.
        let copy = tmp.path().join("kopie.nsp");
        fs::write(&copy, b"ABCDEF").unwrap();
        remote.watch.move_to(copy.clone());
        fs::remove_file(&path).unwrap();
        remote.read_at(2, &mut out).unwrap();
        assert_eq!(&out, b"CDE");
        remote.file.lock().unwrap().1 = None;
        fs::remove_file(&copy).unwrap();
        stop.store(true, Ordering::Relaxed);
        assert!(remote.read_at(0, &mut out).is_err(), "stoppen wacht niet op het netwerk");
    }
}
