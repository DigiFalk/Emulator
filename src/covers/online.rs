//! Covers van internet, zonder account:
//! - Wii, GameCube en DS via GameTDB, op de code die in de game zelf staat;
//! - de andere consoles via de verzameling van libretro (RetroArch), op naam.
//!
//! De dienst ziet daardoor welke covers worden opgehaald, verder sturen we niets mee.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const INDEX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_IMAGE: u64 = 20 << 20;
const MAX_INDEX: u64 = 64 << 20;

/// Verzamelingen van libretro per console.
fn collections(system: &str) -> &'static [&'static str] {
    match system {
        "wiiu" => &["Nintendo_-_Wii_U"],
        "wii" => &["Nintendo_-_Wii"],
        "gamecube" => &["Nintendo_-_GameCube"],
        "n64" => &["Nintendo_-_Nintendo_64"],
        "snes" => &["Nintendo_-_Super_Nintendo_Entertainment_System"],
        "nes" => &["Nintendo_-_Nintendo_Entertainment_System"],
        "nds" => &["Nintendo_-_Nintendo_DS"],
        "gba" => &["Nintendo_-_Game_Boy_Advance"],
        "gb" => &["Nintendo_-_Game_Boy", "Nintendo_-_Game_Boy_Color"],
        "ps1" => &["Sony_-_PlayStation"],
        "ps2" => &["Sony_-_PlayStation_2"],
        "psp" => &["Sony_-_PlayStation_Portable"],
        "xbox" => &["Microsoft_-_Xbox"],
        "dreamcast" => &["Sega_-_Dreamcast"],
        "megadrive" => &["Sega_-_Mega_Drive_-_Genesis"],
        _ => &[],
    }
}

/// Namen van alle covers van één verzameling, doorzoekbaar op titel.
struct Index(HashMap<String, Vec<String>>);

/// Titel zonder regio, leestekens en hoofdletters: "Legend of Zelda, The - X (USA)" en
/// "The Legend of Zelda: X" worden gelijk.
fn title_key(name: &str) -> String {
    let cut = name.find(['(', '[']).filter(|i| *i > 0).unwrap_or(name.len());
    let title = name[..cut].to_lowercase().replace(" & ", " and ").replace(" _ ", " and ");
    let words: String = title.replace(", the", "").replace(", de ", " ");
    let words = words.trim().strip_prefix("the ").unwrap_or(words.trim());
    words.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Zo schrijft libretro tekens die niet in een bestandsnaam mogen.
fn safe(name: &str) -> String {
    name.replace(['&', '*', '/', ':', '`', '<', '>', '?', '\\', '|', '"'], "_")
}

impl Index {
    fn new(names: impl Iterator<Item = String>) -> Self {
        let mut all: HashMap<String, Vec<String>> = HashMap::new();
        for name in names {
            let key = title_key(&name);
            if !key.is_empty() {
                all.entry(key).or_default().push(name);
            }
        }
        Self(all)
    }

    /// Liefst precies dezelfde naam, anders dezelfde titel uit de best passende regio.
    fn find(&self, stem: &str) -> Option<&str> {
        let wanted = safe(stem);
        let all = self.0.get(&title_key(&wanted))?;
        let regions = ["Europe", "USA", "World", "Japan"];
        let score = |name: &str| {
            if name == wanted {
                return 0;
            }
            let shared = regions.iter().any(|r| name.contains(r) && stem.contains(r));
            let extra = ["Beta", "Proto", "Demo", "Virtual Console", "Hack", "Pirate"].iter().any(|w| name.contains(w)) as usize;
            let region = regions.iter().position(|r| name.contains(r)).unwrap_or(regions.len());
            1 + extra * 20 + (!shared as usize) * 10 + region
        };
        all.iter().min_by_key(|n| (score(n), n.len())).map(String::as_str)
    }
}

pub struct Online {
    cache: PathBuf,
    agent: ureq::Agent,
    indexes: HashMap<&'static str, Option<Index>>,
}

impl Online {
    pub fn new(cache: PathBuf) -> Self {
        let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(true)
            .timeout_global(Some(Duration::from_secs(30)))
            .user_agent("emulator-covers")
            .build();
        Self { cache, agent: config.into(), indexes: HashMap::new() }
    }

    /// `open`: of het bestand zelf gelezen mag worden om de spelcode te zien.
    pub fn find(&mut self, system: &'static str, game: &Path, open: bool) -> Option<Vec<u8>> {
        if let Some(code) = open.then(|| File::open(game).ok()).flatten().and_then(|f| game_code(system, f)) {
            if let Some(image) = gametdb(system, &code).iter().find_map(|url| self.image(url, system, &code)) {
                return Some(image);
            }
        }
        let stem = game.file_stem()?.to_str()?;
        for name in collections(system) {
            if !self.indexes.contains_key(name) {
                let index = self.index(name);
                self.indexes.insert(name, index);
            }
            let Some(found) = self.indexes[name].as_ref().and_then(|i| i.find(stem)).map(str::to_string) else { continue };
            let base = format!("https://raw.githubusercontent.com/libretro-thumbnails/{name}/master/Named_Boxarts/");
            let url = |file: &str| base.clone() + &encode(file);
            let cached = format!("{name} {found}");
            let image = self.image(&url(&format!("{found}.png")), system, &cached)?;
            // Sommige namen zijn een verwijzing: een klein tekstbestand met de echte naam.
            match pointer(&image) {
                Some(real) => return self.image(&url(real), system, &format!("{name} {}", real.trim_end_matches(".png"))),
                None => return Some(image),
            }
        }
        None
    }

    fn get(&self, url: &str, limit: u64) -> Option<Vec<u8>> {
        let mut answer = self.agent.get(url).call().ok()?;
        answer.body_mut().with_config().limit(limit).read_to_vec().ok()
    }

    /// Haalt een plaatje één keer op en bewaart het.
    fn image(&self, url: &str, system: &str, name: &str) -> Option<Vec<u8>> {
        let dir = self.cache.join(system);
        let file = dir.join(safe(name) + ".png");
        if let Ok(data) = fs::read(&file) {
            return Some(data);
        }
        // Een foutpagina of iets anders dat geen plaatje is, bewaren we niet.
        let data = self.get(url, MAX_IMAGE).filter(|d| image::guess_format(d).is_ok() || pointer(d).is_some())?;
        let _ = fs::create_dir_all(&dir).and_then(|_| write(&file, &data));
        Some(data)
    }

    fn index(&self, name: &str) -> Option<Index> {
        let file = self.cache.join(format!("{name}.lijst"));
        let saved = || Some(Index::new(fs::read_to_string(&file).ok()?.lines().map(String::from)));
        let age = fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        if age.is_some_and(|a| a < INDEX_AGE) {
            return saved();
        }
        let url = format!("https://api.github.com/repos/libretro-thumbnails/{name}/git/trees/master:Named_Boxarts");
        let Some(names) = self.get(&url, MAX_INDEX).and_then(|data| parse_tree(&data)) else {
            return saved(); // liever een oude lijst dan geen
        };
        let _ = fs::create_dir_all(&self.cache).and_then(|_| write(&file, names.join("\n").as_bytes()));
        Some(Index::new(names.into_iter()))
    }
}

fn pointer(data: &[u8]) -> Option<&str> {
    std::str::from_utf8(data).ok().filter(|t| t.len() < 300 && t.ends_with(".png") && !t.contains(['/', '\n']))
}

fn write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let part = path.with_extension("deel");
    fs::write(&part, data)?;
    fs::rename(part, path)
}

fn parse_tree(data: &[u8]) -> Option<Vec<String>> {
    let json: serde_json::Value = serde_json::from_slice(data).ok()?;
    let name = |e: &serde_json::Value| Some(e.get("path")?.as_str()?.strip_suffix(".png")?.to_string());
    Some(json.get("tree")?.as_array()?.iter().filter_map(name).filter(|n| !n.contains('\n')).collect())
}

fn encode(name: &str) -> String {
    name.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// De code van het spel, zoals die op het doosje en in GameTDB staat ("RMCP01").
fn game_code(system: &str, mut file: impl Read + Seek) -> Option<String> {
    let mut head = vec![0; 0x210];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    let (at, length) = match (system, &head[..4]) {
        ("nds", _) => (0xC, 4),
        ("wii" | "gamecube", b"WBFS") => (0x200, 6),
        ("wii" | "gamecube", b"RVZ\x01" | b"WIA\x01") => (0x58, 6),
        ("wii" | "gamecube", _) => (0, 6),
        _ => return None,
    };
    let code = std::str::from_utf8(&head[at..at + length]).ok()?;
    code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()).then(|| code.into())
}

fn gametdb(system: &str, code: &str) -> Vec<String> {
    // GameCube staat bij GameTDB onder Wii.
    let kind = if system == "nds" { "ds" } else { "wii" };
    let own = match code.as_bytes()[3] {
        b'E' => "US",
        b'J' => "JA",
        b'K' => "KO",
        b'D' => "DE",
        b'F' => "FR",
        b'I' => "IT",
        b'S' => "ES",
        b'H' => "NL",
        _ => "EN",
    };
    let mut regions = vec![own];
    regions.extend(["EN", "US"].iter().filter(|r| **r != own));
    // De grote covers van DS zijn JPEG; de kleine (coverS) zijn er als reserve.
    let forms: &[_] = if system == "nds" { &[("cover", "jpg"), ("coverS", "png")] } else { &[("cover", "png")] };
    let url = |(form, end): &(&str, &str), r: &str| format!("https://art.gametdb.com/{kind}/{form}/{r}/{code}.{end}");
    forms.iter().flat_map(|f| regions.iter().map(move |r| url(f, r))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn matches_titles_and_regions() {
        let names = [
            "Advance Wars (USA)",
            "Advance Wars (Europe) (En,Fr,De,Es)",
            "Advance Wars (Europe) (En,Fr,De,Es) (Virtual Console)",
            "Advance Wars 2 - Black Hole Rising (USA)",
            "Legend of Zelda, The - A Link to the Past _ Four Swords (USA)",
            "Mario _ Luigi - Superstar Saga (Europe)",
        ];
        let index = Index::new(names.iter().map(|n| n.to_string()));
        for (stem, expected) in [
            ("Advance Wars (USA)", Some(0)),
            ("advance_wars", Some(1)),
            ("Advance Wars (USA) (Rev 1)", Some(0)),
            ("Advance Wars 2: Black Hole Rising", Some(3)),
            ("The Legend of Zelda - A Link to the Past & Four Swords", Some(4)),
            ("Mario & Luigi - Superstar Saga (USA)", Some(5)),
            ("Mario and Luigi Superstar Saga", Some(5)),
            ("Advance", None),
            ("Advance Wars 3", None),
        ] {
            assert_eq!(index.find(stem), expected.map(|i: usize| names[i]), "{stem}");
        }
    }

    #[test]
    fn reads_codes_and_lists() {
        let file = |at: usize, code: &[u8], magic: &[u8]| {
            let mut f = vec![0; 0x300];
            f[at..at + code.len()].copy_from_slice(code);
            f[..magic.len()].copy_from_slice(magic);
            Cursor::new(f)
        };
        assert_eq!(game_code("wii", file(0, b"RMCP01", b"")).as_deref(), Some("RMCP01"));
        assert_eq!(game_code("wii", file(0x200, b"RMCP01", b"WBFS")).as_deref(), Some("RMCP01"));
        assert_eq!(game_code("gamecube", file(0x58, b"GALE01", b"RVZ\x01")).as_deref(), Some("GALE01"));
        assert_eq!(game_code("nds", file(0xC, b"AMCP", b"")).as_deref(), Some("AMCP"));
        assert_eq!(game_code("wii", file(0, b"", b"")), None);
        assert_eq!(gametdb("wii", "RMCH01")[0], "https://art.gametdb.com/wii/cover/NL/RMCH01.png");
        assert_eq!(parse_tree(br#"{"tree":[{"path":"A (USA).png"},{"path":"x.txt"}]}"#), Some(vec!["A (USA)".into()]));
        assert_eq!(parse_tree(br#"{"message":"rate limit"}"#), None);
        assert_eq!(encode("A & B (USA).png"), "A%20%26%20B%20%28USA%29.png");
    }

    // Echt downloaden; draait alleen op verzoek (`cargo test -- --ignored`).

    #[test]
    #[ignore = "heeft internet nodig"]
    fn online_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        // Zonder lijst wordt die ook echt opgehaald.
        if let Some(names) = std::env::var_os("COVER_LIST") {
            fs::copy(names, tmp.path().join("Nintendo_-_Game_Boy_Advance.lijst")).unwrap();
        }
        let mut online = Online::new(tmp.path().into());
        for game in ["Advance Wars (USA).gba", "Advance Wars (Europe).gba"] {
            let image = online.find("gba", Path::new(game), false).expect(game);
            assert_eq!(&image[1..4], b"PNG", "{game}");
        }
    }

    #[test]
    #[ignore = "heeft internet nodig"]
    fn online_by_code() {
        let tmp = tempfile::tempdir().unwrap();
        let online = Online::new(tmp.path().into());
        for (system, code) in [("wii", "RMCP01"), ("gamecube", "GALE01"), ("nds", "AMCP")] {
            let found = gametdb(system, code).iter().any(|url| online.image(url, system, code).is_some());
            assert!(found, "{system} {code}");
        }
    }
}
