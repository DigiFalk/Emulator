//! Alles wat specifiek is voor de Switch-engines: keys, firmware en anti-stotter-instellingen.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub struct Paths {
    pub keys: PathBuf,
    pub firmware: PathBuf,
    /// Alleen Eden/Citron: instellingenbestand dat we kunnen bijstellen.
    pub settings: Option<PathBuf>,
}

pub fn paths(engine: &str, exe: &Path) -> Option<Paths> {
    let beside = exe.parent()?;
    if engine == "ryujinx" {
        let portable = beside.join("portable");
        let flatpak = flatpak_dir(exe).map(|d| d.join("config/Ryujinx"));
        let base = if portable.is_dir() { portable } else { flatpak.or_else(|| Some(dirs::config_dir()?.join("Ryujinx")))? };
        return Some(Paths { keys: base.join("system"), firmware: base.join("bis/system/Contents/registered"), settings: None });
    }
    if engine != "eden" && engine != "citron" {
        return None;
    }
    let portable = beside.join("user");
    let (data, config) = if portable.is_dir() {
        (portable.clone(), portable.join("config"))
    } else if let Some(flatpak) = flatpak_dir(exe) {
        (flatpak.join("data").join(engine), flatpak.join("config").join(engine))
    } else if cfg!(windows) {
        let base = dirs::config_dir()?.join(engine);
        (base.clone(), base.join("config"))
    } else {
        (dirs::data_dir()?.join(engine), dirs::config_dir()?.join(engine))
    };
    Some(Paths {
        keys: data.join("keys"),
        firmware: data.join("nand/system/Contents/registered"),
        settings: Some(config.join("qt-config.ini")),
    })
}

fn flatpak_dir(exe: &Path) -> Option<PathBuf> {
    let is_flatpak = exe.parent()?.ends_with("flatpak/exports/bin");
    is_flatpak.then(|| Some(dirs::home_dir()?.join(".var/app").join(exe.file_name()?)))?
}

pub fn has_keys(paths: &Paths) -> bool {
    paths.keys.join("prod.keys").is_file()
}

pub fn has_firmware(paths: &Paths) -> bool {
    fs::read_dir(&paths.firmware)
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("nca")))
}

/// Kopieert de eigen keys uit `bios/switch` naar de engine als ze daar nog niet staan of nieuwer zijn.
pub fn install_keys(bios: &Path, paths: &Paths) -> io::Result<()> {
    for name in ["prod.keys", "title.keys"] {
        let (from, to) = (bios.join(name), paths.keys.join(name));
        if !from.is_file() {
            continue;
        }
        if to.is_file() {
            let newer = fs::metadata(&from)?.modified()? > fs::metadata(&to)?.modified()?;
            if !newer || fs::read(&from)? == fs::read(&to)? {
                continue;
            }
            fs::copy(&to, paths.keys.join(format!("{name}.bak")))?;
        }
        fs::create_dir_all(&paths.keys)?;
        fs::copy(&from, &to)?;
    }
    Ok(())
}

/// Shaders op de achtergrond bouwen en bewaren: dat neemt de meeste haperingen weg.
const TUNING: [(&str, &str); 2] = [("use_asynchronous_shaders", "true"), ("use_disk_shader_cache", "true")];

/// Past de instellingen één keer aan. De back-up is tegelijk de markering dat het gebeurd is,
/// zodat een latere eigen keuze in de engine blijft staan.
pub fn tune(settings: &Path) -> io::Result<bool> {
    let backup = settings.with_extension("ini.origineel");
    if backup.exists() || !settings.is_file() {
        return Ok(false);
    }
    let text = fs::read_to_string(settings)?;
    fs::copy(settings, &backup)?;
    fs::write(settings, tuned(&text))?;
    Ok(true)
}

fn tuned(text: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let start = match lines.iter().position(|l| l.trim() == "[Renderer]") {
        Some(i) => i + 1,
        None => {
            lines.push("[Renderer]".into());
            lines.len()
        }
    };
    for (key, value) in TUNING {
        // Zonder "\default=false" negeert de engine de waarde.
        for (key, value) in [(format!("{key}\\default"), "false"), (key.to_string(), value)] {
            let end = lines[start..].iter().position(|l| l.starts_with('[')).map_or(lines.len(), |i| start + i);
            let line = format!("{key}={value}");
            match lines[start..end].iter().position(|l| l.split('=').next() == Some(key.as_str())) {
                Some(i) => lines[start + i] = line,
                None => lines.insert(start, line),
            }
        }
    }
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_only_touches_its_own_keys() {
        let out = tuned("[Audio]\nuse_asynchronous_shaders=x\n[Renderer]\nuse_asynchronous_shaders\\default=true\nuse_asynchronous_shaders=false\nbackend=1\n[UI]\na=b\n");
        assert!(out.contains("[Audio]\nuse_asynchronous_shaders=x\n[Renderer]\n"));
        assert!(out.contains("use_asynchronous_shaders\\default=false\nuse_asynchronous_shaders=true\nbackend=1\n[UI]\na=b\n"));
        assert_eq!(out.matches("use_disk_shader_cache=true").count(), 1);
        assert_eq!(tuned(&out), out);
        assert!(tuned("").starts_with("[Renderer]\n"));
    }

    #[test]
    fn tunes_once_and_keeps_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let ini = tmp.path().join("qt-config.ini");
        assert!(!tune(&ini).unwrap());
        fs::write(&ini, "[Renderer]\n").unwrap();
        assert!(tune(&ini).unwrap());
        assert_eq!(fs::read_to_string(tmp.path().join("qt-config.ini.origineel")).unwrap(), "[Renderer]\n");
        fs::write(&ini, "[Renderer]\nuse_asynchronous_shaders=false\n").unwrap();
        assert!(!tune(&ini).unwrap());
    }

    #[test]
    fn keys_and_firmware_in_portable_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let bios = tmp.path().join("bios");
        fs::create_dir_all(&bios).unwrap();
        fs::create_dir_all(tmp.path().join("eden/user")).unwrap();
        let p = paths("eden", &tmp.path().join("eden/eden")).unwrap();
        install_keys(&bios, &p).unwrap();
        assert!(!has_keys(&p));
        fs::write(bios.join("prod.keys"), "nep").unwrap();
        install_keys(&bios, &p).unwrap();
        assert!(has_keys(&p) && p.keys.starts_with(tmp.path().join("eden/user")));
        assert!(!has_firmware(&p));
        fs::create_dir_all(p.firmware.join("abc.nca")).unwrap();
        assert!(has_firmware(&p));
    }
}
