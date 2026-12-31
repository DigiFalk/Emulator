//! Vergelijkt onze kern met uitvoer van qemu (Cortex-A57). Zie tests/nx/build.py.

use emulator::nx::{cpu::Stop, identify, mem::Memory, Error, Format, Machine};
use std::sync::atomic::AtomicBool;

fn run(file: &[u8], output: impl FnMut(&[u8])) -> Result<(), Error> {
    Machine::load_nro(file)?.run(&AtomicBool::new(false), output)
}

#[test]
fn programs_match_reference() {
    for nro in [&include_bytes!("nx/data/program-O0.nro")[..], include_bytes!("nx/data/program-O2.nro"), include_bytes!("nx/data/program-O3.nro")] {
        let mut out = Vec::new();
        run(nro, |t| out.extend_from_slice(t)).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), include_str!("nx/data/program.txt"));
    }
}

#[test]
fn every_instruction_matches_reference() {
    let expected = include_bytes!("nx/data/fuzz.hash");
    let mut wrong = Vec::new();
    let mut index = 0;
    run(include_bytes!("nx/data/fuzz.nro"), |record| {
        let hash = record.iter().fold(0xCBF2_9CE4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01B3));
        if (hash as u32).to_le_bytes() != expected[index * 4..index * 4 + 4] {
            wrong.push(index);
        }
        index += 1;
    })
    .unwrap();
    assert_eq!(index, expected.len() / 4);
    assert!(wrong.is_empty(), "afwijkende instructies: {wrong:?}");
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
    mem.map(0x1000, vec![7; 16], false);
    mem.resize(0x2000, 16);
    assert_eq!(mem.load(0x100F, 1), Ok(7));
    assert!(mem.load(0x100F, 2).is_err());
    assert!(mem.store(0x1000, 4, 0).is_err());
    assert!(mem.store(0x2008, 8, 1).is_ok());
    assert!(mem.load(u64::MAX, 8).is_err());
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
