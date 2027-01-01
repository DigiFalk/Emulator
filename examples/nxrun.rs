//! Draait een NRO zonder venster: `nxrun spel.nro > uitvoer`.
//! NX_SKIP=1     onbekende instructies overslaan en melden (voor tests/nx/build.py)
//! NX_SD=map     map die als geheugenkaart dient (anders een lege tijdelijke map)
//! NX_FRAMES=n   stop na n beelden en meld de snelheid
//! NX_FPS=30     toon er hooguit 30 per seconde
//! NX_PREPARE=1  vertaal de code vooraf
//! NX_PPM=bestand   laatste beeld bewaren

use emulator::nx::{cpu::Stop, Error, Frame, Host, Machine};
use std::io::{StdoutLock, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

struct Screen<'a> {
    out: StdoutLock<'static>,
    last: Option<Frame>,
    left: u64,
    stop: &'a AtomicBool,
}

impl Host for Screen<'_> {
    fn text(&mut self, bytes: &[u8]) {
        self.out.write_all(bytes).expect("schrijven");
    }
    fn frame(&mut self, frame: Frame) {
        self.last = Some(frame);
        self.left = self.left.saturating_sub(1);
        self.stop.store(self.left == 0, Ordering::Relaxed);
    }
}

fn main() {
    let path = std::env::args_os().nth(1).expect("gebruik: nxrun <bestand.nro>");
    let sd = std::env::var_os("NX_SD").map_or_else(|| std::env::temp_dir().join("nxrun-sd"), PathBuf::from);
    let mut machine = Machine::load_nro(&std::fs::read(path).expect("lezen"), sd).expect("laden");
    let left = std::env::var("NX_FRAMES").ok().and_then(|n| n.parse().ok()).unwrap_or(u64::MAX);
    let stop = AtomicBool::new(false);
    let mut screen = Screen { out: std::io::stdout().lock(), last: None, left, stop: &stop };
    if let Some(fps) = std::env::var("NX_FPS").ok().and_then(|n| n.parse().ok()) {
        machine.limit_fps(fps);
    }
    if std::env::var_os("NX_PREPARE").is_some() {
        let start = std::time::Instant::now();
        machine.prepare(|_| true);
        eprintln!("vooraf vertaald: {} stukken in {:.0} ms", machine.compiled(), start.elapsed().as_secs_f64() * 1e3);
    }
    let prepared = machine.compiled();
    let start = std::time::Instant::now();
    let result = loop {
        match machine.run(&stop, &mut screen) {
            Err(Error::Cpu { stop: Stop::Unknown(i), .. }) if std::env::var_os("NX_SKIP").is_some() => {
                eprintln!("onbekend {i:08x}");
                machine.skip_instruction();
            }
            r => break r,
        }
    };
    let time = start.elapsed().as_secs_f64();
    let speed = machine.instructions as f64 / time / 1e6;
    eprintln!("{} instructies, {speed:.0} miljoen per seconde", machine.instructions);
    eprintln!("tijdens het draaien vertaald: {}", machine.compiled() - prepared);
    if machine.frames() > 0 {
        eprintln!("getoond en gemist: {:?} ({:.2} per seconde)", machine.shown(), machine.shown().0 as f64 / time);
        eprintln!("{} beelden, {:.1} per seconde", machine.frames(), machine.frames() as f64 / time);
    }
    machine.gaps().for_each(|g| eprintln!("ontbreekt: {g}"));
    if let (Some(path), Some(f)) = (std::env::var_os("NX_PPM"), &screen.last) {
        let mut out = format!("P6 {} {} 255\n", f.width, f.height).into_bytes();
        out.extend(f.pixels.as_chunks::<4>().0.iter().flat_map(|p| &p[..3]));
        std::fs::write(path, out).expect("beeld bewaren");
    }
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
