//! Draait een spel zonder venster: `retrorun <spel> <beelden> [beeld.ppm]`, voor tests en vergelijken.
use emulator::retro::{self, Keys};
use std::io::Write;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rom = retro::read_rom(args[0].as_ref()).expect("spel");
    let mut core = retro::open(rom, None).expect("laden");
    let frames: u32 = args[1].parse().expect("aantal beelden");
    // HRG_KEYS="beeld:knoppen,beeld:knoppen": vanaf dat beeld die knoppen (bits).
    let keys: Vec<(u32, u16)> = std::env::var("HRG_KEYS").unwrap_or_default().split(',').filter_map(|p| p.split_once(':')).map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())).collect();
    let (mut sound, start) = (Vec::new(), std::time::Instant::now());
    for n in 0..frames {
        let held = keys.iter().rev().find(|(from, _)| *from <= n).map_or(0, |k| k.1);
        core.frame(Keys(held));
        core.take_sound(&mut sound);
    }
    let time = start.elapsed().as_secs_f64();
    eprintln!("{:.0}x snelheid, {} monsters", frames as f64 / 59.7275 / time, sound.len());
    print!("{}", String::from_utf8_lossy(core.sent()));
    if let Some(path) = args.get(2) {
        let (w, h) = core.size();
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        // Vijf bits naar acht, zoals de meeste emulators.
        out.extend(core.screen().iter().flat_map(|c| [0, 5, 10].map(|s| { let v = (c >> s & 31) as u8; v << 3 | v >> 2 })));
        std::fs::write(path, out).unwrap();
    }
    if let Ok(path) = std::env::var("HRG_WAV") {
        let mut f = std::fs::File::create(path).unwrap();
        let data: Vec<u8> = sound.iter().flatten().flat_map(|v| ((v * 32767.0) as i16).to_le_bytes()).collect();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&(data.len() as u32 + 36).to_le_bytes()).unwrap();
        f.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0").unwrap();
        f.write_all(&retro::RATE.to_le_bytes()).unwrap();
        f.write_all(&(retro::RATE * 4).to_le_bytes()).unwrap();
        f.write_all(b"\x04\0\x10\0data").unwrap();
        f.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
        f.write_all(&data).unwrap();
    }
}
