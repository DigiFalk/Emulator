//! Vertaalt één blok: van een beginadres tot een sprong zonder voorwaarde. Binnen het blok staan
//! veelgebruikte ARM-registers in x86-registers; aan de randen staat alles weer in `Cpu`.

use super::exec::Exec;
use super::x86::{self, *};
use crate::nx::cpu::{bit, bit_masks, bits, ones, sext, Cpu, Stop};
use crate::nx::mem::{Memory, PAGE};
use std::collections::HashMap;
use std::mem::offset_of;

/// Ruimte voor vertaalde code; als die vol is beginnen we opnieuw.
const SPACE: usize = 256 << 20;
/// Zoveel ervan mag het voorbereiden gebruiken.
const PREPARED: usize = SPACE / 2;
/// Meer dan dit kost één blok nooit.
const BLOCK_SPACE: usize = 1 << 20;
const MAX_BLOCK: usize = 128;
const JUMPS: usize = 1 << 16;

/// Waarom vertaalde code terugkomt, in de onderste 3 bits van RAX.
const BUDGET: u32 = 0;
const LINK: u32 = 1;
const INDIRECT: u32 = 2;
const SVC: u32 = 3;
const STOP: u32 = 4;
const RESUME: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct Target {
    pc: u64,
    code: u64,
}

struct Link {
    at: u64,
    to: u64,
}

pub struct Jit {
    exec: Exec,
    enter: u64,
    leave: u64,
    /// Alles tot hier blijft staan als de rest wordt weggegooid.
    fixed: usize,
    blocks: HashMap<u64, u64>,
    /// Snelle opzoektabel voor sprongen naar een berekend adres.
    jumps: Box<[Target]>,
    links: Vec<Link>,
    version: u64,
    /// Hoeveel blokken er zijn vertaald, ook die alweer weg zijn.
    pub compiled: u64,
}

extern "sysv64" fn interpret(cpu: &mut Cpu) -> u32 {
    // SAFETY: `run` heeft `memory` net gezet en gebruikt het zelf niet zolang de code draait.
    let memory = unsafe { &mut *cpu.memory };
    match cpu.step(memory) {
        Ok(()) => 0,
        Err(stop) => {
            cpu.stop = Some(stop);
            1
        }
    }
}

/// Of de processor alles kent wat de vertaler gebruikt.
pub fn supported() -> bool {
    macro_rules! has { ($($f:tt),*) => { $(is_x86_feature_detected!($f))&&* } }
    has!("avx", "fma", "bmi1", "bmi2", "lzcnt", "sse4.2")
}

impl Jit {
    /// `None` als deze processor of dit systeem het niet aankan.
    pub fn new() -> Option<Self> {
        if !supported() {
            return None;
        }
        let mut exec = Exec::new(SPACE)?;
        const SAVED: [Reg; 6] = [RBX, RBP, R12, R13, R14, R15];
        let mut a = Asm::default();
        SAVED.iter().for_each(|r| a.push(*r));
        a.alu_imm(Alu::Sub, true, Rm::R(RSP), 8);
        a.mov(true, RBX, Rm::R(RDI));
        a.mov(true, R14, Rm::R(RDX));
        a.jmp_rm(Rm::R(RSI));
        let enter = exec.next();
        exec.push(&a.code);
        let mut a = Asm::default();
        a.alu_imm(Alu::Add, true, Rm::R(RSP), 8);
        SAVED.iter().rev().for_each(|r| a.pop(*r));
        a.ret();
        let leave = exec.next();
        exec.push(&a.code);
        let fixed = exec.used();
        let jumps = vec![Target { pc: u64::MAX, code: 0 }; JUMPS].into();
        Some(Self { exec, enter, leave, fixed, blocks: HashMap::new(), jumps, links: Vec::new(), version: 0, compiled: 0 })
    }

    fn flush(&mut self, mem: &mut Memory) {
        self.exec.reset(self.fixed);
        self.blocks.clear();
        self.links.clear();
        self.jumps.fill(Target { pc: u64::MAX, code: 0 });
        mem.forget_code();
        self.version = mem.code_version();
    }

    fn compile(&mut self, mem: &mut Memory, pc: u64) -> Result<u64, Stop> {
        let (trace, next) = read_trace(mem, pc)?;
        let base = self.exec.next();
        let mut t = Translator::new(pc, base, self.leave, self.jumps.as_ptr() as u64);
        t.block(mem, &trace, next, &self.blocks);
        t.a.finish();
        let first = self.links.len() as u32;
        for (k, (jump, at, to)) in t.links.iter().enumerate() {
            // Het nummer van de koppeling is pas hier bekend.
            t.a.code[*at..*at + 4].copy_from_slice(&((first + k as u32) << 3 | LINK).to_le_bytes());
            self.links.push(Link { at: base + jump.0 as u64, to: *to });
        }
        self.exec.push(&t.a.code);
        for (pc, _) in &trace {
            mem.mark_code(*pc);
        }
        self.blocks.insert(pc, base);
        self.compiled += 1;
        Ok(base)
    }

    /// Vertaalt vooraf wat het programma waarschijnlijk gaat uitvoeren, zodat dat tijdens het
    /// spelen niet hoeft: eerst alles wat vanaf `entry` te volgen is, dan de rest van `text`
    /// (begin en eind). Nieuwe functies herkennen we aan het eind van de vorige. `progress`
    /// krijgt het deel dat klaar is en geeft `false` om te stoppen.
    pub fn prepare(&mut self, mem: &mut Memory, entry: u64, text: (u64, u64), mut progress: impl FnMut(f32) -> bool) {
        let mut todo = vec![entry];
        let (mut at, mut after_end, mut turn) = (text.0, true, 0u32);
        loop {
            let pc = match todo.pop() {
                Some(pc) => pc,
                None if at >= text.1 => break,
                None => {
                    let (pc, i) = (at, mem.read_u32(at).unwrap_or(0));
                    at += 4;
                    // Tussen functies staat opvulling: nullen of NOP's.
                    let filler = i == 0 || i == 0xD503_201F;
                    let start = after_end && !filler;
                    after_end = (after_end && filler) || i >> 26 == 0b000101 || (i >> 25 == 0b1101011 && bits(i, 22, 21) != 1);
                    if !start {
                        continue;
                    }
                    pc
                }
            };
            turn += 1;
            if turn.is_multiple_of(64) && !progress((at - text.0) as f32 / (text.1 - text.0).max(1) as f32) {
                break;
            }
            if self.exec.used() > PREPARED {
                break;
            }
            if pc < text.0 || pc >= text.1 || self.blocks.contains_key(&pc) {
                continue;
            }
            let first = self.links.len();
            if self.compile(mem, pc).is_err() {
                continue;
            }
            todo.extend(self.links[first..].iter().map(|l| l.to));
            // Na een aanroep gaat het programma hier verder.
            if let Ok((trace, next)) = read_trace(mem, pc) {
                let calls = |i: u32| i >> 26 == 0b100101 || i & 0xFFFF_FC1F == 0xD63F_0000 || i >> 24 == 0xD4;
                todo.extend(trace.last().filter(|(_, i)| calls(*i)).map(|_| next));
            }
        }
        for Link { at, to } in &self.links {
            if let Some(code) = self.blocks.get(to) {
                self.exec.patch(*at, *code);
            }
        }
        self.version = mem.code_version();
    }

    fn find(&mut self, mem: &mut Memory, pc: u64) -> Result<u64, Stop> {
        match self.blocks.get(&pc) {
            Some(code) => Ok(*code),
            None => self.compile(mem, pc),
        }
    }

    /// Als `Cpu::run`, maar kan aan het eind van een blok iets over `budget` heen gaan.
    pub fn run(&mut self, cpu: &mut Cpu, mem: &mut Memory, budget: u64) -> (u64, Option<Stop>) {
        cpu.left = budget as i64;
        cpu.memory = mem;
        let mut link = None;
        let stop = loop {
            if cpu.left <= 0 {
                break None;
            }
            if self.version != mem.code_version() || self.exec.left() < BLOCK_SPACE {
                self.flush(mem);
                link = None;
            }
            let pc = cpu.pc;
            let code = match self.find(mem, pc) {
                Ok(code) => code,
                Err(stop) => break Some(stop),
            };
            match link.take() {
                Some(LINK_JUMP) => self.jumps[(pc >> 2) as usize % JUMPS] = Target { pc, code },
                Some(i) => {
                    let Link { at, to } = self.links[i as usize];
                    if to == pc {
                        self.exec.patch(at, code);
                    }
                }
                None => {}
            }
            // SAFETY: `enter` volgt de sysv64-afspraken, `code` is een blok uit onze eigen ruimte
            // en `cpu.memory` en de tabel horen bij `mem`, dat hier verder niet wordt aangeraakt.
            let reason = unsafe {
                let enter: extern "sysv64" fn(*mut Cpu, u64, *const u64) -> u32 = std::mem::transmute(self.enter as usize);
                enter(cpu, code, mem.fast_table())
            };
            match reason & 7 {
                LINK => link = Some(reason >> 3),
                INDIRECT => link = Some(LINK_JUMP),
                SVC => break Some(Stop::Svc((reason >> 3) as u16)),
                STOP => break cpu.stop.take(),
                _ => {}
            }
        };
        ((budget as i64 - cpu.left) as u64, stop)
    }
}

const LINK_JUMP: u32 = u32::MAX;

/// Instructies die achter elkaar worden uitgevoerd, door gewone sprongen (B) heen, en het adres
/// waar het blok verdergaat als het niet met een sprong eindigt.
fn read_trace(mem: &mut Memory, start: u64) -> Result<(Vec<(u64, u32)>, u64), Stop> {
    let mut trace = Vec::with_capacity(32);
    let mut pc = start;
    while trace.len() < MAX_BLOCK {
        let i = match mem.read_u32(pc) {
            Ok(i) => i,
            Err(e) if trace.is_empty() => return Err(e.into()),
            Err(_) => break,
        };
        trace.push((pc, i));
        if i >> 26 == 0b000101 {
            let to = pc.wrapping_add(sext((bits(i, 25, 0) as u64) << 2, 28));
            if trace.iter().any(|(p, _)| *p == to) {
                return Ok((trace, to));
            }
            pc = to;
            continue;
        }
        pc = pc.wrapping_add(4);
        if ends_block(i) {
            break;
        }
    }
    Ok((trace, pc))
}

fn ends_block(i: u32) -> bool {
    i >> 26 == 0b100101 // BL
        || i >> 25 == 0b1101011 // BR, BLR, RET
        || i >> 24 == 0xD4 // SVC, BRK
        || i & 0xFFFF_FFE0 == 0xD50B_7520 // IC IVAU
        || (i >> 24 == 0x54 && (bit(i, 4) || bits(i, 3, 1) == 7)) // B.AL
        || matches!(bits(i, 28, 25), 0..=3) // bestaat niet
}

/// Wat een instructie met de ARM-vlaggen doet: (leest, overschrijft alles).
fn flag_use(i: u32) -> (bool, bool) {
    let logic_or_add = bit(i, 29) && match bits(i, 28, 24) {
        0b10001 | 0b01011 => true,
        0b10010 => bits(i, 30, 29) == 3 && !bit(i, 23),
        0b01010 => bits(i, 30, 29) == 3,
        _ => false,
    };
    if logic_or_add {
        return (false, true);
    }
    match i {
        _ if i >> 24 == 0x54 => (true, false),                           // B.cond
        _ if i & 0x1FE0_0000 == 0x1A80_0000 => (true, false),            // CSEL
        _ if i & 0x1FE0_0000 == 0x1A00_0000 => (true, bit(i, 29)),       // ADC, SBC
        _ if i & 0x3FE0_0000 == 0x3A40_0000 => (true, true),             // CCMP
        _ if i & 0xFF20_0C00 == 0x1E20_0C00 => (true, false),            // FCSEL
        _ if i & 0xFF20_0C00 == 0x1E20_0400 => (true, true),             // FCCMP
        _ if i & 0xFF20_FC07 == 0x1E20_2000 => (false, true),            // FCMP
        _ if i >> 20 == 0xD53 => (true, false),                          // MRS
        _ => (false, false),
    }
}

/// Of de code op `pc` misschien nog naar de vlaggen kijkt.
fn flags_wanted(mem: &mut Memory, mut pc: u64) -> bool {
    for _ in 0..8 {
        let Ok(i) = mem.read_u32(pc) else { return true };
        let (reads, writes) = flag_use(i);
        if reads || ends_block(i) || matches!(i >> 24 & 0x7E, 0x34 | 0x36) {
            return true;
        }
        if writes {
            return false;
        }
        pc = if i >> 26 == 0b000101 { pc.wrapping_add(sext((bits(i, 25, 0) as u64) << 2, 28)) } else { pc.wrapping_add(4) };
    }
    true
}

/// Welke rekenactie de x86-vlaggen heeft gezet.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind { Add, Sub, Logic, Float, FloatSwapped }

impl Kind {
    /// De x86-voorwaarde voor een ARM-voorwaarde, als die er rechtstreeks is.
    pub fn cc(self, cond: u32) -> Option<Cc> {
        let cc = match (self, cond >> 1) {
            (Kind::Add | Kind::Sub | Kind::Logic, c) => match (c, self) {
                (0, _) => E,
                (1, Kind::Sub) => AE,
                (1, _) => B,
                (2, _) => S,
                (3, _) => O,
                (4, Kind::Sub) => A,
                (5, _) => GE,
                (6, _) => G,
                _ => return None,
            },
            (Kind::Float, 3) => P,
            (Kind::Float, 5) => AE,
            (Kind::Float, 6) => A,
            (Kind::FloatSwapped, 1) => BE,
            (Kind::FloatSwapped, 2) => A,
            (Kind::FloatSwapped, 4) => x86::B,
            _ => return None,
        };
        Some(if cond & 1 != 0 { cc.not() } else { cc })
    }
}

const NONE: u8 = 0xFF;
/// Registers die ARM-registers mogen bevatten; RAX, RCX en RDX zijn kladruimte.
const POOL: [Reg; 10] = [RSI, RDI, 8, 9, 10, 11, R12, R13, R15, RBP];
/// XMM0 tot en met XMM3 zijn kladruimte.
const XPOOL: std::ops::Range<u8> = 4..16;

/// Welke gastregisters in welke hostregisters zitten.
struct Bank {
    host: [u8; 32],
    guest: [u8; 16],
    dirty: u32,
    pinned: u16,
    used: [u32; 16],
}

impl Bank {
    fn new() -> Self {
        Self { host: [NONE; 32], guest: [NONE; 16], dirty: 0, pinned: 0, used: [0; 16] }
    }
    fn pairs(&self, only: u32) -> Vec<(u8, u8)> {
        (0..32).filter(|g| self.host[*g] != NONE && only >> g & 1 != 0).map(|g| (g as u8, self.host[g])).collect()
    }
}

fn gpr(g: u8) -> Rm {
    Rm::M(RBX, if g == 31 { offset_of!(Cpu, sp) } else { offset_of!(Cpu, x) + g as usize * 8 } as i32)
}
fn vreg(g: u8) -> Rm {
    Rm::M(RBX, (offset_of!(Cpu, q) + g as usize * 16) as i32)
}
macro_rules! field {
    ($f:ident) => { Rm::M(RBX, offset_of!(Cpu, $f) as i32) };
}

/// De stand van de registers op een moment dat de interpreter het kan overnemen.
struct Cold {
    jumps: Vec<Jump>,
    /// Sprong voor een scheve toegang: die is alleen traag als hij over een paginagrens gaat.
    crossing: Option<(Jump, usize, Reg, u32)>,
    store: Vec<(u8, u8)>,
    vstore: Vec<(u8, u8)>,
    load: Vec<(u8, u8)>,
    vload: Vec<(u8, u8)>,
    back: usize,
    pc: u64,
    count: u32,
}

struct Exit {
    jump: Jump,
    store: Vec<(u8, u8)>,
    vstore: Vec<(u8, u8)>,
    to: u64,
    count: u32,
}

pub struct Translator {
    pub a: Asm,
    start: u64,
    leave: u64,
    jump_table: u64,
    pub pc: u64,
    /// Aantal instructies van dit blok dat voor de huidige komt.
    count: u32,
    g: Bank,
    v: Bank,
    clock: u32,
    constant: [Option<u64>; 32],
    /// Boven zoveel bits is het vectorregister zeker nul.
    pub clean: [u8; 32],
    pub host_flags: Option<Kind>,
    /// De vlaggen staan in `Cpu`, voor zover iemand ze nog nodig heeft.
    stored: bool,
    /// Moeten de vlaggen na deze instructie in `Cpu` staan?
    flags_live: bool,
    /// De volgende instructie is de enige die de vlaggen gebruikt, met deze voorwaarde.
    flags_next: Option<u32>,
    cold: Vec<Cold>,
    /// Vanaf hier horen ze bij de huidige instructie.
    cold_now: usize,
    exits: Vec<Exit>,
    /// (sprong, plaats van het koppelnummer, ARM-adres)
    links: Vec<(Jump, usize, u64)>,
}

impl Translator {
    fn new(start: u64, base: u64, leave: u64, jump_table: u64) -> Self {
        Self {
            a: Asm { base, ..Default::default() },
            start, leave, jump_table,
            pc: start,
            count: 0,
            g: Bank::new(),
            v: Bank::new(),
            clock: 0,
            constant: [None; 32],
            clean: [128; 32],
            host_flags: None,
            stored: true,
            flags_live: true,
            flags_next: None,
            cold: Vec::new(),
            cold_now: 0,
            exits: Vec::new(),
            links: Vec::new(),
        }
    }

    fn block(&mut self, mem: &mut Memory, trace: &[(u64, u32)], next: u64, known: &HashMap<u64, u64>) {
        // Van achter naar voren: waar zijn de vlaggen nog nodig?
        let mut live = vec![true; trace.len()];
        let last = trace.len() - 1;
        if !ends_block(trace[last].1) {
            live[last] = flags_wanted(mem, next);
        }
        for k in (0..last).rev() {
            let (pc, i) = trace[k + 1];
            let (reads, writes) = flag_use(i);
            live[k] = reads || (live[k + 1] && !writes);
            if let Some(to) = side_target(pc, i) {
                live[k] |= flags_wanted(mem, to);
            }
        }
        // `live[k]` zegt nu wat er na k nodig is; bij een sprong telt ook het doel mee.
        for (k, (pc, i)) in trace.iter().enumerate() {
            if let Some(to) = side_target(*pc, *i) {
                live[k] |= flags_wanted(mem, to);
            }
        }
        for (k, (pc, i)) in trace.iter().enumerate() {
            (self.pc, self.count) = (*pc, k as u32);
            self.flags_live = live[k];
            self.flags_next = trace.get(k + 1).filter(|_| !live.get(k + 1).unwrap_or(&true)).and_then(|(_, n)| match n {
                n if n >> 24 == 0x54 && !bit(*n, 4) => Some(bits(*n, 3, 0)),
                n if n & 0x3FE0_0800 == 0x1A80_0000 => Some(bits(*n, 15, 12)),
                _ => None,
            });
            self.cold_now = self.cold.len();
            (self.g.pinned, self.v.pinned) = (0, 0);
            if k == last && ends_block(*i) {
                self.finish(*i, known);
                break;
            }
            if !self.instruction(*i) {
                self.interpreted();
            }
            let back = self.a.code.len();
            let (load, vload) = (self.g.pairs(!0), self.v.pairs(!0));
            for cold in &mut self.cold[self.cold_now..] {
                (cold.back, cold.load, cold.vload) = (back, load.clone(), vload.clone());
            }
            if k == last {
                self.count += 1;
                self.write_back();
                self.go(next, self.count, known);
            }
        }
        self.side_exits(known);
        self.cold_paths();
    }

    // ---- registers ----

    fn host(&mut self, g: u32, load: bool) -> Reg {
        let g = g as usize;
        if self.g.host[g] == NONE {
            let h = self.free_gpr();
            (self.g.host[g], self.g.guest[h as usize]) = (h, g as u8);
            if load {
                self.a.mov(true, h, gpr(g as u8));
            }
        }
        let h = self.g.host[g];
        self.clock += 1;
        self.g.used[h as usize] = self.clock;
        self.g.pinned |= 1 << h;
        h
    }

    fn free_gpr(&mut self) -> Reg {
        if let Some(h) = POOL.iter().find(|h| self.g.guest[**h as usize] == NONE) {
            return *h;
        }
        let free = POOL.iter().filter(|h| self.g.pinned >> **h & 1 == 0);
        let h = *free.min_by_key(|h| self.g.used[**h as usize]).expect("een instructie gebruikt minder registers dan er zijn");
        let g = self.g.guest[h as usize];
        if self.g.dirty >> g & 1 != 0 {
            self.a.store(8, gpr(g), h);
            self.g.dirty &= !(1 << g);
        }
        self.g.host[g as usize] = NONE;
        h
    }

    /// ARM-register om te lezen; 31 is de stackpointer.
    pub fn read(&mut self, g: u32) -> Reg {
        self.host(g, true)
    }
    /// ARM-register om te lezen; 31 is nul en komt dan in `scratch`.
    pub fn read_or_zero(&mut self, g: u32, scratch: Reg) -> Reg {
        if g == 31 {
            self.a.mov_imm(scratch, 0);
            return scratch;
        }
        self.read(g)
    }
    /// Register om helemaal te overschrijven; roep daarna `wrote` aan. 31 is de stackpointer.
    pub fn write(&mut self, g: u32) -> Reg {
        self.host(g, false)
    }
    /// Als `write`, maar 31 verdwijnt (in `scratch`).
    pub fn write_or_drop(&mut self, g: u32, scratch: Reg) -> Reg {
        if g == 31 { scratch } else { self.write(g) }
    }
    pub fn wrote(&mut self, g: u32) {
        self.g.dirty |= 1 << g;
        self.constant[g as usize] = None;
    }
    pub fn wrote_or_drop(&mut self, g: u32) {
        if g != 31 {
            self.wrote(g);
        }
    }

    fn vhost(&mut self, g: u32, load: bool) -> u8 {
        let g = g as usize;
        if self.v.host[g] == NONE {
            let free = XPOOL.clone().find(|h| self.v.guest[*h as usize] == NONE);
            let h = free.unwrap_or_else(|| {
                let old = XPOOL.clone().filter(|h| self.v.pinned >> h & 1 == 0).min_by_key(|h| self.v.used[*h as usize]);
                let h = old.expect("een instructie gebruikt minder registers dan er zijn");
                let g = self.v.guest[h as usize];
                if self.v.dirty >> g & 1 != 0 {
                    self.a.vstore(vreg(g), h);
                    self.v.dirty &= !(1 << g);
                }
                self.v.host[g as usize] = NONE;
                h
            });
            (self.v.host[g], self.v.guest[h as usize]) = (h, g as u8);
            if load {
                self.a.vmov(h, vreg(g as u8));
            }
        }
        let h = self.v.host[g];
        self.clock += 1;
        self.v.used[h as usize] = self.clock;
        self.v.pinned |= 1 << h;
        h
    }
    pub fn vread(&mut self, g: u32) -> u8 {
        self.vhost(g, true)
    }
    pub fn vwrite(&mut self, g: u32) -> u8 {
        self.vhost(g, false)
    }
    pub fn vwrote(&mut self, g: u32) {
        self.vwrote_width(g, 128);
    }
    /// Als `vwrote`, en alles boven `bits` is nul.
    pub fn vwrote_width(&mut self, g: u32, bits: u32) {
        self.v.dirty |= 1 << g;
        self.clean[g as usize] = bits as u8;
    }

    fn store_all(a: &mut Asm, store: &[(u8, u8)], vstore: &[(u8, u8)]) {
        store.iter().for_each(|(g, h)| a.store(8, gpr(*g), *h));
        vstore.iter().for_each(|(g, h)| a.vstore(vreg(*g), *h));
    }

    /// Zet alle gewijzigde registers terug in `Cpu`; ze blijven ook in de hostregisters staan.
    fn write_back(&mut self) {
        Self::store_all(&mut self.a, &self.g.pairs(self.g.dirty), &self.v.pairs(self.v.dirty));
        (self.g.dirty, self.v.dirty) = (0, 0);
    }

    fn set_pc(&mut self, pc: u64) {
        self.a.mov_imm(RAX, pc);
        self.a.store(8, field!(pc), RAX);
    }

    // ---- overdracht aan de interpreter ----

    /// Laat de interpreter deze instructie doen.
    fn interpreted(&mut self) {
        self.write_back();
        self.set_pc(self.pc);
        self.call_interpreter();
        let cold = Cold {
            jumps: vec![self.a.jcc(NE)],
            crossing: None,
            store: vec![], vstore: vec![], load: vec![], vload: vec![],
            back: usize::MAX,
            pc: self.pc,
            count: self.count,
        };
        // Deze koude weg stopt altijd en hoort dus niet bij de lijst die nog een terugweg krijgt.
        self.cold.insert(self.cold_now, cold);
        self.cold_now = self.cold.len();
        (self.g, self.v) = (Bank::new(), Bank::new());
        (self.constant, self.clean) = ([None; 32], [128; 32]);
        (self.host_flags, self.stored) = (None, true);
    }

    fn call_interpreter(&mut self) {
        self.a.mov(true, RDI, Rm::R(RBX));
        self.a.mov_imm(RAX, interpret as *const () as usize as u64);
        self.a.call(RAX);
        self.a.test(false, RAX, RAX);
    }

    /// Nieuwe koude weg met de huidige stand. Vraag eerst alle registers op en wijzig pas daarna iets.
    pub fn cold(&mut self) -> usize {
        self.cold.push(Cold {
            jumps: vec![],
            crossing: None,
            store: self.g.pairs(self.g.dirty),
            vstore: self.v.pairs(self.v.dirty),
            load: vec![], vload: vec![],
            back: 0,
            pc: self.pc,
            count: self.count,
        });
        self.cold.len() - 1
    }
    pub fn cold_if(&mut self, cold: usize, cc: Cc) {
        let j = self.a.jcc(cc);
        self.a.clobbered = true;
        self.cold[cold].jumps.push(j);
    }

    fn cold_paths(&mut self) {
        for cold in std::mem::take(&mut self.cold) {
            if let Some((jump, back, addr, size)) = cold.crossing {
                self.a.land(jump);
                self.a.mov(false, RDX, Rm::R(addr));
                self.a.alu_imm(Alu::And, false, Rm::R(RDX), PAGE as i32 - 1);
                self.a.alu_imm(Alu::Cmp, false, Rm::R(RDX), PAGE as i32 - size as i32);
                let fine = self.a.jcc(BE);
                self.a.land_at(fine, back);
            }
            cold.jumps.iter().for_each(|j| self.a.land(*j));
            if cold.back != usize::MAX {
                Self::store_all(&mut self.a, &cold.store, &cold.vstore);
                self.set_pc(cold.pc);
                self.call_interpreter();
                let failed = self.a.jcc(NE);
                cold.load.iter().for_each(|(g, h)| self.a.mov(true, *h, gpr(*g)));
                cold.vload.iter().for_each(|(g, h)| self.a.vmov(*h, vreg(*g)));
                let back = self.a.jmp();
                self.a.land_at(back, cold.back);
                self.a.land(failed);
            }
            self.spend(cold.count);
            self.return_with(STOP);
        }
    }

    // ---- uitgangen ----

    fn spend(&mut self, count: u32) {
        self.a.alu_imm(Alu::Sub, true, field!(left), count as i32);
    }

    fn return_with(&mut self, reason: u32) {
        self.a.mov_imm(RAX, reason as u64);
        self.a.jmp_to(self.leave);
    }

    /// Naar een vast adres, rechtstreeks als dat blok er al is. De registers staan al in `Cpu`.
    fn go(&mut self, to: u64, count: u32, known: &HashMap<u64, u64>) {
        self.spend(count);
        let empty = self.a.jcc(LE);
        let jump = self.a.jmp();
        if to == self.start {
            self.a.land_at(jump, 0);
        } else if let Some(code) = known.get(&to) {
            self.a.land_at(jump, code.wrapping_sub(self.a.base) as usize);
        } else {
            self.a.land(jump);
            self.set_pc(to);
            self.return_with(u32::MAX);
            let number = self.a.code.len() - 9;
            self.links.push((jump, number, to));
        }
        self.a.land(empty);
        self.set_pc(to);
        self.return_with(BUDGET);
    }

    fn side_exit(&mut self, cc: Cc, to: u64) {
        let jump = self.a.jcc(cc);
        let (store, vstore) = (self.g.pairs(self.g.dirty), self.v.pairs(self.v.dirty));
        self.exits.push(Exit { jump, store, vstore, to, count: self.count + 1 });
    }

    fn side_exits(&mut self, known: &HashMap<u64, u64>) {
        for exit in std::mem::take(&mut self.exits) {
            self.a.land(exit.jump);
            Self::store_all(&mut self.a, &exit.store, &exit.vstore);
            self.go(exit.to, exit.count, known);
        }
    }

    /// De laatste instructie van een blok.
    fn finish(&mut self, i: u32, known: &HashMap<u64, u64>) {
        let next = self.pc.wrapping_add(4);
        if i >> 26 == 0b100101 {
            let h = self.write(30);
            self.a.mov_imm(h, next);
            self.wrote(30);
            self.write_back();
            return self.go(self.pc.wrapping_add(sext((bits(i, 25, 0) as u64) << 2, 28)), self.count + 1, known);
        }
        if i & 0xFF9F_FC1F == 0xD61F_0000 && bits(i, 22, 21) != 3 {
            let to = self.read_or_zero(bits(i, 9, 5), RCX);
            self.a.mov(true, RCX, Rm::R(to));
            if bits(i, 22, 21) == 1 {
                let h = self.write(30);
                self.a.mov_imm(h, next);
                self.wrote(30);
            }
            self.write_back();
            self.a.store(8, field!(pc), RCX);
            self.spend(self.count + 1);
            let empty = self.a.jcc(LE);
            self.a.mov(false, RAX, Rm::R(RCX));
            self.a.shift(Shift::Shr, false, RAX, 2);
            self.a.alu_imm(Alu::And, false, Rm::R(RAX), JUMPS as i32 - 1);
            self.a.shift(Shift::Shl, false, RAX, 4);
            self.a.mov_imm(RDX, self.jump_table);
            self.a.alu(Alu::Cmp, true, RCX, Rm::X(RDX, RAX, 0, 0));
            let miss = self.a.jcc(NE);
            self.a.jmp_rm(Rm::X(RDX, RAX, 0, 8));
            self.a.land(miss);
            self.return_with(INDIRECT);
            self.a.land(empty);
            return self.return_with(BUDGET);
        }
        if i & 0xFFE0_001F == 0xD400_0001 {
            self.write_back();
            self.set_pc(next);
            self.a.store_imm32(field!(exclusive_size), 0);
            self.spend(self.count);
            return self.return_with(bits(i, 20, 5) << 3 | SVC);
        }
        // BRK, nieuwe code en onbekende instructies: daarna altijd terug naar `run`.
        self.interpreted();
        self.spend(self.count + 1);
        self.return_with(RESUME);
    }

    // ---- vlaggen ----

    /// De x86-voorwaarde die hoort bij een ARM-voorwaarde (niet "altijd"). Gebruikt hooguit RDX.
    pub fn condition(&mut self, cond: u32) -> Cc {
        if let Some(cc) = self.host_flags.filter(|_| !self.a.clobbered).and_then(|k| k.cc(cond)) {
            return cc;
        }
        assert!(self.stored, "vlaggen niet bewaard");
        let cc = match cond >> 1 {
            c @ 0..=3 => {
                let flag = [field!(z), field!(c), field!(n), field!(v)][c as usize];
                self.a.alu8_imm(Alu::Cmp, flag, 0);
                NE
            }
            4 => {
                self.a.zero_extend(1, RDX, field!(z));
                self.a.alu8_imm(Alu::Xor, Rm::R(RDX), 1);
                self.a.alu8(Alu::And, RDX, field!(c));
                NE
            }
            5 => {
                self.a.zero_extend(1, RDX, field!(n));
                self.a.alu8(Alu::Cmp, RDX, field!(v));
                E
            }
            _ => {
                self.a.zero_extend(1, RDX, field!(n));
                self.a.alu8(Alu::Xor, RDX, field!(v));
                self.a.alu8(Alu::Or, RDX, field!(z));
                E
            }
        };
        if cond & 1 != 0 { cc.not() } else { cc }
    }

    /// Meteen na een rekenactie die de vlaggen zet.
    pub fn set_flags(&mut self, kind: Kind) {
        self.a.clobbered = false;
        self.host_flags = Some(kind);
        self.stored = false;
        if !self.flags_live || self.flags_next.is_some_and(|c| kind.cc(c).is_some()) {
            return;
        }
        self.stored = true;
        if kind == Kind::Float {
            // Kleiner dan is CF zonder ZF; onvergelijkbaar zet ze allebei en ook PF.
            self.a.setcc(P, field!(v));
            self.a.setcc(E, Rm::R(RAX));
            self.a.setcc(NP, Rm::R(RCX));
            self.a.setcc(x86::B, Rm::R(RDX));
            self.a.alu8(Alu::Cmp, RAX, Rm::R(RDX));
            self.a.setcc(x86::B, field!(n));
            self.a.setcc(AE, field!(c));
            self.a.alu8(Alu::And, RAX, Rm::R(RCX));
            return self.a.store(1, field!(z), RAX);
        }
        self.a.setcc(S, field!(n));
        self.a.setcc(E, field!(z));
        match kind {
            Kind::Logic => {
                self.a.store_imm8(field!(c), 0);
                self.a.store_imm8(field!(v), 0);
            }
            _ => {
                self.a.setcc(if kind == Kind::Sub { AE } else { x86::B }, field!(c));
                self.a.setcc(O, field!(v));
            }
        }
    }

    /// Als `set_flags`, maar zet ze altijd allemaal in `Cpu`.
    pub fn set_all_flags(&mut self, kind: Kind) {
        (self.flags_live, self.flags_next) = (true, None);
        self.set_flags(kind);
    }
    /// Eind van CCMP en FCCMP: wie `no` nam krijgt de vlaggen uit de instructie. Daarna weet
    /// alleen `Cpu` nog welke weg het was.
    pub fn or_flags(&mut self, no: Jump, nzcv: u32) {
        let end = self.a.jmp();
        self.a.land(no);
        for (flag, n) in [(field!(n), 3), (field!(z), 2), (field!(c), 1), (field!(v), 0)] {
            self.a.store_imm8(flag, bit(nzcv, n) as u8);
        }
        self.a.land(end);
        self.host_flags = None;
    }

    /// Of een vergelijking beter andersom kan, omdat de volgende instructie daar genoeg aan heeft.
    pub fn compare_swapped(&self) -> bool {
        self.flags_next.is_some_and(|c| Kind::Float.cc(c).is_none() && Kind::FloatSwapped.cc(c).is_some())
    }

    // ---- instructies ----

    fn instruction(&mut self, i: u32) -> bool {
        match bits(i, 28, 25) {
            0b1000 | 0b1001 => self.immediate(i),
            0b1010 | 0b1011 => self.branch(i),
            0b0100 | 0b0110 | 0b1100 | 0b1110 => self.load_store(i),
            0b0101 | 0b1101 => self.register(i),
            0b0111 | 0b1111 => self.vector(i),
            _ => false,
        }
    }

    /// d = a op b, zonder a of b te beschadigen.
    fn binary(&mut self, op: Alu, w: bool, d: Reg, a: Reg, b: Rm) {
        match b {
            Rm::R(b) if b == d && a != d => {
                let spare = if a == RAX || b == RAX { RDX } else { RAX };
                self.a.mov(w, spare, Rm::R(a));
                self.a.alu(op, w, spare, Rm::R(b));
                self.a.mov(w, d, Rm::R(spare));
            }
            _ => {
                if a != d {
                    self.a.mov(w, d, Rm::R(a));
                }
                self.a.alu(op, w, d, b);
            }
        }
    }

    fn set_constant(&mut self, g: u32, v: u64) {
        if g != 31 {
            let h = self.write(g);
            self.a.mov_imm(h, v);
            self.wrote(g);
            self.constant[g as usize] = Some(v);
        }
    }

    fn immediate(&mut self, i: u32) -> bool {
        let (w, rd, rn) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5));
        let size = if w { 64 } else { 32 };
        match bits(i, 25, 23) {
            0 | 1 => {
                let imm = sext((bits(i, 23, 5) << 2 | bits(i, 30, 29)) as u64, 21);
                self.set_constant(rd, if w { (self.pc & !0xFFF).wrapping_add(imm << 12) } else { self.pc.wrapping_add(imm) });
            }
            2 => {
                let imm = (bits(i, 21, 10) << if bit(i, 22) { 12 } else { 0 }) as i32;
                let (sub, flags) = (bit(i, 30), bit(i, 29));
                let known = self.constant[rn as usize].filter(|_| w && !flags && rn != 31 && rd != 31);
                if let Some(v) = known {
                    self.set_constant(rd, if sub { v.wrapping_sub(imm as u64) } else { v.wrapping_add(imm as u64) });
                    return true;
                }
                let a = self.read(rn);
                if !flags {
                    let d = self.write(rd);
                    if imm == 0 {
                        self.a.mov(w, d, Rm::R(a));
                    } else {
                        self.a.lea(w, d, Rm::M(a, if sub { -imm } else { imm }));
                    }
                    self.wrote(rd);
                    return true;
                }
                let (op, kind) = if sub { (Alu::Sub, Kind::Sub) } else { (Alu::Add, Kind::Add) };
                if sub && rd == 31 {
                    self.a.alu_imm(Alu::Cmp, w, Rm::R(a), imm);
                } else {
                    let d = self.write_or_drop(rd, RAX);
                    if d != a {
                        self.a.mov(w, d, Rm::R(a));
                    }
                    self.a.alu_imm(op, w, Rm::R(d), imm);
                    self.wrote_or_drop(rd);
                }
                self.set_flags(kind);
            }
            4 => {
                let (n, immr, imms) = (bit(i, 22), bits(i, 21, 16), bits(i, 15, 10));
                if n && !w {
                    return false;
                }
                let Some((mask, _)) = bit_masks(n, imms, immr, true) else { return false };
                let mask = mask & ones(size);
                let flags = bits(i, 30, 29) == 3;
                let op = [Alu::And, Alu::Or, Alu::Xor, Alu::And][bits(i, 30, 29) as usize];
                if rn == 31 {
                    if flags {
                        return false;
                    }
                    let v = if matches!(op, Alu::And) { 0 } else { mask };
                    let d = self.write(rd);
                    self.a.mov_imm(d, v);
                    self.wrote(rd);
                    return true;
                }
                let a = self.read(rn);
                let small = !w || mask as i64 as i32 as i64 == mask as i64;
                if flags && rd == 31 && mask <= i32::MAX as u64 {
                    self.a.test_imm(w, a, mask as u32);
                } else {
                    let d = if flags { self.write_or_drop(rd, RAX) } else { self.write(rd) };
                    if small {
                        if d != a {
                            self.a.mov(w, d, Rm::R(a));
                        }
                        self.a.alu_imm(op, w, Rm::R(d), mask as i32);
                    } else {
                        self.a.mov_imm(RCX, mask);
                        self.binary(op, w, d, a, Rm::R(RCX));
                    }
                    if flags { self.wrote_or_drop(rd) } else { self.wrote(rd) }
                }
                if flags {
                    self.set_flags(Kind::Logic);
                }
            }
            5 => {
                let shift = bits(i, 22, 21) * 16;
                if shift >= size {
                    return false;
                }
                let imm = (bits(i, 20, 5) as u64) << shift;
                match bits(i, 30, 29) {
                    0 => self.set_constant(rd, !imm & ones(size)),
                    2 => self.set_constant(rd, imm),
                    3 if rd == 31 => {}
                    3 => {
                        let keep = !(0xFFFF << shift) & ones(size);
                        if let Some(v) = self.constant[rd as usize] {
                            self.set_constant(rd, v & keep | imm);
                            return true;
                        }
                        let d = self.read(rd);
                        self.a.mov_imm(RAX, keep);
                        self.a.alu(Alu::And, w, d, Rm::R(RAX));
                        self.a.mov_imm(RAX, imm);
                        self.a.alu(Alu::Or, w, d, Rm::R(RAX));
                        self.wrote(rd);
                    }
                    _ => return false,
                }
            }
            6 => {
                let (n, r, s, op) = (bit(i, 22), bits(i, 21, 16), bits(i, 15, 10), bits(i, 30, 29));
                if n != w || (!w && (r | s) & 32 != 0) || op == 3 {
                    return false;
                }
                if rd == 31 {
                    return true;
                }
                let src = self.read_or_zero(rn, RAX);
                if op == 1 {
                    let (width, lsb) = if s >= r { (s - r + 1, 0) } else { (s + 1, size - r) };
                    let d = self.read(rd);
                    self.extract(w, RAX, src, r, s, false);
                    self.a.mov_imm(RCX, !(ones(width) << lsb) & ones(size));
                    self.a.alu(Alu::And, w, d, Rm::R(RCX));
                    self.a.alu(Alu::Or, w, d, Rm::R(RAX));
                } else {
                    let d = self.write(rd);
                    self.extract(w, d, src, r, s, op == 0);
                }
                self.wrote(rd);
            }
            7 => {
                let (lsb, rm) = (bits(i, 15, 10), bits(i, 20, 16));
                if bits(i, 30, 29) != 0 || bit(i, 21) || bit(i, 22) != w || lsb >= size {
                    return false;
                }
                if rd == 31 {
                    return true;
                }
                let low = self.read_or_zero(rm, RAX);
                let high = self.read_or_zero(rn, RCX);
                let d = self.write(rd);
                self.a.mov(w, RAX, Rm::R(low));
                if lsb != 0 {
                    self.a.shrd(w, RAX, high, lsb as u8);
                }
                self.a.mov(w, d, Rm::R(RAX));
                self.wrote(rd);
            }
            _ => return false,
        }
        true
    }

    /// UBFM en SBFM.
    fn extract(&mut self, w: bool, d: Reg, src: Reg, r: u32, s: u32, signed: bool) {
        let size = if w { 64 } else { 32 };
        match (r, s) {
            (0, 7 | 15) | (0, 31) => {
                let bytes = (s + 1) / 8;
                if signed {
                    self.a.sign_extend(w, bytes, d, Rm::R(src));
                } else {
                    self.a.zero_extend(bytes, d, Rm::R(src));
                }
                return;
            }
            _ => {}
        }
        if w || d != src {
            self.a.mov(w, d, Rm::R(src));
        }
        // Eerst het veld tegen de bovenkant, dan terug naar zijn plek.
        let up = size - 1 - s;
        let down = if s >= r { up + r } else { r - s - 1 };
        self.a.shift(Shift::Shl, w, d, up);
        self.a.shift(if signed { Shift::Sar } else { Shift::Shr }, w, d, down);
        if !w && up == 0 && down == 0 {
            self.a.mov(false, d, Rm::R(d));
        }
    }

    fn branch(&mut self, i: u32) -> bool {
        let to = side_target(self.pc, i);
        match i >> 24 {
            0x14..=0x17 => {} // B: het blok loopt daar al verder
            0x54 if !bit(i, 4) && bits(i, 3, 1) != 7 => {
                let cc = self.condition(bits(i, 3, 0));
                self.side_exit(cc, to.unwrap());
            }
            0x34 | 0x35 | 0xB4 | 0xB5 => {
                let h = self.read_or_zero(bits(i, 4, 0), RAX);
                self.a.test(bit(i, 31), h, h);
                self.side_exit(if bit(i, 24) { NE } else { E }, to.unwrap());
            }
            0x36 | 0x37 | 0xB6 | 0xB7 => {
                let n = bits(i, 23, 19) | (i >> 31) << 5;
                let h = self.read_or_zero(bits(i, 4, 0), RAX);
                if n < 31 {
                    self.a.test_imm(false, h, 1 << n);
                    self.side_exit(if bit(i, 24) { NE } else { E }, to.unwrap());
                } else {
                    self.a.bt(h, n as u8);
                    self.side_exit(if bit(i, 24) { x86::B } else { AE }, to.unwrap());
                }
            }
            0xD5 => return self.system(i),
            _ => return false,
        }
        true
    }

    fn system(&mut self, i: u32) -> bool {
        let rt = bits(i, 4, 0);
        match i {
            _ if i & 0xFFFF_F01F == 0xD503_201F => {}
            // Het opruimen van de gegevenscache doet niets: het geheugen is hier altijd bij.
            _ if matches!(i & 0xFFFF_FFE0, 0xD50B_7A20 | 0xD50B_7B20 | 0xD50B_7E20) => {}
            _ if i & 0xFFFF_FFE0 == 0xD50B_7420 && rt != 31 => {
                // DC ZVA: 64 bytes nul
                let base = self.read(rt);
                let cold = self.cold();
                self.a.mov(true, RAX, Rm::R(base));
                self.a.alu_imm(Alu::And, true, Rm::R(RAX), -64);
                let Rm::X(b, x, s, _) = self.access(cold, RAX, 1, true) else { unreachable!() };
                self.a.vex(1, 1, false, 0xEF, 0, 0, Rm::R(0));
                (0..4).for_each(|k| self.a.vstore(Rm::X(b, x, s, k * 16), 0));
            }
            _ if i & 0xFFFF_F01F == 0xD503_301F => {
                if bits(i, 7, 5) == 2 {
                    self.a.store_imm32(field!(exclusive_size), 0);
                }
            }
            _ if matches!(i & 0xFFFF_FFE0, 0xD53B_D040 | 0xD53B_D060) => {
                let d = self.write_or_drop(rt, RAX);
                self.a.mov(true, d, if bit(i, 5) { field!(tpidrro) } else { field!(tpidr) });
                self.wrote_or_drop(rt);
            }
            _ => return false,
        }
        true
    }

    // ---- geheugen ----

    /// Controleert een toegang en geeft de hostplek. `addr` is een register dat blijft staan;
    /// RCX en RDX worden gebruikt. Alle registers van de instructie moeten al zijn opgevraagd.
    pub fn access(&mut self, cold: usize, addr: Reg, bytes: u32, write: bool) -> Rm {
        self.a.mov(true, RCX, Rm::R(addr));
        self.a.shift(Shift::Shr, true, RCX, 12);
        if bytes > 1 && bytes <= 16 {
            self.a.test_imm(false, addr, bytes - 1);
            let j = self.a.jcc(NE);
            self.cold[cold].crossing = Some((j, self.a.code.len(), addr, bytes));
        } else if bytes > 1 {
            self.a.mov(false, RDX, Rm::R(addr));
            self.a.alu_imm(Alu::And, false, Rm::R(RDX), PAGE as i32 - 1);
            self.a.alu_imm(Alu::Cmp, false, Rm::R(RDX), PAGE as i32 - bytes as i32);
            self.cold_if(cold, A);
        }
        self.a.alu_imm(Alu::Cmp, true, Rm::R(RCX), Memory::PAGE_COUNT);
        self.cold_if(cold, AE);
        self.a.mov(true, RCX, Rm::X(R14, RCX, 3, if write { Memory::WRITE_TABLE } else { 0 }));
        self.a.test(true, RCX, RCX);
        self.cold_if(cold, E);
        Rm::X(RCX, addr, 0, 0)
    }

    pub fn vload(&mut self, bytes: u32, d: u8, from: Rm) {
        match bytes {
            1 | 2 => {
                self.a.zero_extend(bytes, RDX, from);
                self.a.vex(1, 1, false, 0x6E, d, 0, Rm::R(RDX));
            }
            4 => self.a.vex(1, 1, false, 0x6E, d, 0, from),
            8 => self.a.vmovq(d, from),
            _ => self.a.vmov(d, from),
        }
    }
    pub fn vsave(&mut self, bytes: u32, to: Rm, s: u8) {
        match bytes {
            1 | 2 => {
                self.a.vex(1, 1, false, 0x7E, s, 0, Rm::R(RDX));
                self.a.store(bytes, to, RDX);
            }
            4 => self.a.vex(1, 1, false, 0x7E, s, 0, to),
            8 => self.a.vex(1, 1, false, 0xD6, s, 0, to),
            _ => self.a.vstore(to, s),
        }
    }

    fn load_store(&mut self, i: u32) -> bool {
        let (rt, rn) = (bits(i, 4, 0), bits(i, 9, 5));
        let vector = bit(i, 26);
        match bits(i, 29, 28) {
            0 if vector => self.structures(i),
            0 => self.exclusive(i),
            1 => {
                let opc = bits(i, 31, 30);
                if bit(i, 24) || opc == 3 {
                    return !bit(i, 24) && !vector; // PRFM doet niets
                }
                let bytes = if vector { 4 << opc } else { [4, 8, 4][opc as usize] };
                let d = if vector { self.vwrite(rt) } else { self.write_or_drop(rt, RDX) };
                let cold = self.cold();
                self.a.mov_imm(RAX, self.pc.wrapping_add(sext((bits(i, 23, 5) as u64) << 2, 21)));
                let from = self.access(cold, RAX, bytes, false);
                if vector {
                    self.vload(bytes, d, from);
                    self.vwrote_width(rt, bytes * 8);
                } else {
                    if opc == 2 { self.a.sign_extend(true, 4, d, from) } else { self.a.zero_extend(bytes, d, from) }
                    self.wrote_or_drop(rt);
                }
                true
            }
            2 => self.pair(i),
            _ => {
                let (mut scale, opc) = (bits(i, 31, 30), bits(i, 23, 22));
                if vector && opc & 2 != 0 {
                    if scale != 0 {
                        return false;
                    }
                    scale = 4;
                }
                let load = opc != 0 && (!vector || opc & 1 != 0);
                if !vector && ((scale == 3 && opc >= 2) || (scale == 2 && opc == 3)) {
                    // PRFM is een hint; de andere vormen bestaan niet.
                    return opc == 2 && scale == 3 && (bit(i, 24) || (bit(i, 21) && bits(i, 11, 10) == 2 && bit(i, 14)) || (!bit(i, 21) && !bit(i, 10)));
                }
                // (afstand, later terugschrijven, eerst optellen)
                let (offset, writeback, before) = if bit(i, 24) {
                    ((bits(i, 21, 10) << scale) as i32, false, true)
                } else if bit(i, 21) {
                    if bits(i, 11, 10) != 2 || !bit(i, 14) {
                        return false;
                    }
                    (0, false, true)
                } else {
                    (sext(bits(i, 20, 12) as u64, 9) as i32, bit(i, 10), bits(i, 11, 10) != 1)
                };
                if writeback && load && !vector && rt == rn {
                    return false;
                }
                let base = self.read(rn);
                let indexed = !bit(i, 24) && bit(i, 21);
                let index = if indexed { Some(self.read_or_zero(bits(i, 20, 16), RCX)) } else { None };
                let value = match (vector, load) {
                    (true, true) => self.vwrite(rt),
                    (true, false) => self.vread(rt),
                    (false, true) => self.write_or_drop(rt, RDX),
                    (false, false) if rt == 31 => RDX,
                    (false, false) => self.read(rt),
                };
                let cold = self.cold();
                let addr = if let Some(index) = index {
                    self.index(base, index, bits(i, 15, 13), if bit(i, 12) { scale } else { 0 });
                    RAX
                } else if before && offset != 0 {
                    self.a.lea(true, RAX, Rm::M(base, offset));
                    RAX
                } else {
                    base
                };
                let bytes = 1 << scale;
                let at = self.access(cold, addr, bytes, !load);
                match (vector, load) {
                    (true, true) => {
                        self.vload(bytes, value, at);
                        self.vwrote_width(rt, bytes * 8);
                    }
                    (true, false) => self.vsave(bytes, at, value),
                    (false, false) => {
                        if rt == 31 {
                            self.a.mov_imm(RDX, 0);
                        }
                        self.a.store(bytes, at, value);
                    }
                    _ => {
                        if opc == 1 { self.a.zero_extend(bytes, value, at) } else { self.a.sign_extend(opc == 2, bytes, value, at) }
                        self.wrote_or_drop(rt);
                    }
                }
                if writeback {
                    if before {
                        self.a.mov(true, base, Rm::R(addr));
                    } else {
                        self.a.lea(true, base, Rm::M(base, offset));
                    }
                    self.wrote(rn);
                }
                true
            }
        }
    }

    /// RAX = basis + uitgebreide en verschoven index.
    fn index(&mut self, base: Reg, index: Reg, option: u32, shift: u32) {
        let index = self.extended(index, option);
        if shift == 4 {
            self.a.mov(true, RCX, Rm::R(index));
            self.a.shift(Shift::Shl, true, RCX, 4);
            self.a.lea(true, RAX, Rm::X(base, RCX, 0, 0));
        } else {
            self.a.lea(true, RAX, Rm::X(base, index, shift as u8, 0));
        }
    }

    /// Register met UXTB tot en met SXTX; nieuw in RCX, tenzij er niets te doen is.
    fn extended(&mut self, m: Reg, option: u32) -> Reg {
        let bytes = 1 << (option & 3);
        if bytes == 8 {
            return m;
        }
        if option & 4 != 0 {
            self.a.sign_extend(true, bytes, RCX, Rm::R(m));
        } else {
            self.a.zero_extend(bytes, RCX, Rm::R(m));
        }
        RCX
    }

    fn pair(&mut self, i: u32) -> bool {
        let (rt, rn, rt2, vector) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 14, 10), bit(i, 26));
        let (opc, mode, load) = (bits(i, 31, 30), bits(i, 24, 23), bit(i, 22));
        let bytes = if vector { 4u32 << opc } else { 4 << (opc >> 1) };
        let signed = !vector && opc == 1;
        let writeback = mode & 1 != 0;
        if opc == 3 || (signed && (!load || mode == 0)) || (writeback && load && !vector && (rt == rn || rt2 == rn)) {
            return false;
        }
        let offset = (sext(bits(i, 21, 15) as u64, 7) as i64 * bytes as i64) as i32;
        let base = self.read(rn);
        let mut value = |r: u32| match (vector, load) {
            (true, true) => self.vwrite(r),
            (true, false) => self.vread(r),
            (false, true) => self.write_or_drop(r, RDX),
            (false, false) if r == 31 => RDX,
            (false, false) => self.read(r),
        };
        let (one, two) = (value(rt), value(rt2));
        let cold = self.cold();
        let mut addr = base;
        if mode != 1 && offset != 0 {
            self.a.lea(true, RAX, Rm::M(base, offset));
            addr = RAX;
        } else if load && !vector && one == base {
            // De eerste leesactie overschrijft anders het adres van de tweede.
            self.a.mov(true, RAX, Rm::R(base));
            addr = RAX;
        }
        let at = self.access(cold, addr, bytes * 2, !load);
        let Rm::X(b, x, s, _) = at else { unreachable!() };
        let second = Rm::X(b, x, s, bytes as i32);
        if load {
            for (reg, host, from) in [(rt, one, at), (rt2, two, second)] {
                if vector {
                    self.vload(bytes, host, from);
                    self.vwrote_width(reg, bytes * 8);
                } else {
                    if signed { self.a.sign_extend(true, 4, host, from) } else { self.a.zero_extend(bytes, host, from) }
                    self.wrote_or_drop(reg);
                }
            }
        } else if vector {
            self.vsave(bytes, at, one);
            self.vsave(bytes, second, two);
        } else {
            if rt == 31 || rt2 == 31 {
                self.a.mov_imm(RDX, 0);
            }
            self.a.store(bytes, at, one);
            self.a.store(bytes, second, two);
        }
        if writeback {
            if mode == 1 {
                self.a.lea(true, base, Rm::M(base, offset));
            } else {
                self.a.mov(true, base, Rm::R(addr));
            }
            self.wrote(rn);
        }
        true
    }

    /// LDXR, STXR, LDAR, STLR en hun verwanten, met één of twee registers.
    fn exclusive(&mut self, i: u32) -> bool {
        let (rt, rn, rt2, rs) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 14, 10), bits(i, 20, 16));
        let bytes = 1u32 << bits(i, 31, 30);
        let (ordered, load, pair) = (bit(i, 23), bit(i, 22), bit(i, 21));
        if bit(i, 24) || (ordered && (pair || !bit(i, 15))) || (pair && bytes < 4) {
            return false;
        }
        let total = if pair { bytes * 2 } else { bytes };
        let base = self.read(rn);
        let mut value = |r: u32| match load {
            true => self.write_or_drop(r, RDX),
            false if r == 31 => RDX,
            false => self.read(r),
        };
        let one = value(rt);
        let two = if pair { value(rt2) } else { RDX };
        let status = (!ordered && !load).then(|| self.write_or_drop(rs, RDX));
        let cold = self.cold();
        self.a.mov(true, RAX, Rm::R(base));
        if status.is_some() {
            self.a.alu_imm(Alu::Cmp, false, field!(exclusive_size), total as i32);
            self.cold_if(cold, NE);
            self.a.alu(Alu::Cmp, true, RAX, field!(exclusive));
            self.cold_if(cold, NE);
        }
        let at = self.access(cold, RAX, total, !load);
        let Rm::X(b, x, s, _) = at else { unreachable!() };
        let second = Rm::X(b, x, s, bytes as i32);
        if load {
            if !ordered {
                self.a.store(8, field!(exclusive), RAX);
                self.a.store_imm32(field!(exclusive_size), total);
            }
            self.a.zero_extend(bytes, one, at);
            self.wrote_or_drop(rt);
            if pair {
                self.a.zero_extend(bytes, two, second);
                self.wrote_or_drop(rt2);
            }
            return true;
        }
        if rt == 31 || rt2 == 31 {
            self.a.mov_imm(RDX, 0);
        }
        self.a.store(bytes, at, one);
        if pair {
            self.a.store(bytes, second, two);
        }
        if let Some(status) = status {
            self.a.store_imm32(field!(exclusive_size), 0);
            self.a.mov_imm(status, 0);
            self.wrote_or_drop(rs);
        }
        true
    }

    /// LD1 en ST1 van één element, en LD1R.
    fn one_lane(&mut self, i: u32) -> bool {
        let (rt, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (q, post, load, size) = (bit(i, 30), bit(i, 23), bit(i, 22), bits(i, 11, 10));
        let all = bits(i, 15, 13) == 6;
        let index = (q as u32) << 3 | bits(i, 12, 10);
        let (scale, lane) = match (bits(i, 15, 13), size) {
            (6, _) if load && !bit(i, 12) => (size, 0),
            (0, _) => (0, index),
            (2, 0 | 2) => (1, index >> 1),
            (4, 0) => (2, index >> 2),
            (4, 1) if !bit(i, 12) => (3, index >> 3),
            _ => return false,
        };
        if bit(i, 31) || bit(i, 21) || (!post && rm != 0) || (all && scale == 3 && !q) {
            return false;
        }
        let bytes = 1u32 << scale;
        let base = self.read(rn);
        let step = if post && rm != 31 { Some(self.read(rm)) } else { None };
        let v = if all { self.vwrite(rt) } else { self.vread(rt) };
        let cold = self.cold();
        let at = self.access(cold, base, bytes, !load);
        if all {
            self.vload(bytes, 0, at);
            self.repeat(bytes * 8, 0, 0, 0);
            self.done(rt, v, if q { 128 } else { 64 }, 0);
        } else if load {
            self.a.zero_extend(bytes, RDX, at);
            self.insert(bytes * 8, v, RDX, lane);
            self.vwrote(rt);
        } else {
            self.take(bytes * 8, RDX, v, lane);
            self.a.store(bytes, at, RDX);
        }
        self.step_base(rn, base, post, step, bytes);
        true
    }

    fn step_base(&mut self, rn: u32, base: Reg, post: bool, step: Option<Reg>, bytes: u32) {
        if post {
            match step {
                Some(m) => self.a.lea(true, base, Rm::X(base, m, 0, 0)),
                None => self.a.lea(true, base, Rm::M(base, bytes as i32)),
            }
            self.wrote(rn);
        }
    }

    /// LD1 en ST1 met hele registers; de gevlochten vormen doet de interpreter.
    fn structures(&mut self, i: u32) -> bool {
        let (rt, rn, rm) = (bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (post, load) = (bit(i, 23), bit(i, 22));
        if bit(i, 24) {
            return self.one_lane(i);
        }
        let count = match bits(i, 15, 12) {
            0b0010 => 4,
            0b0110 => 3,
            0b0111 => 1,
            0b1010 => 2,
            _ => return false,
        };
        if bit(i, 31) || bit(i, 21) || (!post && rm != 0) {
            return false;
        }
        let bytes = if bit(i, 30) { 16 } else { 8 };
        let base = self.read(rn);
        let step = if post && rm != 31 { Some(self.read(rm)) } else { None };
        let regs: Vec<u8> = (0..count).map(|k| if load { self.vwrite((rt + k) % 32) } else { self.vread((rt + k) % 32) }).collect();
        let cold = self.cold();
        let Rm::X(b, x, s, _) = self.access(cold, base, bytes * count, !load) else { unreachable!() };
        for (k, h) in regs.into_iter().enumerate() {
            let at = Rm::X(b, x, s, k as i32 * bytes as i32);
            if load {
                self.vload(bytes, h, at);
                self.vwrote((rt + k as u32) % 32);
            } else {
                self.vsave(bytes, at, h);
            }
        }
        self.step_base(rn, base, post, step, bytes * count);
        true
    }

    // ---- rekenen met registers ----

    /// Verschoven tweede waarde; nieuw in RCX, tenzij er niets te doen is.
    fn shifted(&mut self, m: Reg, kind: u32, amount: u32, w: bool) -> Reg {
        if amount == 0 {
            return m;
        }
        self.a.mov(w, RCX, Rm::R(m));
        self.a.shift([Shift::Shl, Shift::Shr, Shift::Sar, Shift::Ror][kind as usize], w, RCX, amount);
        RCX
    }

    fn register(&mut self, i: u32) -> bool {
        let (w, rd, rn, rm) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let amount = bits(i, 15, 10);
        if !bit(i, 28) {
            return if bit(i, 24) { self.add_sub(i) } else { self.logic(i) };
        }
        if bit(i, 24) {
            return self.multiply(i);
        }
        let (op, s) = (bit(i, 30), bit(i, 29));
        match bits(i, 23, 21) {
            0 if amount == 0 => {
                let (a, b) = (self.read_or_zero(rn, RAX), self.read_or_zero(rm, RCX));
                let d = self.write_or_drop(rd, RAX);
                self.a.mov(w, RAX, Rm::R(a));
                if op {
                    self.a.alu8_imm(Alu::Cmp, field!(c), 1);
                    self.a.alu(Alu::Sbb, w, RAX, Rm::R(b));
                } else {
                    self.a.zero_extend(1, RDX, field!(c));
                    self.a.alu8_imm(Alu::Add, Rm::R(RDX), 0xFF);
                    self.a.alu(Alu::Adc, w, RAX, Rm::R(b));
                }
                self.a.mov(w, d, Rm::R(RAX));
                self.wrote_or_drop(rd);
                if s {
                    self.set_flags(if op { Kind::Sub } else { Kind::Add });
                }
            }
            2 if s && !bit(i, 10) && !bit(i, 4) => {
                let a = self.read_or_zero(rn, RAX);
                let b = if bit(i, 11) { None } else { Some(self.read_or_zero(rm, RCX)) };
                let cond = bits(i, 15, 12);
                if cond >> 1 == 7 {
                    return false;
                }
                let cc = self.condition(cond);
                let no = self.a.jcc(cc.not());
                match (b, op) {
                    (Some(b), true) => self.a.alu(Alu::Cmp, w, a, Rm::R(b)),
                    (None, true) => self.a.alu_imm(Alu::Cmp, w, Rm::R(a), rm as i32),
                    (b, false) => {
                        self.a.mov(w, RAX, Rm::R(a));
                        match b {
                            Some(b) => self.a.alu(Alu::Add, w, RAX, Rm::R(b)),
                            None => self.a.alu_imm(Alu::Add, w, Rm::R(RAX), rm as i32),
                        }
                    }
                }
                self.set_all_flags(if op { Kind::Sub } else { Kind::Add });
                self.or_flags(no, bits(i, 3, 0));
            }
            4 if !s && !bit(i, 11) => {
                let cond = bits(i, 15, 12);
                if cond >> 1 == 7 {
                    return false;
                }
                let a = self.read_or_zero(rn, RCX);
                let b = self.read_or_zero(rm, RAX);
                let d = self.write_or_drop(rd, RAX);
                let cc = self.condition(cond);
                if rn == 31 && rm == 31 && op != bit(i, 10) {
                    // CSET en CSETM
                    self.a.setcc(cc.not(), Rm::R(RAX));
                    self.a.zero_extend(1, RAX, Rm::R(RAX));
                    if op {
                        self.a.neg(w, RAX);
                    }
                    self.a.mov(w, d, Rm::R(RAX));
                } else {
                    if bit(i, 10) && !op {
                        self.a.lea(w, RAX, Rm::M(b, 1));
                    } else {
                        self.a.mov(w, RAX, Rm::R(b));
                    }
                    if op {
                        self.a.not(w, RAX);
                        if bit(i, 10) {
                            self.a.lea(w, RAX, Rm::M(RAX, 1));
                        }
                    }
                    self.a.cmov(cc, w, RAX, a);
                    self.a.mov(w, d, Rm::R(RAX));
                }
                self.wrote_or_drop(rd);
            }
            6 if !s && op => {
                if rm != 0 || !matches!((amount, w), (0..=2 | 4, _) | (3, true)) || (amount == 1 && w) {
                    return false;
                }
                let a = self.read_or_zero(rn, RAX);
                let d = self.write_or_drop(rd, RAX);
                match amount {
                    4 => self.a.lzcnt(w, d, a),
                    _ => {
                        self.a.mov(w, RAX, Rm::R(a));
                        self.a.bswap(w, RAX);
                        match amount {
                            0 => self.reverse_in_bytes(w),
                            1 => self.a.shift(Shift::Ror, false, RAX, 16),
                            2 if w => self.a.shift(Shift::Ror, true, RAX, 32),
                            _ => {}
                        }
                        self.a.mov(w, d, Rm::R(RAX));
                    }
                }
                self.wrote_or_drop(rd);
            }
            6 if !s => {
                if !matches!(amount, 2 | 3 | 8..=11 | 20..=23) || (amount >= 16 && w != (amount == 23)) {
                    return false;
                }
                let (a, b) = (self.read_or_zero(rn, RAX), self.read_or_zero(rm, RCX));
                let d = self.write_or_drop(rd, RAX);
                match amount {
                    2 | 3 => self.divide(w, amount == 3, d, a, b),
                    8 => self.a.shift_by(1, w, d, a, b),
                    9 => self.a.shift_by(3, w, d, a, b),
                    10 => self.a.shift_by(2, w, d, a, b),
                    11 => {
                        self.a.mov(w, RAX, Rm::R(a));
                        self.a.mov(w, RCX, Rm::R(b));
                        self.a.ror_cl(w, RAX);
                        self.a.mov(w, d, Rm::R(RAX));
                    }
                    _ => {
                        self.a.mov(false, RAX, Rm::R(a));
                        self.a.crc32c(1 << (amount & 3), RAX, b);
                        self.a.mov(false, d, Rm::R(RAX));
                    }
                }
                self.wrote_or_drop(rd);
            }
            _ => return false,
        }
        true
    }

    /// RAX: bits binnen elke byte omkeren.
    fn reverse_in_bytes(&mut self, w: bool) {
        for (shift, mask) in [(1, 0x5555_5555_5555_5555u64), (2, 0x3333_3333_3333_3333), (4, 0x0F0F_0F0F_0F0F_0F0F)] {
            self.a.mov_imm(RDX, if w { mask } else { mask as u32 as u64 });
            self.a.mov(w, RCX, Rm::R(RAX));
            self.a.shift(Shift::Shr, w, RCX, shift);
            self.a.alu(Alu::And, w, RCX, Rm::R(RDX));
            self.a.alu(Alu::And, w, RAX, Rm::R(RDX));
            self.a.shift(Shift::Shl, w, RAX, shift);
            self.a.alu(Alu::Or, w, RAX, Rm::R(RCX));
        }
    }

    /// Delen door nul geeft nul, en het kleinste getal door -1 blijft zichzelf; x86 zou stoppen.
    fn divide(&mut self, w: bool, signed: bool, d: Reg, a: Reg, b: Reg) {
        self.a.mov(w, RCX, Rm::R(b));
        self.a.mov(w, RAX, Rm::R(a));
        self.a.test(w, RCX, RCX);
        let zero = self.a.jcc(E);
        let mut end = Vec::new();
        if signed {
            self.a.alu_imm(Alu::Cmp, w, Rm::R(RCX), -1);
            let normal = self.a.jcc(NE);
            self.a.neg(w, RAX);
            end.push(self.a.jmp());
            self.a.land(normal);
            self.a.sign_rdx(w);
        } else {
            self.a.mov_imm(RDX, 0);
        }
        self.a.div(w, signed, RCX);
        end.push(self.a.jmp());
        self.a.land(zero);
        self.a.mov_imm(RAX, 0);
        end.into_iter().for_each(|j| self.a.land(j));
        self.a.mov(w, d, Rm::R(RAX));
    }

    fn logic(&mut self, i: u32) -> bool {
        let (w, rd, rn, rm) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (amount, kind, invert, opc) = (bits(i, 15, 10), bits(i, 23, 22), bit(i, 21), bits(i, 30, 29));
        if !w && amount >= 32 {
            return false;
        }
        let m = self.read_or_zero(rm, RCX);
        if opc == 1 && rn == 31 {
            // MOV en MVN
            if rd == 31 {
                return true;
            }
            let d = self.write(rd);
            let b = self.shifted(m, kind, amount, w);
            self.a.mov(w, d, Rm::R(b));
            if invert {
                self.a.not(w, d);
            }
            self.wrote(rd);
            return true;
        }
        let a = self.read_or_zero(rn, RAX);
        let d = self.write_or_drop(rd, RAX);
        let mut b = self.shifted(m, kind, amount, w);
        if invert {
            if b != RCX {
                self.a.mov(w, RCX, Rm::R(b));
            }
            self.a.not(w, RCX);
            b = RCX;
        }
        if opc == 3 && rd == 31 {
            self.a.test(w, a, b);
        } else {
            self.binary([Alu::And, Alu::Or, Alu::Xor, Alu::And][opc as usize], w, d, a, Rm::R(b));
            self.wrote_or_drop(rd);
        }
        if opc == 3 {
            self.set_flags(Kind::Logic);
        }
        true
    }

    fn add_sub(&mut self, i: u32) -> bool {
        let (w, rd, rn, rm) = (bit(i, 31), bits(i, 4, 0), bits(i, 9, 5), bits(i, 20, 16));
        let (sub, flags, extend) = (bit(i, 30), bit(i, 29), bit(i, 21));
        let (kind, amount) = (bits(i, 23, 22), bits(i, 15, 10));
        if if extend { kind != 0 || bits(i, 12, 10) > 4 } else { kind == 3 || (!w && amount >= 32) } {
            return false;
        }
        let m = self.read_or_zero(rm, RCX);
        let a = if extend { self.read(rn) } else { self.read_or_zero(rn, RAX) };
        let to_sp = extend && !flags;
        let d = if to_sp { self.write(rd) } else { self.write_or_drop(rd, RAX) };
        let (mut b, left) = if extend {
            (self.extended(m, bits(i, 15, 13)), bits(i, 12, 10))
        } else if kind == 0 && amount <= 3 && !sub && !flags {
            (m, amount)
        } else {
            (self.shifted(m, kind, amount, w), 0)
        };
        if !sub && !flags && left <= 3 {
            self.a.lea(w, d, Rm::X(a, b, left as u8, 0));
        } else {
            if left > 0 {
                self.a.mov(true, RCX, Rm::R(b));
                self.a.shift(Shift::Shl, true, RCX, left);
                b = RCX;
            }
            if sub && flags && rd == 31 {
                self.a.alu(Alu::Cmp, w, a, Rm::R(b));
            } else {
                self.binary(if sub { Alu::Sub } else { Alu::Add }, w, d, a, Rm::R(b));
            }
        }
        if to_sp { self.wrote(rd) } else { self.wrote_or_drop(rd) }
        if flags {
            self.set_flags(if sub { Kind::Sub } else { Kind::Add });
        }
        true
    }

    fn multiply(&mut self, i: u32) -> bool {
        let (w, sub, rd, ra) = (bit(i, 31), bit(i, 15), bits(i, 4, 0), bits(i, 14, 10));
        let op = bits(i, 23, 21);
        if bits(i, 30, 29) != 0 || !matches!((op, w), (0, _) | (1 | 5, true) | (2 | 6, true)) || (matches!(op, 2 | 6) && sub) {
            return false;
        }
        let a = self.read_or_zero(bits(i, 9, 5), RAX);
        let b = self.read_or_zero(bits(i, 20, 16), RCX);
        let c = if ra == 31 || matches!(op, 2 | 6) { None } else { Some(self.read(ra)) };
        let d = self.write_or_drop(rd, RAX);
        match op {
            2 | 6 => {
                self.a.mov(true, RAX, Rm::R(a));
                self.a.mul_wide(op == 2, b);
                self.a.mov(true, d, Rm::R(RDX));
                self.wrote_or_drop(rd);
                return true;
            }
            1 => {
                self.a.sign_extend(true, 4, RAX, Rm::R(a));
                self.a.sign_extend(true, 4, RCX, Rm::R(b));
                self.a.imul(true, RAX, Rm::R(RCX));
            }
            5 => {
                self.a.mov(false, RAX, Rm::R(a));
                self.a.mov(false, RCX, Rm::R(b));
                self.a.imul(true, RAX, Rm::R(RCX));
            }
            _ => {
                self.a.mov(w, RAX, Rm::R(a));
                self.a.imul(w, RAX, Rm::R(b));
            }
        }
        match (c, sub) {
            (Some(c), true) => {
                self.a.mov(w, RCX, Rm::R(c));
                self.a.alu(Alu::Sub, w, RCX, Rm::R(RAX));
                self.a.mov(w, d, Rm::R(RCX));
            }
            (Some(c), false) => self.a.lea(w, d, Rm::X(RAX, c, 0, 0)),
            (None, _) => {
                if sub {
                    self.a.neg(w, RAX);
                }
                self.a.mov(w, d, Rm::R(RAX));
            }
        }
        self.wrote_or_drop(rd);
        true
    }
}

/// Doel van een sprong die ook niet kan worden genomen.
fn side_target(pc: u64, i: u32) -> Option<u64> {
    let by = |offset: u32, n: u32| Some(pc.wrapping_add(sext((offset as u64) << 2, n)));
    match i >> 24 & 0x7E {
        0x34 => by(bits(i, 23, 5), 21),
        0x36 => by(bits(i, 18, 5), 16),
        _ if i >> 24 == 0x54 && !bit(i, 4) => by(bits(i, 23, 5), 21),
        _ => None,
    }
}
