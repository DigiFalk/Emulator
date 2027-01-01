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

/// Extra map met games: een andere schijf, een netwerkschijf of een map uit de cloud.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
    /// Games eerst naar de eigen schijf kopiëren. Leeg: alleen bij netwerk en cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_first: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Map met daarin `games/`, `bios/` en `engines/`.
    pub root: PathBuf,
    pub fullscreen: bool,
    /// Hooguit zoveel beelden per seconde, in een vast ritme: 30 of 60.
    pub fps: u32,
    pub look: LookChoice,
    /// Beeld van oude consoles glad vergroten in plaats van losse blokjes.
    pub upscale: bool,
    /// Volume van onze eigen kernen, 0 tot 100.
    pub volume: u32,
    /// Hoeveel GB aan gekopieerde games we bewaren.
    pub cache_gb: u64,
    /// Games als 3D-hoesjes op een rij in plaats van tegels.
    pub carousel: bool,
    /// Covers ophalen van internet.
    pub online_covers: bool,
    /// Laatst gespeelde games, nieuwste eerst.
    pub recent: Vec<PathBuf>,
    pub folders: Vec<Folder>,
    /// Hoe snel dit apparaat is; leeg tot de eerste start.
    pub device: Option<crate::device::Measured>,
    /// Eigen knopindeling per controller.
    pub buttons: crate::gamepad::Layouts,
    /// Eigen toetsen: naam van de Switch-knop naar naam van de toets.
    pub keyboard: BTreeMap<String, String>,
    pub engines: BTreeMap<String, EngineOverride>,
    /// Per game (pad) gekozen engine.
    pub game_engine: BTreeMap<String, String>,
}

/// Licht of donker marmer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LookChoice {
    #[default]
    System,
    Light,
    Dark,
}

impl LookChoice {
    pub fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "zoals het apparaat",
            Self::Light => "licht: wit marmer met goud",
            Self::Dark => "donker: zwart marmer met goud",
        }
    }
    pub fn preference(self) -> eframe::egui::ThemePreference {
        match self {
            Self::System => eframe::egui::ThemePreference::System,
            Self::Light => eframe::egui::ThemePreference::Light,
            Self::Dark => eframe::egui::ThemePreference::Dark,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            root: home.join("Emulator"),
            fullscreen: true,
            fps: 30,
            look: LookChoice::System,
            upscale: true,
            volume: 100,
            cache_gb: 50,
            carousel: true,
            online_covers: true,
            folders: Vec::new(),
            recent: Vec::new(),
            device: None,
            buttons: BTreeMap::new(),
            keyboard: BTreeMap::new(),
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
    /// Alle mappen waar games in kunnen staan, de eigen map eerst.
    pub fn game_folders(&self) -> Vec<Folder> {
        let own = Folder { path: self.games_dir(), copy_first: None };
        std::iter::once(own).chain(self.folders.iter().cloned()).collect()
    }
    /// Kopieën van games uit het netwerk en de cloud; altijd op de eigen schijf.
    pub fn cache_dir() -> PathBuf {
        dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("digifalk-emulator").join("games")
    }
    /// Eigen plaatjes: `covers/<console>/<bestandsnaam van de game>.png`.
    pub fn covers_dir(&self) -> PathBuf {
        self.root.join("covers")
    }
    pub fn covers_cache_dir() -> PathBuf {
        Self::cache_dir().with_file_name("covers")
    }
    pub fn bios_dir(&self) -> PathBuf {
        self.root.join("bios")
    }
    /// Eigen keys en firmware van de gebruiker.
    pub fn switch_store(&self) -> crate::firmware::Store {
        crate::firmware::Store { dir: self.root.join("switch") }
    }
    /// Map die programma's als de geheugenkaart van de Switch zien.
    pub fn switch_sd_dir(&self) -> PathBuf {
        self.root.join("switch-sd")
    }
    /// Opgeslagen spellen: `saves/<console>/<bestandsnaam van de game>.sav`.
    pub fn saves_dir(&self) -> PathBuf {
        self.root.join("saves")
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
        std::fs::create_dir_all(self.bios_dir())?;
        std::fs::create_dir_all(self.engines_dir())
    }
}
