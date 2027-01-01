//! Plaatjes bij games. Eerst van het eigen apparaat: een plaatje naast de game of in `covers/`, of
//! het pictogram dat in een Switch-game zelf zit. Anders, als dat aanstaat, van internet (`online`).

mod online;

use crate::config::Config;
use crate::firmware::Store;
use crate::library::{Game, Place};
use crate::nx::nca;
use crate::storage;
use eframe::egui::{ColorImage, Context, TextureFilter, TextureHandle, TextureOptions};
use online::Online;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];
/// Groter tonen we ze nooit; scheelt veel geheugen.
const MAX_SIDE: u32 = 512;
const MAX_FILE: u64 = 20 << 20;
const MAX_LOADED: usize = 150;

/// Ook scherp als een plaatje klein of schuin in beeld is.
const SMOOTH: TextureOptions = TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR };

struct Job {
    system: &'static str,
    path: PathBuf,
    /// Het bestand zelf niet openen: dat zou wachten op netwerk of cloud.
    remote: bool,
}

struct Entry {
    texture: Option<TextureHandle>,
    used: u64,
}

pub struct Covers {
    jobs: Sender<Job>,
    ready: Receiver<(PathBuf, Option<ColorImage>)>,
    /// `None` als erom gevraagd is of als er geen plaatje bestaat.
    loaded: HashMap<PathBuf, Entry>,
    turn: u64,
    pub online: Arc<AtomicBool>,
}

impl Covers {
    pub fn new(config: &Config, ctx: Context) -> Self {
        let (folder, store) = (config.covers_dir(), config.switch_store());
        let online = Arc::new(AtomicBool::new(config.online_covers));
        let (jobs, todo) = channel::<Job>();
        let (tx, ready) = channel();
        let send = move |path, image: Option<ColorImage>| {
            if image.is_some() {
                let _ = tx.send((path, image));
                ctx.request_repaint();
            }
        };
        // Internet krijgt een eigen thread, zodat plaatjes van het apparaat nooit hoeven te wachten.
        let (search, searches) = channel::<Job>();
        let (send_online, allowed) = (send.clone(), online.clone());
        std::thread::spawn(move || {
            let mut source = Online::new(Config::covers_cache_dir());
            for job in searches {
                if allowed.load(Ordering::Relaxed) {
                    let image = source.find(job.system, &job.path, !job.remote && !storage::online_only(&job.path)).and_then(|data| decode(&data));
                    send_online(job.path, image);
                }
            }
        });
        std::thread::spawn(move || {
            for job in todo {
                match find(&folder, &store, &job) {
                    None => drop(search.send(job)),
                    image => send(job.path, image),
                }
            }
        });
        Self { jobs, ready, loaded: HashMap::new(), turn: 0, online }
    }

    /// Zoekt opnieuw naar plaatjes die er nog niet waren.
    pub fn retry(&mut self) {
        self.loaded.retain(|_, e| e.texture.is_some());
    }

    /// Eén keer per beeld aanroepen: haalt klaargezette plaatjes op en ruimt oude op.
    pub fn poll(&mut self, ctx: &Context) {
        self.turn += 1;
        for (path, image) in self.ready.try_iter() {
            if let (Some(entry), Some(image)) = (self.loaded.get_mut(&path), image) {
                entry.texture = Some(ctx.load_texture("cover", image, SMOOTH));
            }
        }
        let count = self.loaded.values().filter(|e| e.texture.is_some()).count();
        if count > MAX_LOADED {
            // Wat nu niet in beeld is, komt vanzelf terug zodra het weer nodig is.
            let turn = self.turn;
            self.loaded.retain(|_, e| e.texture.is_none() || turn - e.used <= 2);
        }
    }

    pub fn get(&mut self, system: &'static str, game: &Game) -> Option<&TextureHandle> {
        if !self.loaded.contains_key(&game.path) {
            self.loaded.insert(game.path.clone(), Entry { texture: None, used: self.turn });
            let _ = self.jobs.send(Job { system, path: game.path.clone(), remote: game.place != Place::Here });
        }
        let entry = self.loaded.get_mut(&game.path)?;
        entry.used = self.turn;
        entry.texture.as_ref()
    }
}

fn find(folder: &Path, store: &Store, job: &Job) -> Option<ColorImage> {
    let stem = job.path.file_stem()?.to_str()?;
    let own = folder.join(job.system);
    let beside = job.path.parent()?;
    for dir in [&own, beside, &beside.join("covers")] {
        for ext in EXTENSIONS {
            let path = dir.join(format!("{stem}.{ext}"));
            if path.is_file() && !storage::online_only(&path) {
                if let Some(image) = read(&path).and_then(|data| decode(&data)) {
                    return Some(image);
                }
            }
        }
    }
    if job.remote || storage::online_only(&job.path) {
        return None;
    }
    if job.system != "switch" {
        return None;
    }
    let file = || File::open(&job.path).ok();
    let icon = nro_icon(file()?).or_else(|| nca::game_icon(nca::from_file(file()?).ok()?, &store.keys().ok()?).ok())?;
    decode(&icon)
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path).ok()?.take(MAX_FILE).read_to_end(&mut data).ok()?;
    Some(data)
}

fn decode(data: &[u8]) -> Option<ColorImage> {
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    (limits.max_image_width, limits.max_image_height, limits.max_alloc) = (Some(8192), Some(8192), Some(256 << 20));
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let image = if image.width().max(image.height()) > MAX_SIDE { image.thumbnail(MAX_SIDE, MAX_SIDE) } else { image }.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([image.width() as usize, image.height() as usize], image.as_raw()))
}

/// Het pictogram (JPEG) dat achter een NRO geplakt zit.
fn nro_icon(mut file: impl Read + Seek) -> Option<Vec<u8>> {
    let mut head = [0; 0x1C];
    file.read_exact(&mut head).ok()?;
    if &head[0x10..0x14] != b"NRO0" {
        return None;
    }
    let end = u32::from_le_bytes(head[0x18..0x1C].try_into().unwrap()) as u64;
    let mut assets = [0; 0x18];
    file.seek(SeekFrom::Start(end)).ok()?;
    file.read_exact(&mut assets).ok()?;
    let long = |at: usize| u64::from_le_bytes(assets[at..at + 8].try_into().unwrap());
    let (offset, size) = (long(8), long(0x10));
    if &assets[..4] != b"ASET" || size == 0 || size > MAX_FILE {
        return None;
    }
    file.seek(SeekFrom::Start(end.checked_add(offset)?)).ok()?;
    let mut icon = Vec::new();
    file.take(size).read_to_end(&mut icon).ok()?;
    Some(icon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_pictures_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let png = |w, h| {
            let mut out = Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(w, h, image::Rgba([200, 10, 10, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
            out.into_inner()
        };
        let folder = tmp.path().join("covers");
        fs::create_dir_all(folder.join("switch")).unwrap();
        // Een programma met een pictogram erachter.
        let mut nro = vec![0; 0x40];
        nro[0x10..0x14].copy_from_slice(b"NRO0");
        nro[0x18] = 0x40;
        nro.extend(b"ASET\0\0\0\0");
        let icon = png(8, 8);
        for v in [0x18, icon.len() as u64] {
            nro.extend(v.to_le_bytes());
        }
        nro.extend(&icon);
        let path = tmp.path().join("Spel v1.2.nro");
        fs::write(&path, &nro).unwrap();

        let size = |remote| find(&folder, &Store { dir: tmp.path().into() }, &Job { system: "switch", path: path.clone(), remote }).map(|i| i.resolution());
        assert_eq!(size(false), Some([8, 8]));
        assert_eq!(size(true), None);
        fs::write(tmp.path().join("Spel v1.2.png"), png(1000, 500)).unwrap();
        assert_eq!(size(true), Some([512, 256]));
        fs::write(folder.join("switch/Spel v1.2.jpg"), b"kapot").unwrap();
        assert_eq!(size(true), Some([512, 256]), "kapot plaatje overslaan");
        fs::write(folder.join("switch/Spel v1.2.png"), png(9, 9)).unwrap();
        assert_eq!(size(true), Some([9, 9]));
        for cut in 0..nro.len() {
            let _ = nro_icon(Cursor::new(&nro[..cut]));
        }
    }
}
