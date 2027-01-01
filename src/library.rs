use crate::config::Folder;
use crate::storage;
use crate::systems::{self, System};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Game {
    pub name: String,
    pub path: PathBuf,
    pub title_id: Option<u64>,
    pub place: Place,
}

/// Waar een game staat, en dus hoe hij start.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Place {
    /// Op dit apparaat, of de gebruiker wil nooit kopiëren.
    #[default]
    Here,
    /// Op het netwerk of in de cloud: eerst meten of rechtstreeks spelen kan.
    Remote,
    /// De gebruiker wil altijd eerst kopiëren.
    CopyFirst,
}

#[derive(Clone, Default, Debug)]
pub struct Shelf {
    pub games: Vec<Game>,
    /// Switch-updates en -DLC: geen losse games, maar te installeren in de engine.
    pub addons: Vec<PathBuf>,
    /// Gecomprimeerde Switch-bestanden (.nsz/.xcz).
    pub compressed: usize,
}

const MAX_DEPTH: usize = 5;

pub type Shelves = BTreeMap<&'static str, Shelf>;

/// Doorzoekt één map: met submappen per console, of zelf de map van één console ("D:\\Switch").
pub fn scan_folder(folder: &Folder) -> Shelves {
    let name = folder.path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut shelves = match systems::from_folder(&name) {
        Some(system) => {
            let mut files = Vec::new();
            walk(&folder.path, MAX_DEPTH, &mut files);
            let mut shelves = Shelves::new();
            add_files(system, files, shelves.entry(system.id).or_default());
            shelves
        }
        None => scan(&folder.path),
    };
    let place = match folder.copy_first {
        Some(true) => Place::CopyFirst,
        None if storage::is_remote(&folder.path) => Place::Remote,
        _ => Place::Here,
    };
    shelves.values_mut().flat_map(|s| &mut s.games).for_each(|g| g.place = place);
    sort(&mut shelves);
    shelves
}

/// Voegt de vondsten van meerdere mappen samen.
pub fn merge(all: impl IntoIterator<Item = Shelves>) -> Shelves {
    let mut out = Shelves::new();
    for (id, shelf) in all.into_iter().flatten() {
        let into = out.entry(id).or_default();
        into.games.extend(shelf.games);
        into.addons.extend(shelf.addons);
        into.compressed += shelf.compressed;
    }
    for shelf in out.values_mut() {
        // Dezelfde map kan twee keer in de lijst staan, bijvoorbeeld via een bovenliggende map.
        let mut seen = HashSet::new();
        shelf.games.retain(|g| seen.insert(g.path.clone()));
        shelf.addons.sort();
        shelf.addons.dedup();
    }
    sort(&mut out);
    out
}

fn sort(shelves: &mut Shelves) {
    for shelf in shelves.values_mut() {
        shelf.games.sort_by_cached_key(|g| (g.name.to_lowercase(), g.path.clone()));
    }
}

fn scan(games_dir: &Path) -> Shelves {
    let mut shelves = Shelves::new();
    let mut loose = Vec::new();
    for entry in std::fs::read_dir(games_dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            loose.push(entry.path());
            continue;
        }
        if let Some(system) = systems::from_folder(&entry.file_name().to_string_lossy()) {
            let mut files = Vec::new();
            walk(&entry.path(), MAX_DEPTH, &mut files);
            add_files(system, files, shelves.entry(system.id).or_default());
        }
    }
    // Losse bestanden horen bij een console als maar één console dat soort bestand kent.
    for path in loose.into_iter().filter(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))) {
        let ext = extension(&path);
        let mut owners = systems::SYSTEMS.iter().filter(|s| s.extensions.contains(&ext.as_str()));
        if let (Some(system), None) = (owners.next(), owners.next()) {
            add_files(system, vec![path], shelves.entry(system.id).or_default());
        }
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
        shelf.games.push(Game { name: clean_name(&stem), path, title_id, place: Place::Here });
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
        put("Los spel.gba", "");
        put("onduidelijk.iso", "");
        put(".verborgen.gba", "");

        let shelves = scan_folder(&Folder { path: tmp.path().into(), copy_first: Some(true) });
        assert!(shelves["switch"].games.iter().all(|g| g.place == Place::CopyFirst));
        let switch = &shelves["switch"];
        assert_eq!(switch.games.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["alpha", "Beta"]);
        assert_eq!((switch.addons.len(), switch.compressed), (2, 1));
        assert_eq!(shelves["ps1"].games.len(), 1);
        assert_eq!((shelves.len(), shelves["gba"].games.len()), (3, 1));

        // Een extra map die zelf van één console is, en die dubbel gevonden wordt.
        let single = || scan_folder(&Folder { path: tmp.path().join("Nintendo Switch"), copy_first: None });
        let all = merge([single(), shelves, single()]);
        assert_eq!((all["switch"].games.len(), all["switch"].addons.len(), all["ps1"].games.len()), (2, 2, 1));
        assert_eq!(all["switch"].games[0].name, "alpha");
    }

    #[test]
    fn missing_folder_is_empty() {
        assert!(scan(Path::new("/bestaat/niet")).is_empty());
    }
}
