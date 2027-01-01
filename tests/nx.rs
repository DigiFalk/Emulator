//! Vergelijkt onze kern met uitvoer van qemu (Cortex-A57). Zie tests/nx/build.py.

use emulator::nx::mem::{Kind, Memory, PAGE, R, W};
use emulator::nx::{cpu::Stop, identify, input::button, Error, Format, Frame, Host, Machine, Pad};
use std::sync::atomic::AtomicBool;

struct Text<F>(F);

impl<F: FnMut(&[u8])> Host for Text<F> {
    fn text(&mut self, bytes: &[u8]) {
        self.0(bytes)
    }
}

fn load(file: &[u8]) -> Result<Machine, Error> {
    Machine::load_nro(file, std::env::temp_dir().join("bestaat-niet"))
}

fn run(file: &[u8], output: impl FnMut(&[u8])) -> Result<(), Error> {
    load(file)?.run(&AtomicBool::new(false), &mut Text(output))
}

/// Eerst met de vertaler, dan met alleen de interpreter.
fn both(file: &[u8], mut check: impl FnMut(Machine)) {
    check(load(file).unwrap());
    let mut machine = load(file).unwrap();
    machine.interpret_only();
    check(machine);
}

#[test]
fn programs_match_reference() {
    for nro in [&include_bytes!("nx/data/program-O0.nro")[..], include_bytes!("nx/data/program-O2.nro"), include_bytes!("nx/data/program-O3.nro")] {
        both(nro, |mut machine| {
            let mut out = Vec::new();
            machine.run(&AtomicBool::new(false), &mut Text(|t: &[u8]| out.extend_from_slice(t))).unwrap();
            assert_eq!(String::from_utf8(out).unwrap(), include_str!("nx/data/program.txt"));
        });
    }
}

#[test]
fn every_instruction_matches_reference() {
    let expected = include_bytes!("nx/data/fuzz.hash");
    both(include_bytes!("nx/data/fuzz.nro"), |mut machine| {
        let mut wrong = Vec::new();
        let mut index = 0;
        let mut check = Text(|record: &[u8]| {
            let hash = record.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01B3));
            if (hash as u32).to_le_bytes() != expected[index * 4..index * 4 + 4] {
                wrong.push(index);
            }
            index += 1;
        });
        machine.run(&AtomicBool::new(false), &mut check).unwrap();
        assert_eq!(index, expected.len() / 4);
        assert!(wrong.is_empty(), "afwijkende instructies: {wrong:?}");
    });
}

/// Bedient het testprogramma: na een paar beelden een knop met stick en aanraking, dan afsluiten.
#[derive(Default)]
struct Player {
    text: String,
    frames: usize,
    last: Option<Frame>,
}

impl Host for Player {
    fn text(&mut self, bytes: &[u8]) {
        self.text.push_str(std::str::from_utf8(bytes).unwrap());
    }
    fn frame(&mut self, frame: Frame) {
        self.frames += 1;
        self.last = Some(frame);
    }
    fn pad(&mut self) -> Pad {
        match self.frames {
            0..3 => Pad::default(),
            3..6 => Pad { buttons: button::A, left: [1.0, -1.0], touch: Some([640, 360]), ..Pad::default() },
            _ => Pad { buttons: button::PLUS, ..Pad::default() },
        }
    }
}

/// Echte homebrew met libnx: threads, sloten, wekkers, bestanden, klok, beeld en invoer.
#[test]
fn homebrew_runs_with_picture_and_input() {
    let sd = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(&std::fs::read("tests/nx/data/demo.nro").unwrap(), sd.path().into()).unwrap();
    let mut player = Player::default();
    machine.run(&AtomicBool::new(false), &mut player).unwrap();
    let expected = "teller 8000\nom de beurt klaar, beurt 0\nwachttijd voorbij ea01\nwekker 0 0\nbestand 'hallo 42'\nbestaat niet 1\nmap bevat map 0\nweg 0\nklok 0 1\ndatum 1735689599 1\nspeelt\nknoppen c0001 stick 32767 -32767 aanraking 640 360\nknoppen 400 stick 0 0\ntot ziens\n";
    assert_eq!(player.text, expected);
    let frame = player.last.unwrap();
    assert_eq!((frame.width, frame.height), (1280, 720));
    for (x, y) in [(0, 0), (1279, 0), (3, 719), (700, 333), (1279, 719)] {
        let at = (y * 1280 + x) * 4;
        assert_eq!(frame.pixels[at..at + 3], [x as u8, y as u8, ((x >> 8) << 4 | y >> 8) as u8], "beeldpunt {x},{y}");
    }
    assert_eq!(machine.gaps().collect::<Vec<_>>(), Vec::<&str>::new());
}

/// Stopt na een paar beelden en bewaart het laatste.
struct Watcher<'a> {
    stop: &'a AtomicBool,
    left: u32,
    last: Option<Frame>,
}

impl Host for Watcher<'_> {
    fn text(&mut self, _: &[u8]) {}
    fn frame(&mut self, frame: Frame) {
        self.last = Some(frame);
        self.left -= 1;
        self.stop.store(self.left == 0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Een kubus met textuur, licht en dieptebuffer en een doorschijnende driehoek, getekend door de
/// videochip. Zonder Vulkan 1.3 valt er niets te testen, tenzij HRG_VULKAN_NEEDED gezet is.
#[test]
fn graphics_chip_draws_a_cube() {
    let sd = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(include_bytes!("nx/data/cube.nro"), sd.path().into()).unwrap();
    let stop = AtomicBool::new(false);
    let mut watcher = Watcher { stop: &stop, left: 3, last: None };
    machine.run(&stop, &mut watcher).unwrap();
    let gaps: Vec<_> = machine.gaps().collect();
    if gaps.iter().any(|g| g.contains("3D-beeld kan niet")) && std::env::var("HRG_VULKAN_NEEDED").unwrap_or_default().is_empty() {
        eprintln!("overgeslagen: {gaps:?}");
        return;
    }
    assert_eq!(gaps, Vec::<&str>::new());
    let report = machine.report();
    assert!(report.contains("getekend door de videokaart") && report.contains("1280x720") && !report.contains("Getekend: 0"), "{report}");
    let frame = watcher.last.unwrap();
    assert_eq!((frame.width, frame.height), (1280, 720));
    let at = |x: usize, y: usize| <[u8; 3]>::try_from(&frame.pixels[(y * 1280 + x) * 4..][..3]).unwrap();
    let near = |x, y, want: [u8; 3]| {
        let got = at(x, y);
        assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3), "beeldpunt {x},{y}: {got:?} in plaats van {want:?}");
    };
    // Achtergrond, hoek die de shader weglaat, driehoek, doorschijnend over de kubus
    near(20, 20, [26, 31, 51]);
    near(98, 640, [26, 31, 51]);
    near(385, 300, [19, 22, 154]);
    near(660, 630, [17, 151, 27]);
    near(500, 420, [31, 80, 94]);
    // Textuur en licht op twee vlakken, en de rode rand
    near(690, 400, [160, 120, 40]);
    near(660, 211, [255, 221, 74]);
    near(612, 420, [160, 40, 20]);
}

/// De hoekpuntshader leest alles uit een opslagbuffer die elk beeld verandert; erop ligt een ASTC-textuur.
#[test]
fn graphics_chip_reads_storage_buffers_and_astc() {
    let sd = tempfile::tempdir().unwrap();
    for (count, tint) in [(3, [255, 255, 255]), (4, [255, 0, 0])] {
        let mut machine = Machine::load_nro(include_bytes!("nx/data/buffer.nro"), sd.path().into()).unwrap();
        let stop = AtomicBool::new(false);
        let mut watcher = Watcher { stop: &stop, left: count, last: None };
        machine.run(&stop, &mut watcher).unwrap();
        let gaps: Vec<_> = machine.gaps().collect();
        if gaps.iter().any(|g| g.contains("3D-beeld kan niet")) && std::env::var("HRG_VULKAN_NEEDED").unwrap_or_default().is_empty() {
            return;
        }
        assert_eq!(gaps, Vec::<&str>::new());
        let frame = watcher.last.unwrap();
        let at = |x: usize, y: usize| <[u8; 3]>::try_from(&frame.pixels[(y * 1280 + x) * 4..][..3]).unwrap();
        // De eerste rij van de textuur ligt onderaan. Midden (320, 360) en (960, 360), 384 bij 288 beeldpunten
        assert_eq!([at(100, 360), at(640, 360), at(320, 200)], [[0; 3]; 3]);
        for (middle, tint) in [(320, [255; 3]), (960, tint)] {
            let want = [[64, 0, 255], [255; 3], [255, 128, 0], [0, 255, 0]].map(|c| std::array::from_fn::<_, 3, _>(|i| if tint[i] == 0 { 0 } else { c[i] }));
            assert_eq!([at(middle - 90, 290), at(middle + 90, 290), at(middle - 90, 430), at(middle + 90, 430)], want);
        }
    }
}

/// Draait een programma dat zelf nakijkt of de videochip het goed deed, en geeft wat het meldt.
/// `None` als deze computer geen geschikte videokaart heeft.
fn checks_itself(nro: &[u8]) -> Option<String> {
    checks_itself_in(nro, std::time::Duration::from_millis(1))
}

fn checks_itself_in(nro: &[u8], slice: std::time::Duration) -> Option<String> {
    struct Listen<'a>(&'a AtomicBool, String);
    impl Host for Listen<'_> {
        fn text(&mut self, bytes: &[u8]) {
            self.1.push_str(std::str::from_utf8(bytes).unwrap());
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    let sd = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(nro, sd.path().into()).unwrap();
    machine.slice_chip(slice);
    let stop = AtomicBool::new(false);
    let mut listen = Listen(&stop, String::new());
    machine.run(&stop, &mut listen).unwrap();
    let gaps: Vec<_> = machine.gaps().collect();
    if gaps.iter().any(|g| g.contains("3D-beeld kan niet")) && std::env::var("HRG_VULKAN_NEEDED").unwrap_or_default().is_empty() {
        return None;
    }
    assert_eq!(gaps, Vec::<&str>::new());
    Some(listen.1)
}

/// Een rekenprogramma dat alles gebruikt, en wissen in een 3D-beeld.
#[test]
fn graphics_chip_computes() {
    if let Some(said) = checks_itself(include_bytes!("nx/data/reken.nro")) {
        assert_eq!(said, "fout 0 0 0 0, totaal 4096\n");
    }
}

/// Beelden van verschillende maten die elkaars geheugen hergebruiken.
#[test]
fn graphics_chip_keeps_overlapping_images_apart() {
    if let Some(said) = checks_itself(include_bytes!("nx/data/overlap.nro")) {
        assert_eq!(said, "fout 0 0 0\n");
    }
}

/// Klaarzetten verandert niets aan de uitkomst, en de helft van de beelden tonen vertraagt niets.
#[test]
fn prepared_and_limited_programs_behave_the_same() {
    for nro in [&include_bytes!("nx/data/program-O0.nro")[..], include_bytes!("nx/data/program-O3.nro")] {
        let mut machine = load(nro).unwrap();
        machine.prepare(|_| true);
        let before = machine.compiled();
        let mut out = Vec::new();
        machine.run(&AtomicBool::new(false), &mut Text(|t: &[u8]| out.extend_from_slice(t))).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), include_str!("nx/data/program.txt"));
        assert!(machine.compiled() - before <= before / 20 + 5, "{} van {before}", machine.compiled() - before);
    }
    let sd = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(include_bytes!("nx/data/demo.nro"), sd.path().into()).unwrap();
    machine.limit_fps(30);
    machine.prepare(|_| true);
    let mut player = Player::default();
    machine.run(&AtomicBool::new(false), &mut player).unwrap();
    assert!(player.text.ends_with("tot ziens\n"));
    assert!(machine.shown().0 <= machine.frames(), "{:?} van {}", machine.shown(), machine.frames());
}

#[test]
fn broken_files_give_errors() {
    let good = include_bytes!("nx/data/program-O2.nro");
    assert!(matches!(run(&good[..0x20], |_| {}), Err(Error::BadFile(_))));
    assert!(matches!(run(&good[..0x1800], |_| {}), Err(Error::BadFile(_))));
    assert!(matches!(run(b"onzin", |_| {}), Err(Error::BadFile(_))));
    let mut huge = good.to_vec();
    huge[0x34..0x38].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(run(&huge, |_| {}), Err(Error::BadFile(_))));
    // Eerste echte instructie vervangen door een ongeldige
    let mut odd = good.to_vec();
    odd[0x80..0x84].copy_from_slice(&[0; 4]);
    assert!(matches!(run(&odd, |_| {}), Err(Error::Cpu { stop: Stop::Unknown(0), .. })));
}

#[test]
fn memory_checks_bounds_and_permissions() {
    let mut mem = Memory::default();
    assert!(mem.map(0x1000, PAGE, Kind::CodeStatic, R));
    assert!(mem.map(0x2000, PAGE, Kind::Heap, R | W));
    assert!(!mem.map(0x2000, PAGE, Kind::Heap, R | W), "bezet");
    assert!(!mem.map(0x8001, PAGE, Kind::Heap, R | W), "scheef");
    assert_eq!(mem.load(0x1FFF, 2), Ok(0));
    assert!(mem.load(0x2FFF, 2).is_err());
    assert!(mem.store(0x1000, 4, 0).is_err());
    assert!(mem.store(0x1FFE, 4, u128::MAX).is_err());
    assert_eq!(mem.load(0x2000, 2), Ok(0), "mislukt schrijven laat niets achter");
    assert!(mem.store(0x2FF8, 8, 1).is_ok());
    assert!(mem.load(u64::MAX, 8).is_err());
    assert!(mem.bytes(0x2000, u64::MAX).is_err());
}

#[test]
fn memory_can_be_shared_and_described() {
    let mut mem = Memory::default();
    assert!(mem.map(0x10_0000, 4 * PAGE, Kind::Heap, R | W));
    let frames = mem.frames(0x10_1000, 2 * PAGE).unwrap();
    assert!(mem.map_frames(0x8000_0000, &frames, Kind::Shared, R));
    mem.store(0x10_1FFE, 4, 0x1122_3344).unwrap();
    assert_eq!(mem.load(0x8000_0FFE, 4), Ok(0x1122_3344));

    let i = mem.query(0x10_2345);
    assert_eq!((i.addr, i.size, i.kind, i.perm), (0x10_0000, 4 * PAGE, 5, R | W));
    assert!(mem.protect(0x10_1000, PAGE, R));
    assert_eq!(mem.query(0x10_1000).size, PAGE);
    let gap = mem.query(0x4000_0000);
    assert_eq!((gap.addr, gap.addr + gap.size, gap.kind), (0x10_4000, 0x8000_0000, 0));

    // Teruggegeven geheugen komt leeg terug.
    mem.unmap(0x8000_0000, 2 * PAGE, false);
    mem.unmap(0x10_0000, 4 * PAGE, true);
    assert!(mem.map(0x5000, 4 * PAGE, Kind::Heap, R | W));
    assert!(mem.bytes(0x5000, 4 * PAGE).unwrap().iter().all(|b| *b == 0));
}

#[test]
fn formats_by_content() {
    assert_eq!(identify(include_bytes!("nx/data/fuzz.nro")), Some(Format::Nro));
    assert_eq!(identify(b"PFS0...."), Some(Format::Nsp));
    let mut xci = vec![0; 0x200];
    xci[0x100..0x104].copy_from_slice(b"HEAD");
    assert_eq!(identify(&xci), Some(Format::Xci));
    assert_eq!(identify(b""), None);
}

/// Een programma met de echte libnx speelt los geluid en een stem door de mengtafel.
#[test]
fn sound_matches_what_the_program_plays() {
    struct Ear(String, Vec<[f32; 2]>);
    impl Host for Ear {
        fn text(&mut self, bytes: &[u8]) {
            self.0.push_str(std::str::from_utf8(bytes).unwrap());
        }
        fn sound(&mut self, samples: &emulator::nx::audio::Chunk) {
            self.1.extend(samples);
        }
    }
    let mut ear = Ear(String::new(), Vec::new());
    let mut machine = load(include_bytes!("nx/data/sound.nro")).unwrap();
    let result = machine.run(&AtomicBool::new(false), &mut ear);
    assert!(result.is_ok(), "{result:?}\n{}", ear.0);
    let gaps: Vec<_> = machine.gaps().collect();
    assert!(gaps.is_empty(), "{gaps:?}");
    let report = machine.report();
    assert!(report.contains("audren (mengtafel) 7") && report.contains("applet (Common) 9"), "{report}");
    // Eerst het losse geluid op 8000, dan de stem van 16000 op halve sterkte.
    let loud: Vec<_> = ear.1.iter().filter(|s| s[0] != 0.0).collect();
    assert_eq!(loud.len() / 100, 2 * 4800 / 100, "{}", loud.len());
    let full = loud.iter().filter(|s| s.iter().all(|v| (v.abs() - 8000.0 / 32768.0).abs() < 1e-4)).count();
    assert!(full > 9300, "{full}");
    let turns = |side: usize| loud.windows(2).filter(|w| w[0][side].signum() != w[1][side].signum()).count();
    assert!((395..=402).contains(&turns(0)) && (38..=42).contains(&turns(1)), "{} {}", turns(0), turns(1));
    assert!(ear.0.contains("gespeeld 0 1") && ear.0.contains("stem klaar 1, op tijd 1"), "{}", ear.0);
}

/// Diensten die spellen bij het opstarten gebruiken, aangesproken via de echte libnx.
#[test]
fn system_services_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(include_bytes!("nx/data/system.nro"), dir.path().join("sd")).unwrap();
    machine.set_system(Default::default(), b"true en de rest".to_vec());
    machine.save_to(dir.path().join("saves"));
    let mut text = String::new();
    let result = machine.run(&AtomicBool::new(false), &mut Text(|t: &[u8]| text.push_str(std::str::from_utf8(t).unwrap())));
    let gaps: Vec<_> = machine.gaps().collect();
    let fonts: String = (0..6).map(|i| format!("lettertype {i}: 0, 15 bytes, true\n")).collect();
    let want = format!(
        "pl 0\n{fonts}alle 0 6, zelfde plek 1\nacc 0\ngebruikers 0 1\nlijst 0 1\ngekozen 0, zelfde 1\nnog eens wel\nprofiel 0 0 HRG\n\
         voortgang 0\nschrijven 5\nvastleggen 0\ntaal 0 en-US 0 1\nnifm 0\ninternet nee\npctl 0 0 0\ncsrng 0 0 1\npsm 0 0 100\n"
    );
    assert_eq!(text, want, "{result:?} {gaps:?}");
    assert!(result.is_ok() && gaps.is_empty(), "{result:?} {gaps:?}");
    assert_eq!(std::fs::read(dir.path().join("saves/0100abcd00000000/speler/stand.bin")).unwrap(), b"vijf!");
}

#[test]
fn online_services_start_but_reach_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(include_bytes!("nx/data/online.nro"), dir.path().join("sd")).unwrap();
    let mut text = String::new();
    let result = machine.run(&AtomicBool::new(false), &mut Text(|t: &[u8]| text.push_str(std::str::from_utf8(t).unwrap())));
    let gaps: Vec<_> = machine.gaps().collect();
    let want = "bsd 0\nsocket 1, verbinden -1 101\nlezen -1 11, sluiten 0\nssl 0\nssl-verbinding 0 0, handdruk lukt 0\namiibo 0\nleesplaten 0 0\n";
    assert_eq!(text, want, "{result:?} {gaps:?}");
    assert!(result.is_ok() && gaps.is_empty(), "{result:?} {gaps:?}");
}

/// Ook als de videochip na elk handjevol opdrachten wordt onderbroken blijft de uitkomst gelijk.
#[test]
fn graphics_chip_may_be_interrupted() {
    for slice in [std::time::Duration::ZERO, std::time::Duration::from_secs(60)] {
        for (nro, want) in [(&include_bytes!("nx/data/reken.nro")[..], "fout 0 0 0 0, totaal 4096\n"), (include_bytes!("nx/data/overlap.nro"), "fout 0 0 0\n")] {
            if let Some(said) = checks_itself_in(nro, slice) {
                assert_eq!(said, want, "{slice:?}");
            }
        }
    }
}

/// Meten: `HRG_NRO=pad HRG_SEC=10 cargo test --release measure -- --ignored --nocapture`.
#[test]
#[ignore]
fn measure() {
    let Ok(path) = std::env::var("HRG_NRO") else { return };
    let seconds = std::env::var("HRG_SEC").ok().and_then(|s| s.parse().ok()).unwrap_or(10);
    struct Count(usize, Option<Frame>);
    impl Host for Count {
        fn text(&mut self, bytes: &[u8]) {
            print!("{}", String::from_utf8_lossy(bytes));
        }
        fn report(&mut self, text: String, _: bool) {
            text.lines().filter(|l| l.starts_with("Beurten") || l.starts_with("Laatste ")).for_each(|l| println!("{l}"));
        }
        fn frame(&mut self, frame: Frame) {
            self.0 += 1;
            self.1 = Some(frame);
        }
    }
    let sd = tempfile::tempdir().unwrap();
    let mut machine = Machine::load_nro(&std::fs::read(path).unwrap(), sd.path().into()).unwrap();
    // HRG_STUK=60000 laat de videochip net als vroeger alles achter elkaar doen.
    if let Some(ms) = std::env::var("HRG_STUK").ok().and_then(|s| s.parse().ok()) {
        machine.slice_chip(std::time::Duration::from_millis(ms));
    }
    let (stop, mut count) = (AtomicBool::new(false), Count(0, None));
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        println!("{:?}", machine.run(&stop, &mut count));
    });
    println!("beelden: {} in {seconds} s", count.0);
    println!("{}", machine.report());
    if let (Some(f), Ok(out)) = (count.1, std::env::var("HRG_OUT")) {
        image::save_buffer(out, &f.pixels, f.width as u32, f.height as u32, image::ColorType::Rgba8).unwrap();
    }
}

/// Speelt een eigen spel zonder venster en zonder geluid, met opdrachten uit een bestand:
/// `HRG_SPEL=deel-van-de-naam HRG_BEELDEN=map cargo test --release --test nx play -- --ignored --nocapture`.
///
/// In `map/knoppen` staat per regel `A 200` (zolang ingedrukt, in ms), `links 0 1 500` (stick),
/// `wacht 1000`, `foto naam` of `stop`. Het bestand verdwijnt als het gelezen is, en dan mag er een nieuw komen.
/// Voortgang komt in een tijdelijke map; die van de gebruiker blijft onaangeroerd.
#[test]
#[ignore]
fn play() {
    use emulator::{config::Config, launch};
    use std::{path::PathBuf, sync::atomic::Ordering, time::{Duration, Instant}};
    let (Ok(name), Some(dir)) = (std::env::var("HRG_SPEL"), std::env::var_os("HRG_BEELDEN").map(PathBuf::from)) else { return };
    let config = Config::load(&Config::default_path()).unwrap();
    let mut folders: Vec<_> = config.game_folders().into_iter().map(|f| (f.path, 0)).collect();
    let mut game = None;
    while let (None, Some((folder, depth))) = (&game, folders.pop()) {
        for path in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()) {
            if path.is_dir() && depth < 3 {
                folders.push((path, depth + 1));
            } else if path.extension().is_some_and(|e| e == "nsp" || e == "xci") && path.file_name().is_some_and(|n| n.to_string_lossy().contains(&name)) {
                game = Some(path);
            }
        }
    }
    let game = game.expect("spel niet gevonden");
    let own = tempfile::tempdir().unwrap();
    let session = launch::start_own(&game, launch::SwitchFiles::new(&config).apart(own.path()), false, 60, || {});
    let limit = Duration::from_secs(std::env::var("HRG_SEC").ok().and_then(|s| s.parse().ok()).unwrap_or(600));
    while session.progress.load(Ordering::Relaxed) != launch::RUNNING && !session.result.is_finished() {
        std::thread::sleep(Duration::from_millis(50));
    }
    let (began, mut last) = (Instant::now(), None);
    let rest = |until: Instant, last: &mut Option<Frame>| {
        while Instant::now() < until {
            if let Some(frame) = session.frames.lock().unwrap().drain(..).next_back() {
                *last = Some(frame);
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    };
    println!("speelt");
    'all: while began.elapsed() < limit && !session.result.is_finished() {
        rest(Instant::now() + Duration::from_millis(50), &mut last);
        let Ok(list) = std::fs::read_to_string(dir.join("knoppen")) else { continue };
        let _ = std::fs::remove_file(dir.join("knoppen"));
        for line in list.lines() {
            let words: Vec<_> = line.split_whitespace().collect();
            let number = |i: usize| words.get(i).and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.0);
            let mut pad = Pad::default();
            let time = match words.first().copied() {
                None => continue,
                Some("stop") => break 'all,
                Some("foto") => {
                    if let (Some(f), Some(to)) = (&last, words.get(1)) {
                        image::save_buffer(dir.join(format!("{to}.png")), &f.pixels, f.width as u32, f.height as u32, image::ColorType::Rgba8).unwrap();
                        println!("{:.1} s: foto {to}", began.elapsed().as_secs_f32());
                    }
                    continue;
                }
                Some("wacht") => number(1),
                Some("links") => {
                    pad.left = [number(1), number(2)];
                    number(3)
                }
                Some(keys) => {
                    for key in keys.split('+') {
                        pad.buttons |= match key {
                            "A" => button::A,
                            "B" => button::B,
                            "X" => button::X,
                            "Y" => button::Y,
                            "L" => button::L,
                            "R" => button::R,
                            "ZL" => button::ZL,
                            "ZR" => button::ZR,
                            "PLUS" => button::PLUS,
                            "OMHOOG" => button::UP,
                            "OMLAAG" => button::DOWN,
                            _ => panic!("onbekende knop {key}"),
                        };
                    }
                    number(1)
                }
            };
            *session.pad.lock().unwrap() = pad;
            rest(Instant::now() + Duration::from_millis(time as u64), &mut last);
            *session.pad.lock().unwrap() = Pad::default();
            rest(Instant::now() + Duration::from_millis(80), &mut last);
        }
    }
    session.stop.store(true, Ordering::Relaxed);
    println!("klaar na {:.1} s: {:?}", began.elapsed().as_secs_f32(), session.result.join());
}
