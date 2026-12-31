use crate::config::Config;
use crate::engine::{self, Choice, Installed};
use crate::library::Game;
use crate::switch;
use crate::systems::System;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// De gekozen engine van de gebruiker voor deze game, anders de eerste beschikbare.
pub fn choose(config: &Config, system: &System, game: &Game, installed: &Installed) -> Option<Choice> {
    let mut all = engine::choices(system, installed);
    let wanted = config.game_engine.get(&*game.path.to_string_lossy());
    let index = all.iter().position(|c| Some(c.engine) == wanted.map(String::as_str)).unwrap_or(0);
    (!all.is_empty()).then(|| all.swap_remove(index))
}

/// Waarom een game (nog) niet kan starten.
pub fn problems(config: &Config, system: &System, choice: Option<&Choice>, installed: &Installed) -> Vec<String> {
    let Some(choice) = choice else { return vec![engine::missing_text(system, installed)] };
    let mut out = Vec::new();
    if let (true, Some(paths)) = (system.id == "switch", switch::paths(choice.engine, &choice.exe)) {
        if !switch::has_keys(&paths) && !config.bios_dir().join("switch/prod.keys").is_file() {
            out.push("Zet je eigen prod.keys in bios/switch".into());
        }
        if !switch::has_firmware(&paths) {
            let name = engine::get(choice.engine).map_or("", |e| e.name);
            out.push(format!("Firmware niet gevonden: installeer die in {name}"));
        }
    }
    out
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

pub fn start(config: &Config, system: &System, choice: &Choice, rom: &Path) -> io::Result<Child> {
    let log = log_path();
    if let Some(dir) = log.parent() {
        fs::create_dir_all(dir)?;
    }
    if choice.engine == "retroarch" {
        fs::write(log.with_file_name("retroarch.cfg"), engine::retroarch_config(config))?;
    }
    if let (true, Some(paths)) = (system.id == "switch", switch::paths(choice.engine, &choice.exe)) {
        switch::install_keys(&config.bios_dir().join("switch"), &paths)?;
        if let (true, Some(settings)) = (config.tune, &paths.settings) {
            // Afstellen is een extraatje: als het mislukt moet de game nog steeds starten.
            if let Err(e) = switch::tune(settings) {
                eprintln!("Afstellen mislukt: {e}");
            }
        }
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
