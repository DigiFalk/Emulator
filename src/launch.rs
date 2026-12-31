use crate::config::Config;
use crate::engine::{self, Choice, Installed};
use crate::library::Game;
use crate::nx::{self, Format, Machine};
use crate::systems::{System, OWN_CORE};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, TrySendError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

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
    pub result: JoinHandle<Result<(), String>>,
    pub stop: Arc<AtomicBool>,
}

pub fn start_own(path: &Path, wake: impl Fn() + Send + 'static) -> Result<Session, String> {
    check_switch(path)?;
    let file = fs::read(path).map_err(|e| format!("Bestand is niet leesbaar: {e}"))?;
    let mut machine = Machine::load_nro(&file).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    // Begrensd, zodat een programma dat eindeloos schrijft het geheugen niet vult.
    let (tx, text) = sync_channel(256);
    let stopped = stop.clone();
    let result = std::thread::spawn(move || {
        let result = machine.run(&stopped, |bytes| {
            let mut text = String::from_utf8_lossy(bytes).into_owned();
            while let Err(TrySendError::Full(back)) = tx.try_send(text) {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                text = back;
                std::thread::sleep(Duration::from_millis(5));
            }
            wake();
        });
        result.map_err(|e| e.to_string())
    });
    Ok(Session { text, result, stop })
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
