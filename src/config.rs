use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineOverride {
    /// Volledig pad naar het programma, als het niet automatisch gevonden wordt.
    pub path: Option<PathBuf>,
    /// Vervangt de standaard opstartopties. `{rom}` wordt het pad naar de game.
    pub args: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Map met daarin `games/`, `bios/` en `engines/`.
    pub root: PathBuf,
    pub fullscreen: bool,
    /// Zet eenmalig de anti-stotter-instellingen van de Switch-engine aan (met back-up).
    pub tune: bool,
    pub engines: BTreeMap<String, EngineOverride>,
    /// Per game (pad) gekozen engine.
    pub game_engine: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            root: home.join("Emulator"),
            fullscreen: true,
            tune: true,
            engines: BTreeMap::new(),
            game_engine: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn default_path() -> PathBuf {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("digifalk-emulator").join("config.toml")
    }

    /// Een ontbrekend bestand geeft de standaardwaarden; een kapot bestand is een fout,
    /// zodat we nooit stilletjes iemands instellingen overschrijven.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{} klopt niet: {e}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{} is niet leesbaar: {e}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self).map_err(io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn games_dir(&self) -> PathBuf {
        self.root.join("games")
    }
    pub fn bios_dir(&self) -> PathBuf {
        self.root.join("bios")
    }
    pub fn engines_dir(&self) -> PathBuf {
        self.root.join("engines")
    }

    pub fn create_folders(&self) -> io::Result<()> {
        // Een bestaande map met een andere naam ("Nintendo Switch") krijgt geen dubbelganger.
        let games = self.games_dir();
        std::fs::create_dir_all(&games)?;
        let present: Vec<&str> = std::fs::read_dir(&games)?
            .flatten()
            .filter_map(|e| crate::systems::from_folder(&e.file_name().to_string_lossy()).map(|s| s.id))
            .collect();
        for system in crate::systems::SYSTEMS.iter().filter(|s| !present.contains(&s.id)) {
            std::fs::create_dir_all(games.join(system.id))?;
        }
        std::fs::create_dir_all(self.bios_dir().join("switch"))?;
        std::fs::create_dir_all(self.engines_dir())
    }
}
