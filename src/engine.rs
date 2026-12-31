//! Vindt de geïnstalleerde engines en bouwt de opdracht om een game te starten.

use crate::config::Config;
use crate::library::walk;
use crate::systems::System;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Engine {
    pub id: &'static str,
    pub name: &'static str,
    /// Bestandsnamen zonder .exe/.AppImage, in kleine letters.
    names: &'static [&'static str],
    flatpak: Option<&'static str>,
    args: &'static [&'static str],
}

macro_rules! eng {
    ($id:literal, $name:literal, $names:expr, $flatpak:expr, $args:expr) => {
        Engine { id: $id, name: $name, names: &$names, flatpak: $flatpak, args: &$args }
    };
}

pub const ENGINES: &[Engine] = &[
    eng!("eden", "Eden", ["eden"], Some("dev.eden_emu.eden"), ["-f", "-g", "{rom}"]),
    eng!("citron", "Citron", ["citron", "citron-neo"], None, ["-f", "-g", "{rom}"]),
    eng!("ryujinx", "Ryujinx", ["ryujinx"], Some("io.github.ryubing.Ryujinx"), ["--fullscreen", "{rom}"]),
    eng!("cemu", "Cemu", ["cemu"], Some("info.cemu.Cemu"), ["-f", "-g", "{rom}"]),
    eng!("dolphin", "Dolphin", ["dolphin", "dolphin-emu"], Some("org.DolphinEmu.dolphin-emu"),
        ["-b", "-C", "Dolphin.Display.Fullscreen=True", "-e", "{rom}"]),
    eng!("pcsx2", "PCSX2", ["pcsx2-qt", "pcsx2"], Some("net.pcsx2.PCSX2"), ["-batch", "-fullscreen", "--", "{rom}"]),
    eng!("ppsspp", "PPSSPP", ["ppssppwindows64", "ppssppsdl", "ppssppqt", "ppsspp"], Some("org.ppsspp.PPSSPP"), ["--fullscreen", "{rom}"]),
    eng!("xemu", "xemu", ["xemu"], Some("app.xemu.xemu"), ["-full-screen", "-dvd_path", "{rom}"]),
    eng!("retroarch", "RetroArch", ["retroarch"], Some("org.libretro.RetroArch"),
        ["-f", "--appendconfig", "{racfg}", "-L", "{core}", "{rom}"]),
];

pub fn get(id: &str) -> Option<&'static Engine> {
    ENGINES.iter().find(|e| e.id == id)
}

/// Gevonden programma's per engine-id.
pub type Installed = BTreeMap<&'static str, PathBuf>;

pub fn detect(config: &Config) -> Installed {
    let mut local = Vec::new();
    walk(&config.engines_dir(), 3, &mut local);
    local.sort();
    let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if cfg!(target_os = "linux") {
        path_dirs.push("/var/lib/flatpak/exports/bin".into());
        if let Some(data) = dirs::data_dir() {
            path_dirs.push(data.join("flatpak/exports/bin"));
        }
    }
    let mut found = Installed::new();
    for engine in ENGINES {
        let manual = config.engines.get(engine.id).and_then(|o| o.path.clone()).filter(|p| p.is_file());
        let path = manual
            .or_else(|| local.iter().find(|p| matches(engine, p)).cloned())
            .or_else(|| {
                path_dirs.iter().find_map(|dir| {
                    let names = engine.names.iter().copied().chain(["Ryujinx"].into_iter().filter(|_| engine.id == "ryujinx"));
                    names
                        .chain(engine.flatpak)
                        .map(|n| dir.join(if cfg!(windows) { format!("{n}.exe") } else { n.to_string() }))
                        .find(|p| p.is_file())
                })
            });
        if let Some(path) = path {
            found.insert(engine.id, path);
        }
    }
    found
}

fn matches(engine: &Engine, path: &Path) -> bool {
    let file = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if cfg!(windows) {
        return file.strip_suffix(".exe").is_some_and(|n| engine.names.contains(&n));
    }
    if let Some(stem) = file.strip_suffix(".appimage") {
        // Bijv. "Eden-Linux-v1.2-amd64.AppImage"
        return engine.names.iter().any(|n| {
            stem.strip_prefix(n).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()))
        });
    }
    engine.names.contains(&file.as_str())
}

/// Een engine die deze console kan draaien, plus eventueel de RetroArch-core.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub engine: &'static str,
    pub exe: PathBuf,
    pub core: Option<PathBuf>,
}

/// Alle bruikbare engines voor een console, in volgorde van voorkeur.
pub fn choices(system: &System, installed: &Installed) -> Vec<Choice> {
    system
        .engines
        .iter()
        .filter_map(|spec| {
            let (id, core) = spec.split_once(':').map_or((*spec, None), |(e, c)| (e, Some(c)));
            let exe = installed.get(id)?.clone();
            let core = match core {
                Some(name) => Some(find_core(&exe, name)?),
                None => None,
            };
            Some(Choice { engine: get(id)?.id, exe, core })
        })
        .collect()
}

fn find_core(exe: &Path, core: &str) -> Option<PathBuf> {
    let file = format!("{core}_libretro.{}", if cfg!(windows) { "dll" } else { "so" });
    let mut dirs_to_try = vec![exe.parent()?.join("cores")];
    dirs_to_try.extend(dirs::config_dir().map(|d| d.join("retroarch/cores")));
    dirs_to_try.extend(dirs::home_dir().map(|d| d.join(".var/app/org.libretro.RetroArch/config/retroarch/cores")));
    dirs_to_try.push("/usr/lib/libretro".into());
    dirs_to_try.push("/usr/lib/x86_64-linux-gnu/libretro".into());
    dirs_to_try.into_iter().map(|d| d.join(&file)).find(|p| p.is_file())
}

/// Wat er mist als `choices` niets oplevert.
pub fn missing_text(system: &System, installed: &Installed) -> String {
    let core = system.engines.iter().find_map(|s| s.split_once(':'));
    if let (Some((engine, core)), true) = (core, installed.contains_key("retroarch")) {
        return format!("Installeer de core \"{core}\" in {engine}");
    }
    let mut names: Vec<&str> =
        system.engines.iter().filter_map(|s| get(s.split(':').next().unwrap_or(s))).map(|e| e.name).collect();
    names.dedup();
    format!("Zet {} in de map engines", names.join(" of "))
}

/// Instellingen voor RetroArch die alleen voor deze start gelden.
pub fn retroarch_config(config: &Config) -> String {
    let bios = config.bios_dir().to_string_lossy().replace('\\', "/");
    format!("system_directory = \"{bios}\"\nconfig_save_on_exit = \"false\"\n")
}

pub fn arguments(config: &Config, choice: &Choice, rom: &Path, retroarch_cfg: &Path) -> Vec<std::ffi::OsString> {
    let custom = config.engines.get(choice.engine).and_then(|o| o.args.clone());
    let template = custom.unwrap_or_else(|| {
        get(choice.engine).map(|e| e.args.iter().map(|s| s.to_string()).collect()).unwrap_or_default()
    });
    template
        .into_iter()
        .map(|arg| match arg.as_str() {
            "{rom}" => rom.into(),
            "{racfg}" => retroarch_cfg.into(),
            "{core}" => choice.core.clone().unwrap_or_default().into(),
            _ => arg.replace("{rom}", &rom.to_string_lossy()).into(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::EngineOverride, systems};
    use std::fs;

    #[test]
    fn every_system_has_known_engines() {
        for s in systems::SYSTEMS {
            for e in s.engines {
                assert!(get(e.split(':').next().unwrap()).is_some(), "{e}");
            }
        }
    }

    #[test]
    fn finds_engine_in_folder_and_builds_command() {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = Config { root: tmp.path().into(), ..Default::default() };
        let dir = config.engines_dir().join("mijn eden");
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(if cfg!(windows) { "eden.exe" } else { "Eden-Linux-v1-amd64.AppImage" });
        fs::write(&exe, "").unwrap();
        fs::write(dir.join(if cfg!(windows) { "eden-cli.exe" } else { "eden-cli" }), "").unwrap();

        let choice = choices(systems::get("switch").unwrap(), &detect(&config)).remove(0);
        assert_eq!((choice.engine, &choice.exe), ("eden", &exe));
        let rom = Path::new("map met spaties/Spel.nsp");
        assert_eq!(arguments(&config, &choice, rom, Path::new("")), ["-f", "-g", "map met spaties/Spel.nsp"]);

        config.engines.insert("eden".into(), EngineOverride { path: None, args: Some(vec!["--game={rom}".into()]) });
        assert_eq!(arguments(&config, &choice, Path::new("a.nsp"), Path::new("")), ["--game=a.nsp"]);
    }

    #[cfg(not(windows))]
    #[test]
    fn appimage_names_need_a_boundary() {
        let eden = get("eden").unwrap();
        assert!(matches(eden, Path::new("eden.AppImage")));
        assert!(!matches(eden, Path::new("edenberg.AppImage")));
        assert!(!matches(eden, Path::new("eden-cli")));
    }
}
