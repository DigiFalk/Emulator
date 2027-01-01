use crate::config::Config;
use crate::engine::{self, Choice, Installed};
use crate::firmware::Store;
use crate::library::{Game, Place};
use crate::network::{Remote, Watch};
use crate::nx::{self, Format, Frame, Machine, Pad};
use crate::retro::{self, Keys};
use crate::sound::Sound;
use crate::storage;
use crate::systems::{System, OWN_CORE};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{self, sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// De gekozen engine van de gebruiker voor deze game, anders de eerste beschikbare.
pub fn choose(config: &Config, system: &System, game: &Game, installed: &Installed) -> Option<Choice> {
    let mut all = engine::choices(system, installed);
    let wanted = config.game_engine.get(&*game.path.to_string_lossy());
    let index = all.iter().position(|c| Some(c.engine) == wanted.map(String::as_str)).unwrap_or(0);
    (!all.is_empty()).then(|| all.swap_remove(index))
}

/// Waarom een game (nog) niet kan starten.
pub fn problem(config: &Config, system: &System, game: &Game, choice: Option<&Choice>, installed: &Installed) -> Option<String> {
    if own_core(system) {
        // Niet openen als dat eerst een download zou starten.
        if game.place != Place::Here || storage::online_only(&game.path) {
            return None;
        }
        return if system.id == "switch" { check_switch(&game.path, &config.switch_store()).err() } else { None };
    }
    choice.is_none().then(|| engine::missing_text(system, installed))
}

pub fn own_core(system: &System) -> bool {
    system.engines.contains(&OWN_CORE)
}

fn check_switch(path: &Path, store: &Store) -> Result<(), String> {
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(0x200).read_to_end(&mut head))
        .map_err(|e| format!("Bestand is niet leesbaar: {e}"))?;
    check_head(&head, store)
}

fn check_head(head: &[u8], store: &Store) -> Result<(), String> {
    match nx::identify(head) {
        Some(Format::Nro) => Ok(()),
        // Het hele spel nalopen kost te veel tijd voor in de lijst; dat gebeurt bij het starten.
        Some(Format::Nsp | Format::Xci) => match store.keys_file().is_file() {
            true => Ok(()),
            false => Err("Voeg eerst je eigen keys toe bij Instellingen > Switch: keys en firmware".into()),
        },
        None => Err("Dit is geen geldig Switch-bestand".into()),
    }
}

/// Een programma dat in onze eigen kern draait.
pub struct Session {
    pub text: Receiver<String>,
    /// Beelden die nog getoond moeten worden, oudste eerst.
    pub frames: Arc<Mutex<VecDeque<Frame>>>,
    /// Hoeveel duizendsten van het voorbereiden klaar zijn; `RUNNING` als het programma draait.
    pub progress: Arc<AtomicU32>,
    /// Zie `Pacer::drift`.
    pub drift: Arc<AtomicI32>,
    pub pad: Arc<Mutex<Pad>>,
    pub result: JoinHandle<Result<(), String>>,
    pub stop: Arc<AtomicBool>,
    /// Aan: het spel staat stil tot dit weer uit gaat.
    pub pause: Arc<AtomicBool>,
    /// Alleen bij een spel dat tijdens het spelen van het netwerk leest.
    pub watch: Option<Arc<Watch>>,
    /// Verslag voor als het spel vastzit of gestopt is.
    pub report: Arc<Mutex<String>>,
}

/// Meer wachtende beelden bewaren we niet; dan is het venster bijvoorbeeld verborgen.
const MAX_WAITING: usize = 4;
pub const RUNNING: u32 = u32::MAX;

struct Link<F> {
    text: SyncSender<String>,
    frames: Arc<Mutex<VecDeque<Frame>>>,
    drift: Arc<AtomicI32>,
    pad: Arc<Mutex<Pad>>,
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    wake: F,
}

impl<F: Fn()> nx::Host for Link<F> {
    fn text(&mut self, bytes: &[u8]) {
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        while let Err(TrySendError::Full(back)) = self.text.try_send(text) {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            text = back;
            std::thread::sleep(Duration::from_millis(5));
        }
        (self.wake)();
    }
    fn frame(&mut self, frame: Frame) {
        let mut frames = self.frames.lock().unwrap();
        if frames.len() == MAX_WAITING {
            frames.pop_front();
        }
        frames.push_back(frame);
        drop(frames);
        (self.wake)();
        // De kern wacht hier op ons, dus dit is meteen de pauzeknop.
        while self.pause.load(Ordering::Relaxed) && !self.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn drift(&mut self) -> i32 {
        self.drift.load(Ordering::Relaxed)
    }
    fn pad(&mut self) -> Pad {
        *self.pad.lock().unwrap()
    }
}

/// Zet een Switch-programma klaar: homebrew of een eigen spel.
fn load_switch(path: &Path, config: &SwitchFiles, network: Option<(Arc<Watch>, Arc<AtomicBool>)>) -> Result<Machine, String> {
    let unreadable = |e: &dyn std::fmt::Display| format!("Bestand is niet leesbaar: {e}");
    let file = match network {
        Some((watch, stop)) => Arc::new(Remote::open(path, watch, stop).map_err(|e| unreadable(&e))?),
        None => fs::File::open(path).and_then(nx::nca::from_file).map_err(|e| unreadable(&e))?,
    };
    let head = file.bytes(0, file.size().min(0x200)).map_err(|e| unreadable(&e))?;
    check_head(&head, &config.store)?;
    if nx::identify(&head) == Some(Format::Nro) {
        let program = file.bytes(0, file.size()).map_err(|e| unreadable(&e))?;
        return Machine::load_nro(&program, config.sd.clone()).map_err(|e| e.to_string());
    }
    let keys = config.store.keys().map_err(|e| format!("Je keys zijn niet te gebruiken: {e}"))?;
    let game = nx::Game::open(file, &keys)?;
    let mut machine = Machine::load_game(game, config.sd.clone(), config.saves.clone()).map_err(|e| e.to_string())?;
    // Ons eigen lettertype, voor als de firmware er geen heeft.
    let font = eframe::egui::FontDefinitions::default().font_data.remove("Ubuntu-Light").map_or_else(Vec::new, |f| (*f.font).as_ref().to_vec());
    machine.set_system(config.store.system_data(&keys), font);
    Ok(machine)
}

/// Waar de bestanden van de Switch op dit apparaat staan.
pub struct SwitchFiles {
    store: Store,
    /// De map die het programma als geheugenkaart ziet.
    sd: PathBuf,
    saves: PathBuf,
    volume: u32,
}

impl SwitchFiles {
    pub fn new(config: &Config) -> Self {
        Self { store: config.switch_store(), sd: config.switch_sd_dir(), saves: config.saves_dir().join("switch"), volume: config.volume }
    }

    /// Voor een proef: stil, en met een eigen plek zodat de voortgang van de gebruiker onaangeroerd blijft.
    pub fn apart(self, dir: &Path) -> Self {
        Self { sd: dir.join("sd"), saves: dir.join("saves"), volume: 0, ..self }
    }
}

/// `fps` is het hoogste aantal beelden; bij `network` letten we op haperingen.
pub fn start_own(path: &Path, files: SwitchFiles, network: bool, fps: u32, wake: impl Fn() + Send + 'static) -> Session {
    let watch = network.then(Arc::<Watch>::default);
    let (path, name) = (path.to_path_buf(), path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    // Begrensd, zodat een programma dat eindeloos schrijft het geheugen niet vult.
    let (tx, text) = sync_channel(256);
    let (frames, pad, stop, progress) = (Arc::default(), Arc::default(), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let drift = Arc::new(AtomicI32::new(0));
    let pause = Arc::new(AtomicBool::new(false));
    let mut link = Link { pause: pause.clone(), drift: drift.clone(), text: tx, frames: Arc::clone(&frames), pad: Arc::clone(&pad), stop: stop.clone(), wake };
    let done = progress.clone();
    let seen = watch.clone();
    let report = Arc::<Mutex<String>>::default();
    let written = report.clone();
    let result = std::thread::spawn(move || {
        let stop = link.stop.clone();
        let mut machine = load_switch(&path, &files, seen.map(|w| (w, stop.clone())))?;
        machine.limit_fps(fps);
        machine.hasty();
        // In de hand tekenen spellen grover, maar met minder werk voor de videokaart.
        if std::env::var("HRG_GEDOKT").map_or(true, |v| v != "0") {
            machine.dock();
        }
        // Alles wat vooraf kan gebeurt hier, zodat het spel er straks niet op hoeft te wachten.
        let start = Instant::now();
        machine.prepare(|part| {
            done.store((part * 1000.0) as u32, Ordering::Relaxed);
            (link.wake)();
            !stop.load(Ordering::Relaxed)
        });
        let heading = format!(
            "Holy Retro Grail {}\nProgramma: {name}\nVooraf vertaald: {} stukken code in {:.2} s\n",
            env!("CARGO_PKG_VERSION"),
            machine.compiled(),
            start.elapsed().as_secs_f64(),
        );
        done.store(RUNNING, Ordering::Relaxed);
        let mut host = Loud { link: &mut link, volume: files.volume, speaker: None, heading, report: written, log: Log::new() };
        let result = machine.run(&stop, &mut host).map_err(|e| e.to_string());
        host.save_report(&machine.report(), result.as_ref().map_or_else(String::as_str, |_| "goed afgesloten"));
        result
    });
    Session { text, frames, progress, drift, pad, result, stop, pause, watch, report }
}

/// Oude consoles lopen altijd op hun eigen tempo van 60 beelden per seconde.
pub const RETRO_FPS: u32 = 60;

/// Waar een spel zijn voortgang bewaart.
pub struct SaveFile {
    path: PathBuf,
    /// Zo noemen andere emulators hem; daar beginnen we mee als we zelf nog niets hebben.
    others: [PathBuf; 2],
}

impl SaveFile {
    pub fn new(config: &Config, system: &System, game: &Path) -> Self {
        let mut name = game.file_stem().unwrap_or_default().to_os_string();
        name.push(".sav");
        Self { path: config.saves_dir().join(system.id).join(name), others: [game.with_extension("sav"), game.with_extension("srm")] }
    }

    /// Is er wel een bestand maar lukt het lezen niet, dan stoppen we: anders raakt het overschreven.
    fn load(&self) -> Result<Option<Vec<u8>>, String> {
        for path in std::iter::once(&self.path).chain(&self.others) {
            match fs::read(path) {
                Ok(data) => return Ok(Some(data)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Je opgeslagen spel is niet leesbaar: {e}\n{}", path.display())),
            }
        }
        Ok(None)
    }

    fn store(&self, data: &[u8]) -> Result<(), String> {
        let write = || {
            fs::create_dir_all(self.path.parent().unwrap_or(Path::new(".")))?;
            let tmp = self.path.with_extension("sav.tmp");
            fs::write(&tmp, data)?;
            fs::rename(tmp, &self.path)
        };
        write().map_err(|e: io::Error| format!("Opslaan is mislukt: {e}\n{}", self.path.display()))
    }
}

/// Start een spel voor een van de oude consoles in onze eigen kern.
pub fn start_retro(path: &Path, save: SaveFile, volume: u32, wake: impl Fn() + Send + 'static) -> Session {
    let (path, name) = (path.to_path_buf(), path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let (tx, text) = sync_channel(256);
    let (frames, pad, stop, drift) = (Arc::default(), Arc::default(), Arc::new(AtomicBool::new(false)), Arc::new(AtomicI32::new(0)));
    let progress = Arc::new(AtomicU32::new(0));
    let pause = Arc::new(AtomicBool::new(false));
    let mut link = Link { pause: pause.clone(), drift: drift.clone(), text: tx, frames: Arc::clone(&frames), pad: Arc::clone(&pad), stop: stop.clone(), wake };
    let done = progress.clone();
    let result = std::thread::spawn(move || {
        let old = save.load()?;
        let mut core = retro::open(retro::read_rom(&path)?, old.as_deref())?;
        done.store(RUNNING, Ordering::Relaxed);
        let mut report = RetroReport::default();
        let result = play_retro(&mut *core, &save, volume, &mut link, &mut report);
        let _ = report.write(&name, &result);
        result
    });
    Session { text, frames, progress, drift, pad, result, stop, pause, watch: None, report: Arc::default() }
}

/// Welke Switch-knoppen welke knop van een Game Boy indrukken. `L` en `R` heeft
/// alleen de Advance.
const RETRO_BUTTONS: [(&str, u64, u16); 10] = {
    use nx::input::button::*;
    [
        ("A", A, Keys::A),
        ("B", B | Y, Keys::B),
        ("L", L | ZL, Keys::L),
        ("R", R | ZR, Keys::R),
        ("Start", PLUS, Keys::START),
        ("Select", MINUS, Keys::SELECT),
        ("Omhoog", UP, Keys::UP),
        ("Omlaag", DOWN, Keys::DOWN),
        ("Links", LEFT, Keys::LEFT),
        ("Rechts", RIGHT, Keys::RIGHT),
    ]
};

/// De knoppen van een console, met de Switch-knoppen waar ze onder zitten.
pub fn console_buttons(system: &str) -> Vec<(&'static str, u64)> {
    if system == "switch" {
        return crate::gamepad::BUTTONS.iter().map(|b| (b.1, b.0)).collect();
    }
    let missing = if system == "gba" { 0 } else { Keys::L | Keys::R };
    RETRO_BUTTONS.iter().filter(|b| b.2 & missing == 0).map(|b| (b.0, b.1)).collect()
}

fn retro_keys(pad: &Pad) -> Keys {
    let mut keys = RETRO_BUTTONS.iter().filter(|(_, from, _)| pad.buttons & from != 0).fold(0, |all, (_, _, to)| all | to);
    for (on, key) in [(pad.left[0] > 0.5, Keys::RIGHT), (pad.left[0] < -0.5, Keys::LEFT), (pad.left[1] > 0.5, Keys::UP), (pad.left[1] < -0.5, Keys::DOWN)] {
        keys |= if on { key } else { 0 };
    }
    // Tegelijk links en rechts kon op het echte apparaat niet; sommige spellen raken ervan in de war.
    for pair in [Keys::LEFT | Keys::RIGHT, Keys::UP | Keys::DOWN] {
        if keys & pair == pair {
            keys &= !pair;
        }
    }
    Keys(keys)
}

#[derive(Default)]
struct RetroReport {
    frames: u64,
    /// Beelden die te laat klaar waren.
    late: u64,
    /// Langste tijd die één beeld kostte.
    slowest: Duration,
    time: Duration,
    sound: String,
}

impl RetroReport {
    fn write(&self, name: &str, result: &Result<(), String>) -> io::Result<()> {
        let text = format!(
            "Holy Retro Grail {}\nSpel: {name}\nBeelden: {} in {:.1} s, te laat: {}\nLangste rekentijd voor een beeld: {:.1} ms (er is 16,7 ms)\nGeluid: {}\nUitkomst: {}\n",
            env!("CARGO_PKG_VERSION"),
            self.frames,
            self.time.as_secs_f64(),
            self.late,
            self.slowest.as_secs_f64() * 1000.0,
            self.sound,
            result.as_ref().map_or_else(String::as_str, |_| "goed afgesloten"),
        );
        let log = log_path();
        fs::create_dir_all(log.parent().unwrap_or(Path::new(".")))?;
        fs::write(log, text)
    }
}

/// De oude consoles maakten 59,73 beelden per seconde, wij tonen er 60.
const RETRO_RATE: f64 = retro::RATE as f64 * RETRO_FPS as f64 / 59.7275;

/// De luidspreker, die vanzelf terugkomt als het apparaat even weg was.
struct Speaker {
    source: f64,
    volume: u32,
    sound: Result<Sound, String>,
    /// Wanneer we kijken of het apparaat er (nog) is.
    check: Instant,
    reopen: bool,
}

impl Speaker {
    fn new(source: f64, volume: u32) -> Self {
        // Zonder geluidsapparaat speelt het spel gewoon stil door.
        let sound = if volume > 0 { Sound::open(source, volume) } else { Err("uit".into()) };
        Self { source, volume, sound, check: Instant::now(), reopen: false }
    }

    fn push(&mut self, samples: &[[f32; 2]]) {
        if let Ok(sound) = &mut self.sound {
            sound.push(samples);
        }
        if self.check.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.check = Instant::now();
        if self.reopen {
            self.sound = Sound::open(self.source, self.volume);
            self.reopen = self.sound.is_err();
        } else if self.sound.as_ref().is_ok_and(Sound::lost) {
            self.reopen = true;
            self.sound = Err("apparaat verdwenen".into());
        }
    }

    fn report(&self) -> String {
        match &self.sound {
            Ok(sound) => format!("aan, {} keer onderbroken", sound.gaps()),
            Err(e) => e.clone(),
        }
    }
}

/// Een Switch-spel met geluid. De luidspreker gaat pas open als het spel geluid maakt.
struct Loud<'a, F> {
    link: &'a mut Link<F>,
    volume: u32,
    speaker: Option<Speaker>,
    /// Regels die boven elk verslag staan.
    heading: String,
    report: Arc<Mutex<String>>,
    log: Log,
}

/// Schrijft het verslag naast het spel: een bestand wegschrijven kost meer tijd dan een half beeld.
struct Log(Option<(mpsc::Sender<String>, JoinHandle<()>)>);

impl Log {
    fn new() -> Self {
        let (to, texts) = mpsc::channel::<String>();
        Self(Some((to, thread::spawn(move || texts.iter().for_each(|text| drop(write_report(&text)))))))
    }
}

impl Drop for Log {
    /// Het laatste verslag moet er staan als het spel stopt.
    fn drop(&mut self) {
        if let Some((to, writer)) = self.0.take() {
            drop(to);
            let _ = writer.join();
        }
    }
}

impl<F: Fn()> Loud<'_, F> {
    fn save_report(&mut self, text: &str, result: &str) {
        let sound = self.speaker.as_ref().map_or("niet gebruikt".into(), Speaker::report);
        let text = format!("{}Uitkomst: {result}\nGeluid: {sound}\n{text}", self.heading);
        if let Some((to, _)) = &self.log.0 {
            let _ = to.send(text.clone());
        }
        *self.report.lock().unwrap() = text;
    }
}

impl<F: Fn()> nx::Host for Loud<'_, F> {
    fn text(&mut self, bytes: &[u8]) {
        self.link.text(bytes);
    }
    fn frame(&mut self, frame: Frame) {
        self.link.frame(frame);
    }
    fn report(&mut self, text: String, stuck: bool) {
        self.save_report(&text, if stuck { "bezig, maar er komen geen nieuwe beelden" } else { "bezig" });
        (self.link.wake)();
    }
    fn sound(&mut self, samples: &nx::audio::Chunk) {
        self.speaker.get_or_insert_with(|| Speaker::new(nx::audio::RATE as f64, self.volume)).push(samples);
    }
    fn drift(&mut self) -> i32 {
        self.link.drift()
    }
    fn pad(&mut self) -> Pad {
        self.link.pad()
    }
}

fn play_retro<F: Fn()>(core: &mut dyn retro::Core, file: &SaveFile, volume: u32, link: &mut Link<F>, report: &mut RetroReport) -> Result<(), String> {
    use nx::Host;
    // Zonder geluidsapparaat speelt het spel gewoon stil door.
    let mut sound = Speaker::new(RETRO_RATE, volume);
    let colors = retro::Colors::new(core.washed());
    let (width, height) = core.size();
    let (mut samples, mut unsaved, mut quiet) = (Vec::new(), None, 0);
    let start = Instant::now();
    let mut next = start;
    while !link.stop.load(Ordering::Relaxed) {
        let begin = Instant::now();
        let keys = retro_keys(&link.pad());
        core.frame(keys);
        samples.clear();
        core.take_sound(&mut samples);
        sound.push(&samples);
        link.frame(Frame { width, height, pixels: colors.convert(core.screen()) });
        report.slowest = report.slowest.max(begin.elapsed());
        report.frames += 1;
        // Een spel schrijft in stukjes; pas als het een halve seconde stil is zetten we het op schijf.
        quiet += 1;
        if let Some(data) = core.take_save(false) {
            (unsaved, quiet) = (Some(data), 0);
        }
        if quiet > 30 {
            if let Some(data) = unsaved.take() {
                file.store(&data)?;
            }
        }
        next += Duration::from_nanos((1e9 / RETRO_FPS as f64 * (1.0 + link.drift() as f64 / 1e6)) as u64);
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            report.late += 1;
            // Ver achter, bijvoorbeeld na slaapstand: niet gaan inhalen.
            if now - next > Duration::from_millis(100) {
                next = now;
            }
        }
    }
    if let Some(data) = unsaved {
        file.store(&data)?;
    }
    report.time = start.elapsed();
    report.sound = sound.report();
    Ok(())
}

/// Bewaart wat er bij de laatste keer spelen gebeurde, om problemen te kunnen oplossen.
fn write_report(text: &str) -> io::Result<()> {
    let log = log_path();
    fs::create_dir_all(log.parent().unwrap_or(Path::new(".")))?;
    fs::write(log, text)
}

pub fn log_path() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("digifalk-emulator").join("laatste-game.log")
}

pub fn command(config: &Config, choice: &Choice, rom: &Path) -> Command {
    let ra_cfg = log_path().with_file_name("retroarch.cfg");
    let mut cmd = Command::new(&choice.exe);
    cmd.args(engine::arguments(config, choice, rom, &ra_cfg));
    if let Some(dir) = choice.exe.parent() {
        cmd.current_dir(dir);
    }
    cmd
}

pub fn start(config: &Config, choice: &Choice, rom: &Path) -> io::Result<Child> {
    let log = log_path();
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    if choice.engine == "retroarch" {
        fs::write(log.with_file_name("retroarch.cfg"), engine::retroarch_config(config))?;
    }
    make_executable(&choice.exe);
    let file = fs::File::create(&log)?;
    let mut cmd = command(config, choice, rom);
    cmd.stdin(Stdio::null()).stdout(file.try_clone()?).stderr(file);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x8000;
        cmd.creation_flags(ABOVE_NORMAL_PRIORITY_CLASS);
    }
    cmd.spawn()
}

/// Gedownloade AppImages missen vaak het uitvoerrecht.
fn make_executable(_exe: &Path) {
    #[cfg(unix)]
    if _exe.extension().is_some_and(|e| e.eq_ignore_ascii_case("appimage")) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(_exe) {
            let _ = fs::set_permissions(_exe, fs::Permissions::from_mode(meta.permissions().mode() | 0o100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_matches_what_the_game_gets() {
        for (system, count) in [("gb", 8), ("gba", 10)] {
            let buttons = console_buttons(system);
            assert_eq!(buttons.len(), count);
            for (name, targets) in buttons {
                let wanted = RETRO_BUTTONS.iter().find(|b| b.0 == name).unwrap().2;
                for bit in (0..64).map(|i| 1 << i).filter(|bit| targets & bit != 0) {
                    assert_eq!(retro_keys(&Pad { buttons: bit, ..Default::default() }).0, wanted, "{name}");
                }
            }
        }
        assert_eq!(console_buttons("switch").len(), 16);
    }
}
