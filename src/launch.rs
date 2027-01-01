use crate::config::Config;
use crate::engine::{self, Choice, Installed};
use crate::library::Game;
use crate::nx::{self, Format, Frame, Machine, Pad};
use crate::storage;
use crate::systems::{System, OWN_CORE};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// De gekozen engine van de gebruiker voor deze game, anders de eerste beschikbare.
pub fn choose(config: &Config, system: &System, game: &Game, installed: &Installed) -> Option<Choice> {
    let mut all = engine::choices(system, installed);
    let wanted = config.game_engine.get(&*game.path.to_string_lossy());
    let index = all.iter().position(|c| Some(c.engine) == wanted.map(String::as_str)).unwrap_or(0);
    (!all.is_empty()).then(|| all.swap_remove(index))
}

/// Waarom een game (nog) niet kan starten.
pub fn problem(system: &System, game: &Game, choice: Option<&Choice>, installed: &Installed) -> Option<String> {
    if own_core(system) {
        // Niet openen als dat eerst een download zou starten.
        if game.copy_first || storage::online_only(&game.path) {
            return None;
        }
        return check_switch(&game.path).err();
    }
    choice.is_none().then(|| engine::missing_text(system, installed))
}

pub fn own_core(system: &System) -> bool {
    system.engines.contains(&OWN_CORE)
}

fn check_switch(path: &Path) -> Result<(), String> {
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(0x200).read_to_end(&mut head))
        .map_err(|e| format!("Bestand is niet leesbaar: {e}"))?;
    match nx::identify(&head) {
        Some(Format::Nro) => Ok(()),
        Some(Format::Nsp | Format::Xci) => Err("Herkend, maar onze Switch-kern kan nog geen commerciële games laden".into()),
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
    }
    fn drift(&mut self) -> i32 {
        self.drift.load(Ordering::Relaxed)
    }
    fn pad(&mut self) -> Pad {
        *self.pad.lock().unwrap()
    }
}

/// `sd` is de map die het programma als geheugenkaart ziet, `fps` het hoogste aantal beelden.
pub fn start_own(path: &Path, sd: PathBuf, fps: u32, wake: impl Fn() + Send + 'static) -> Result<Session, String> {
    check_switch(path)?;
    let (path, name) = (path.to_path_buf(), path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    // Begrensd, zodat een programma dat eindeloos schrijft het geheugen niet vult.
    let (tx, text) = sync_channel(256);
    let (frames, pad, stop, progress) = (Arc::default(), Arc::default(), Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
    let drift = Arc::new(AtomicI32::new(0));
    let mut link = Link { drift: drift.clone(), text: tx, frames: Arc::clone(&frames), pad: Arc::clone(&pad), stop: stop.clone(), wake };
    let done = progress.clone();
    let result = std::thread::spawn(move || {
        let stop = link.stop.clone();
        let file = fs::read(path).map_err(|e| format!("Bestand is niet leesbaar: {e}"))?;
        let mut machine = Machine::load_nro(&file, sd).map_err(|e| e.to_string())?;
        drop(file);
        machine.limit_fps(fps);
        // Alles wat vooraf kan gebeurt hier, zodat het spel er straks niet op hoeft te wachten.
        let start = Instant::now();
        machine.prepare(|part| {
            done.store((part * 1000.0) as u32, Ordering::Relaxed);
            (link.wake)();
            !stop.load(Ordering::Relaxed)
        });
        let prepared = (machine.compiled(), start.elapsed());
        done.store(RUNNING, Ordering::Relaxed);
        let start = Instant::now();
        let result = machine.run(&stop, &mut link).map_err(|e| e.to_string());
        let _ = write_report(&name, &machine, prepared, start.elapsed(), &result);
        result
    });
    Ok(Session { text, frames, progress, drift, pad, result, stop })
}

/// Bewaart wat er bij de laatste keer spelen gebeurde, om problemen te kunnen oplossen.
fn write_report(name: &str, machine: &Machine, prepared: (u64, Duration), time: Duration, result: &Result<(), String>) -> io::Result<()> {
    let secs = time.as_secs_f64().max(0.001);
    let (shown, missed) = machine.shown();
    let mut text = format!(
        "Holy Retro Grail {}\nProgramma: {name}\nTijd: {secs:.1} s\nInstructies: {} ({:.0} miljoen/s)\nVooraf vertaald: {} stukken code in {:.2} s\nTijdens het spelen vertaald: {}\nBeelden gemaakt: {} ({:.1}/s)\nBeelden getoond: {shown} ({:.1}/s), niet op tijd: {missed}\nUitkomst: {}\n",
        env!("CARGO_PKG_VERSION"),
        machine.instructions,
        machine.instructions as f64 / secs / 1e6,
        prepared.0,
        prepared.1.as_secs_f64(),
        machine.compiled() - prepared.0,
        machine.frames(),
        machine.frames() as f64 / secs,
        shown as f64 / secs,
        result.as_ref().map_or_else(String::as_str, |_| "goed afgesloten"),
    );
    machine.gaps().for_each(|gap| text.push_str(&format!("Ontbreekt nog: {gap}\n")));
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
