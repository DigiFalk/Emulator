//! Testprogramma's voor de Game Boy-kernen: gba-tests van Julian Smolka en de acid2-tests van Matt
//! Currie (beide MIT, zie de licenties in `tests/retro`).

use emulator::config::Config;
use emulator::launch::{self, SaveFile};
use emulator::retro::{self, Core, Keys};
use emulator::systems;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/retro").join(name)
}

fn run(name: &str, frames: u32) -> Box<dyn Core> {
    let mut core = retro::open(retro::read_rom(&file(name)).unwrap(), None).unwrap();
    (0..frames).for_each(|_| core.frame(Keys::default()));
    core
}

/// Tekent het scherm in letters; "All tests passed" ziet er bij elk programma hetzelfde uit.
fn text(core: &dyn Core) -> String {
    let (width, _) = core.size();
    core.screen()
        .chunks(width)
        .map(|row| row.iter().map(|c| if *c == 0 { '#' } else { ' ' }).collect::<String>().trim_end().to_string())
        .filter(|row| !row.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn advance_processor_memory_and_saves() {
    // "nes" gebruikt een ander lettertype en heeft zijn eigen uitkomst.
    let passed = text(&*run("memory.gba", 60));
    assert_eq!(passed.lines().count(), 8, "{passed}");
    for (name, frames) in [("arm", 60), ("thumb", 60), ("bios", 60), ("unsafe", 60), ("none", 60), ("sram", 60), ("flash64", 600), ("flash128", 600)] {
        let got = text(&*run(&format!("{name}.gba"), frames));
        assert!(got == passed, "{name}:\n{got}");
    }
}

/// De foto's komen van echte apparaten: elk beeldpunt moet kloppen.
#[test]
fn game_boy_picture_matches_the_hardware() {
    for name in ["dmg-acid2", "cgb-acid2"] {
        let core = run(&format!("{name}.{}", if name.starts_with('d') { "gb" } else { "gbc" }), 30);
        let real = image::open(file(&format!("{name}.png"))).unwrap().to_rgb8();
        let five = |v: u8| v as u16 >> 3;
        let wrong = core.screen().iter().zip(real.pixels()).filter(|(c, p)| **c != five(p[0]) | five(p[1]) << 5 | five(p[2]) << 10).count();
        assert_eq!((core.screen().len(), wrong), (160 * 144, 0), "{name}");
    }
}

#[test]
fn games_start_in_zip_files() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("spel.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (name, data) in [("leesmij.txt", vec![1, 2, 3]), ("map/Spel.GBA", std::fs::read(file("arm.gba")).unwrap())] {
        zip.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        std::io::Write::write_all(&mut zip, &data).unwrap();
    }
    zip.finish().unwrap();
    assert_eq!(retro::read_rom(&path).unwrap(), std::fs::read(file("arm.gba")).unwrap());
    assert!(retro::read_rom(&tmp.path().join("weg.gba")).is_err());
}

#[test]
fn broken_files_give_an_error_instead_of_a_crash() {
    for size in [0, 1, 0xC0, 0x150, 0x8000] {
        for fill in [0, 0x96, 0xFF] {
            if let Ok(mut core) = retro::open(vec![fill; size], None) {
                (0..3).for_each(|_| core.frame(Keys(0x3FF)));
            }
        }
    }
}

/// Speelt via dezelfde weg als het programma zelf, en kijkt of de voortgang op schijf komt.
#[test]
fn progress_is_kept_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let config = Config { root: tmp.path().into(), ..Default::default() };
    let system = systems::get("gba").unwrap();
    let game = tmp.path().join("Mijn spel (Europe).gba");
    std::fs::copy(file("sram.gba"), &game).unwrap();
    let play = || {
        let session = launch::start_retro(&game, SaveFile::new(&config, system, &game), 0, || {});
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) && !session.result.is_finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let frames = session.frames.lock().unwrap().len();
        session.stop.store(true, Ordering::Relaxed);
        (frames, session.result.join().unwrap())
    };
    assert!(matches!(play(), (1.., Ok(()))));
    let saved = tmp.path().join("saves/gba/Mijn spel (Europe).sav");
    let data = std::fs::read(&saved).unwrap();
    assert_eq!(data.len(), 0x8000);
    assert!(data.iter().any(|b| *b != 0xFF));
    // Is de voortgang onleesbaar, dan stoppen we in plaats van hem te overschrijven.
    std::fs::remove_file(&saved).unwrap();
    std::fs::create_dir(&saved).unwrap();
    assert!(matches!(play(), (0, Err(_))));
    assert!(saved.is_dir());
}
