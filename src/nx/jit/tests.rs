//! Vergelijkt de vertaler met de interpreter: willekeurige programmaatjes, willekeurige
//! registers, en daarna moet alles tot op de laatste bit gelijk zijn.

use super::Jit;
use crate::nx::cpu::{Cpu, Stop};
use crate::nx::mem::{Kind, Memory, PAGE, R, W, X};

const CODE: u64 = 0x10_0000;
const DATA: u64 = 0x20_0000;
const DATA_SIZE: u64 = 4 * PAGE;

/// xorshift64*
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 20) % n
    }
    fn word(&mut self) -> u64 {
        match self.below(8) {
            0 => [0, 1, u64::MAX, 1 << 63, i64::MAX as u64, 1 << 31, 0xFFFF_FFFF, 0x7FFF_FFFF][self.below(8) as usize],
            1 => self.below(64),
            2 => self.next() as i32 as u64,
            _ => self.next(),
        }
    }
    fn float32(&mut self) -> u32 {
        match self.below(6) {
            0 => [0, 0x8000_0000, 0x7F80_0000, 0xFF80_0000, 0x7FC0_0001, 0xFFA0_0001, 1, 0x4F00_0000, 0xCF00_0000, 0x7F7F_FFFF][self.below(10) as usize],
            1 => self.next() as u32,
            2 => (self.below(41) as f32 * 0.5 - 10.0).to_bits(),
            _ => ((self.next() as i32 as f32) / (1u32 << self.below(31)) as f32).to_bits(),
        }
    }
    fn vector(&mut self) -> u128 {
        let wide = match self.below(3) {
            0 => return (self.word() as u128) << 64 | self.word() as u128,
            n => n == 1,
        };
        (0..if wide { 2 } else { 4 }).fold(0, |v, _| {
            let f = self.float32();
            if wide { v << 64 | (f32::from_bits(f) as f64).to_bits() as u128 } else { v << 32 | f as u128 }
        })
    }

    /// Een instructie die misschien bestaat.
    fn instruction(&mut self, kind: u64, room: u32) -> u32 {
        let (r, mut low) = (self.next() as u32, |n: u32| if self.below(12) == 0 { 31 } else { self.below(n as u64) as u32 });
        let (rd, ra) = (low(16), low(16));
        let base = [19, 20, 21, 22, 23, 24, 25, 31][(r >> 5 & 7) as usize];
        let rest = r & !0x1F | rd;
        let jump = 1 + (r >> 5 & 0xFF) % room;
        match kind {
            0 => rest & 0xE3FF_FFFF | 0x1000_0000 & !0x0C00_0000,
            1 => rest & 0xF1FF_FFFF & !0x1000_0000 | 0x0A00_0000,
            2 => rest & 0xF1FF_FFFF | 0x1A00_0000,
            // ADDS/SUBS/ANDS/CMP, met gewone afstanden
            3 => rest & 0xC0E0_83FF | 0x2B00_0000 | (r >> 24 & 1) << 30,
            4 => rest & 0xFF3F_FFFF & 0x9FC0_7FFF | [0x1A80_0000, 0x1AC0_2000, 0x3A40_0000, 0x1B00_0000, 0x1A00_0000][(r >> 16) as usize % 5] | ra << 16,
            // Laden en opslaan
            5 | 6 => {
                let i = r & 0xFFFF_FC00 | base << 5 | rd;
                match r >> 27 & 7 {
                    0 => i & 0xC4C0_0C00 & !0x0400_0000 | 0x0800_0000 | ra << 16 | 31 << 10 | (r >> 23 & 1) << 15 | base << 5 | rd,
                    1 => i & 0xC47F_FC00 & !0x0038_0000 | 0x2800_0000 | (r & 3) << 23 | ra << 10 | base << 5 | rd,
                    2 => i & 0x4040_FC00 | 0x0C00_0000 | (r >> 7 & 1) << 24 | (r & 1) << 23 | (if r & 1 != 0 { [31, 16, 17][(r >> 2) as usize % 3] } else { 0 }) << 16 | base << 5 | rd,
                    3 | 4 => i & 0xC4C3_FC00 | 0x3900_0000 | base << 5 | rd,
                    5 => i & 0xC4C0_F000 | 0x3820_4800 | (16 + (r & 1)) << 16 | base << 5 | rd,
                    _ => i & 0xC4DF_FC00 | 0x3800_0000,
                }
            }
            // Sprongen vooruit
            7 if r >> 20 & 15 == 0 => 0xD50B_7420 | base & 0x1F,
            7 => match r >> 29 & 3 {
                0 | 1 => 0x5400_0000 | jump << 5 | r >> 16 & 15,
                2 => 0x3400_0000 | r & 0x8100_0000 | jump << 5 | rd,
                _ => 0x3600_0000 | r & 0x81F8_0000 | jump << 5 | rd,
            },
            8 => 0x1400_0000 | jump,
            // Losse breuken
            9 => r & 0x807F_FFFF | 0x1E20_0000,
            10 => r & 0x007F_F3FF | 0x1E20_0800,
            11 => r & 0x807F_03FF | 0x1E20_0000,
            12 => r & 0x007F_FFFF | 0x1F00_0000,
            13 => r & 0x0060_83FF | 0x1E20_4000 | (r >> 15 & 15) << 15,
            14 => r & 0x007F_F3F8 & !0xC000 & !0x1000 | 0x1E20_2000 | (r & 1) << 4 & 8,
            15 => r & 0x807F_FFFF | 0x1E00_0000,
            // Vectoren
            16 | 17 => r & 0x60FF_FFFF | 0x0E20_0400,
            18 => r & 0x60FF_FFFF & !0x0C00 | 0x0E20_0000,
            19 => r & 0x70FF_FFFF & !0x001E_0400 | 0x0E20_0800,
            20 => r & 0x70FF_FFFF & !0x000E_0400 | 0x0E30_0800,
            21 => r & 0x70FF_FFFF | 0x0F00_0000,
            22 => r & 0x70FF_FFFF & !0x0080_0000 | 0x0F00_0400,
            23 => r & 0x60DF_7FFF | 0x0E00_0000,
            24 => r & 0x70FF_FFFF | 0x5E20_0000,
            _ => r & 0x70FF_FFFF | 0x0E00_0000 | 0x0100_0000 & r,
        }
    }
}

fn start(rng: &mut Random) -> Cpu {
    let mut cpu = Cpu { pc: CODE, ..Cpu::default() };
    (0..31).for_each(|k| cpu.x[k] = rng.word());
    for k in (19..26).chain([31]) {
        let at = match rng.below(8) {
            0 => DATA + PAGE * rng.below(5) + rng.below(64) - 32, // rond een paginagrens of net buiten het geheugen
            1 | 2 => DATA + PAGE + rng.below(2 * PAGE),
            _ => (DATA + PAGE + rng.below(2 * PAGE)) & !15,
        };
        if k == 31 { cpu.sp = at } else { cpu.x[k as usize] = at }
    }
    (cpu.x[16], cpu.x[17]) = (rng.below(256), (rng.below(256) as i64 - 128) as u64);
    cpu.q.iter_mut().for_each(|q| *q = rng.vector());
    (cpu.n, cpu.z, cpu.c, cpu.v) = (rng.below(2) > 0, rng.below(2) > 0, rng.below(2) > 0, rng.below(2) > 0);
    cpu
}

fn copy(from: &Cpu) -> Cpu {
    Cpu {
        x: from.x, sp: from.sp, pc: from.pc, n: from.n, z: from.z, c: from.c, v: from.v, q: from.q,
        tpidr: from.tpidr, tpidrro: from.tpidrro, started: from.started, ..Cpu::default()
    }
}

fn memory() -> Memory {
    let mut mem = Memory::default();
    assert!(mem.map(CODE, PAGE, Kind::CodeStatic, R | W | X));
    // Achterstevoren, zodat buurpagina's in het echte geheugen niet naast elkaar liggen.
    for k in (0..DATA_SIZE / PAGE).rev() {
        assert!(mem.map(DATA + k * PAGE, PAGE, Kind::Heap, R | W));
        mem.store(DATA + k * PAGE, 1, 0).unwrap();
    }
    mem
}

fn compare(seed: u64, rounds: u64) {
    let mut rng = Random(seed);
    let (mut slow, mut fast, mut jit) = (memory(), memory(), Jit::new().expect("processor te oud voor de vertaler"));
    for round in 0..rounds {
        let first = start(&mut rng);
        for k in 0..DATA_SIZE / 16 {
            let v = rng.vector();
            slow.store(DATA + k * 16, 16, v).unwrap();
            fast.store(DATA + k * 16, 16, v).unwrap();
        }
        let length = [1, 3, 12, 40][(round % 4) as usize];
        // Achter het programma staan genoeg systeemaanroepen voor elke sprong.
        let mut code = vec![0xD400_0021u32; length + 64];
        for (k, slot) in code[..length].iter_mut().enumerate() {
            let kind = rng.below(26);
            *slot = loop {
                let i = rng.instruction(kind, (length - k) as u32 + 2);
                let mut probe = copy(&first);
                slow.write_u32(CODE, i).unwrap();
                match probe.step(&mut slow) {
                    Err(Stop::Unknown(_)) => continue,
                    _ => break i,
                }
            };
        }
        // Het uitproberen kan gegevens hebben gewijzigd.
        for k in 0..DATA_SIZE / 16 {
            slow.store(DATA + k * 16, 16, fast.load(DATA + k * 16, 16).unwrap()).unwrap();
        }
        for (k, i) in code.iter().enumerate() {
            slow.write_u32(CODE + k as u64 * 4, *i).unwrap();
            fast.write_u32(CODE + k as u64 * 4, *i).unwrap();
        }
        fast.code_changed(CODE);
        let (mut a, mut b) = (copy(&first), copy(&first));
        let (x, y) = (a.run(&mut slow, 10_000), jit.run(&mut b, &mut fast, 10_000));
        let listing = || code[..length].iter().map(|i| format!("{i:08x}")).collect::<Vec<_>>().join(" ");
        assert_eq!(x, y, "zaad {seed:x} ronde {round}: {}", listing());
        for k in 0..31 {
            assert_eq!(a.x[k], b.x[k], "x{k}, zaad {seed:x} ronde {round}: {}", listing());
        }
        for k in 0..32 {
            assert_eq!(a.q[k], b.q[k], "q{k} {:x} {:x}, zaad {seed:x} ronde {round}: {}", a.q[k], b.q[k], listing());
        }
        assert_eq!((a.sp, a.pc), (b.sp, b.pc), "sp/pc, zaad {seed:x} ronde {round}: {}", listing());
        // Na een geheugenfout zijn vlaggen die niemand meer las niet bijgewerkt.
        if !matches!(x.1, Some(Stop::Memory(_))) {
            assert_eq!((a.n, a.z, a.c, a.v), (b.n, b.z, b.c, b.v), "vlaggen, zaad {seed:x} ronde {round}: {}", listing());
        }
        for k in 0..DATA_SIZE / 16 {
            let at = DATA + k * 16;
            assert_eq!(slow.load(at, 16), fast.load(at, 16), "geheugen {at:x}, zaad {seed:x} ronde {round}: {}", listing());
        }
    }
}

/// Meer rondes: `HRG_ROUNDS=100000 cargo test --release translator`.
fn rounds() -> u64 {
    std::env::var("HRG_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(4000)
}

#[test]
fn translator_matches_interpreter_1() {
    compare(0x1234_5678_9ABC_DEF1, rounds());
}
#[test]
fn translator_matches_interpreter_2() {
    compare(0xFEDC_BA98_7654_3211, rounds());
}
#[test]
fn translator_matches_interpreter_3() {
    compare(std::env::var("HRG_SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(0xDEAD_BEEF_0BAD_F00D), rounds());
}
