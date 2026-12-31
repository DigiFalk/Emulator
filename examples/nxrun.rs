//! Draait een NRO zonder venster: `nxrun spel.nro > uitvoer`.
//! Met NX_SKIP=1 worden onbekende instructies overgeslagen en gemeld (voor tests/nx/build.py).

use emulator::nx::{cpu::Stop, Error, Machine};
use std::io::Write;
use std::sync::atomic::AtomicBool;

fn main() {
    let path = std::env::args_os().nth(1).expect("gebruik: nxrun <bestand.nro>");
    let mut machine = Machine::load_nro(&std::fs::read(path).expect("lezen")).expect("laden");
    let mut out = std::io::stdout().lock();
    let start = std::time::Instant::now();
    let result = loop {
        match machine.run(&AtomicBool::new(false), |t| out.write_all(t).expect("schrijven")) {
            Err(Error::Cpu { stop: Stop::Unknown(i), .. }) if std::env::var_os("NX_SKIP").is_some() => {
                eprintln!("onbekend {i:08x}");
                machine.cpu.pc += 4;
            }
            r => break r,
        }
    };
    let speed = machine.instructions as f64 / start.elapsed().as_secs_f64() / 1e6;
    eprintln!("{} instructies, {speed:.0} miljoen per seconde", machine.instructions);
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
