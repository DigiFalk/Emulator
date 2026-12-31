use crate::systems::{self, System};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub name: String,
    pub path: PathBuf,
    pub title_id: Option<u64>,
}

#[derive(Default, Debug)]
pub struct Shelf {
    pub games: Vec<Game>,
    /// Switch-updates en -DLC: geen losse games, maar te installeren in de engine.
    pub addons: Vec<PathBuf>,
    /// Gecomprimeerde Switch-bestanden (.nsz/.xcz).
    pub compressed: usize,
}

const MAX_DEPTH: usize = 5;

pub fn scan(games_dir: &Path) -> BTreeMap<&'static str, Shelf> {
    let mut shelves: BTreeMap<&'static str, Shelf> = BTreeMap::new();
    for entry in std::fs::read_dir(games_dir).into_iter().flatten().flatten() {
        if let Some(system) = systems::from_folder(&entry.file_name().to_string_lossy()) {
            let mut files = Vec::new();
            walk(&entry.path(), MAX_DEPTH, &mut files);
            add_files(system, files, shelves.entry(system.id).or_default());
        }
    }
    for shelf in shelves.values_mut() {
        shelf.games.sort_by_cached_key(|g| (g.name.to_lowercase(), g.path.clone()));
    }
    shelves
}

pub fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        // Verborgen bestanden, waaronder de "._"-resten van macOS op exFAT-kaarten.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                walk(&path, depth - 1, out);
            }
        } else {
            out.push(path);
        }
    }
}

fn extension(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

fn add_files(system: &System, files: Vec<PathBuf>, shelf: &mut Shelf) {
    let in_playlist: HashSet<PathBuf> = files.iter().filter(|f| extension(f) == "m3u").flat_map(|f| playlist(f)).collect();
    for path in files {
        let ext = extension(&path);
        if system.id == "switch" && (ext == "nsz" || ext == "xcz") {
            shelf.compressed += 1;
            continue;
        }
        if !system.extensions.contains(&ext.as_str()) || in_playlist.contains(&path) {
            continue;
        }
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let title_id = if system.id == "switch" { title_id(&stem) } else { None };
        // Bij Switch eindigt het ID van een basisgame op 000; updates op 800, DLC op de rest.
        if title_id.is_some_and(|id| id & 0xFFF != 0) {
            shelf.addons.push(path);
            continue;
        }
        shelf.games.push(Game { name: clean_name(&stem), path, title_id });
    }
}

fn playlist(m3u: &Path) -> Vec<PathBuf> {
    let dir = m3u.parent().unwrap_or(Path::new(""));
    let text = std::fs::read(m3u).unwrap_or_default();
    String::from_utf8_lossy(&text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| dir.join(l))
        .collect()
}

/// Zoekt `[0100XXXXXXXXXXXX]` in een bestandsnaam.
pub fn title_id(stem: &str) -> Option<u64> {
    stem.split('[')
        .skip(1)
        .filter_map(|part| part.split_once(']').map(|(id, _)| id))
        .find(|id| id.len() == 16 && id.starts_with("01"))
        .and_then(|id| u64::from_str_radix(id, 16).ok())
}

/// "Mijn_Game (Europe) [0100…][v0]" wordt "Mijn Game".
pub fn clean_name(stem: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::new();
    for c in stem.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(if c == '_' { ' ' } else { c }),
            _ => {}
        }
    }
    let name = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() { stem.to_string() } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn names_and_ids() {
        assert_eq!(clean_name("Mijn_Game (Europe) [0100ABCD12340000][v0]"), "Mijn Game");
        assert_eq!(clean_name("[alleen tags]"), "[alleen tags]");
        assert_eq!(title_id("X [v0][0100abcd12340000]"), Some(0x0100ABCD12340000));
        assert_eq!(title_id("X [0100]"), None);
    }

    #[test]
    fn sorts_into_shelves() {
        let tmp = tempfile::tempdir().unwrap();
        let put = |p: &str, text: &str| {
            let p = tmp.path().join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        };
        put("Nintendo Switch/b/Beta [0100ABCD12340000][v0].XCI", "");
        put("Nintendo Switch/b/Beta [0100ABCD12340800][v65536].nsp", "");
        put("Nintendo Switch/b/Beta DLC [0100ABCD12341001][v0].nsp", "");
        put("Nintendo Switch/alpha.nsp", "");
        put("Nintendo Switch/._alpha.nsp", "");
        put("Nintendo Switch/klein.nsz", "");
        put("ps1/Game.m3u", "Game (Disc 1).cue\r\nGame (Disc 2).cue\r\n");
        put("ps1/Game (Disc 1).cue", "");
        put("ps1/Game (Disc 1).bin", "");
        put("ps1/Game (Disc 2).cue", "");
        put("onbekend/x.nsp", "");

        let shelves = scan(tmp.path());
        let switch = &shelves["switch"];
        assert_eq!(switch.games.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["alpha", "Beta"]);
        assert_eq!((switch.addons.len(), switch.compressed), (2, 1));
        assert_eq!(shelves["ps1"].games.len(), 1);
        assert_eq!(shelves.len(), 2);
    }

    #[test]
    fn missing_folder_is_empty() {
        assert!(scan(Path::new("/bestaat/niet")).is_empty());
    }
}
