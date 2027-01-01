//! Vertaalt shaders van de Switch-videochip naar SPIR-V.
//!
//! Registers worden gewone variabelen; het stuurprogramma van de videokaart maakt daar weer
//! snelle code van. Sprongen gaan via een variabele met het volgende blok, zie `flow`.

mod flow;

use super::formats::Number;
use super::spirv::{built_in, decoration, op, std450, storage, Builder};
use flow::{guard, Pc};
use std::collections::{BTreeMap, HashMap};

/// Plekken voor constanten en beelden per deel van de tekenstraat.
pub const CONST_SLOTS: usize = 18;
/// Opslagbuffers komen na de beelden.
pub const STORAGE_FIRST: u32 = 64;
pub const STAGE_BINDINGS: u32 = 80;
/// Alleen bij rekenprogramma's: beelden om in te schrijven.
pub const SURFACE_FIRST: u32 = 80;
const RZ: u64 = 255;
/// Wat na een punt van wachten voor iedereen zichtbaar moet zijn: buffers, gedeeld geheugen en beelden.
const SEEN: u32 = 0x8 | 0x40 | 0x100 | 0x800;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Stage {
    Vertex,
    Fragment,
    Compute,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Dim {
    D1,
    D2,
    D3,
    Cube,
}

/// Een beeld dat de shader gebruikt: waar het nummer ervan staat, en hoe het gelezen wordt.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Texture {
    pub slot: u32,
    pub offset: u32,
    /// Los opgegeven sampler.
    pub sampler: Option<(u32, u32)>,
    pub dim: Dim,
    pub array: bool,
    pub shadow: bool,
}

/// Een beeld waar een rekenprogramma rechtstreeks in leest of schrijft.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Surface {
    pub slot: u32,
    pub offset: u32,
    pub dim: Dim,
    pub array: bool,
    /// De ruwe bits, los van wat ze in het formaat betekenen.
    pub raw: bool,
}

/// Wat er buiten de code om bepaalt hoe de shader eruit moet zien.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Options {
    /// Soort getallen per beeld, in de volgorde van `Info::textures`.
    pub textures: Vec<Number>,
    /// Hetzelfde voor `Info::surfaces`.
    pub surfaces: Vec<Number>,
    /// Hoekpunten: soort getallen per ingang, en of het vierde kanaal 1 moet zijn.
    pub inputs: Vec<(Number, bool)>,
    /// Hoekpunten: welke doorgegeven waarden de pixelshader leest.
    pub wanted: u32,
    /// Hoekpunten: diepte loopt van -1 tot 1 in plaats van 0 tot 1.
    pub wide_depth: bool,
    /// Hoekpunten: puntgrootte als de shader die niet zelf zet (bits van een kommagetal).
    pub point_size: Option<u32>,
    /// Pixels: soort getallen per doel.
    pub outputs: [Number; 8],
    /// Pixels: vergelijking en grens waaronder een pixel vervalt.
    pub alpha_test: Option<(u32, u32)>,
}

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub textures: Vec<Texture>,
    /// Opslagbuffers: tabel en plek waar adres (8 bytes) en grootte (4 bytes) staan.
    pub storages: Vec<(u32, u32)>,
    /// Welke daarvan beschreven worden, een bit per buffer.
    pub written: u32,
    /// Beelden om in te schrijven, en of dat echt gebeurt.
    pub surfaces: Vec<(Surface, bool)>,
    /// Hoeveel bytes van elke tabel constanten gebruikt worden.
    pub consts: [u32; CONST_SLOTS],
    /// Algemene ingangen die gelezen worden.
    pub inputs: u32,
    /// De shader kijkt zelf naar het nummer van het hoekpunt.
    pub vertex_id: bool,
    /// Lengte van de code in bytes.
    pub size: u32,
}

pub struct Shader {
    pub code: Vec<u32>,
    pub info: Info,
}

/// Kopregels van 20 woorden voor de code. Rekenprogramma's hebben die niet; daar staan hier de
/// maten uit de startopdracht: lokaal geheugen op 1 en 2, gedeeld op 3, en de groep op 4 tot 6.
pub const HEADER: usize = 20;

pub fn translate(stage: Stage, header: &[u32; HEADER], fetch: impl FnMut(Pc) -> Option<u64>, options: &Options) -> Result<Shader, String> {
    let (blocks, size) = flow::blocks(fetch)?;
    let mut t = Translator::new(stage, header, options);
    t.info.size = size;
    t.body(&blocks)?;
    if !t.problems.is_empty() {
        let list: Vec<_> = t.problems.iter().take(12).map(|((e, _), (o, pc))| format!("{e} ({o:#018x} op {pc:#x})")).collect();
        return Err(list.join(", "));
    }
    Ok(t.finish())
}

struct Types {
    void: u32,
    bool: u32,
    u32: u32,
    i32: u32,
    f32: u32,
}

struct Translator<'a> {
    b: Builder,
    t: Types,
    stage: Stage,
    header: &'a [u32; HEADER],
    options: &'a Options,
    info: Info,
    regs: HashMap<u32, u32>,
    /// Waarden die in dit stuk rechte code al in een register bekend zijn.
    known: HashMap<u32, u32>,
    preds: [u32; 7],
    /// Nul, negatief, overloop en onthouden.
    flags: [u32; 4],
    consts: [u32; CONST_SLOTS],
    samplers: Vec<u32>,
    storages: Vec<u32>,
    surfaces: Vec<u32>,
    /// Waarden die zo uit een tabel constanten komen: tabel en plek.
    loaded: HashMap<u32, (u32, u32)>,
    generics: HashMap<u32, u32>,
    builtins: HashMap<u32, u32>,
    /// Plaats en clipafstanden worden pas aan het eind doorgegeven.
    position: u32,
    clips: [u32; 8],
    clips_used: bool,
    point_size_set: bool,
    /// Lokaal geheugen, als de shader dat gebruikt.
    memory: u32,
    /// Geheugen dat een groep van een rekenprogramma deelt.
    shared: u32,
    /// Code van het huidige blok, om waarden terug te zoeken.
    block: Vec<(Pc, u64)>,
    at: usize,
    /// Wat er niet vertaald kon worden: reden en soort instructie, met het eerste voorbeeld.
    problems: BTreeMap<(String, u32), (u64, Pc)>,
}

/// Los opgegeven sampler: tabel en plek.
type Sampler = Option<(u32, u32)>;
type R<T> = Result<T, String>;

/// Waar de tweede waarde van een rekeninstructie vandaan komt.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Reg,
    Const,
    Imm,
    /// Tweede uit een register, derde uit de constanten.
    Swapped,
}

fn bits(op: u64, at: u32, len: u32) -> u32 {
    (op >> at) as u32 & (1u64 << len).wrapping_sub(1) as u32
}
fn bit(op: u64, at: u32) -> bool {
    op >> at & 1 != 0
}

impl<'a> Translator<'a> {
    fn new(stage: Stage, header: &'a [u32; HEADER], options: &'a Options) -> Self {
        let mut b = Builder::new();
        let t = Types {
            void: b.ty(op::TYPE_VOID, &[]),
            bool: b.ty(op::TYPE_BOOL, &[]),
            u32: b.ty(op::TYPE_INT, &[32, 0]),
            i32: b.ty(op::TYPE_INT, &[32, 1]),
            f32: b.ty(op::TYPE_FLOAT, &[32]),
        };
        let no = b.constant(op::CONSTANT_FALSE, t.bool, &[]);
        let preds = std::array::from_fn(|_| b.local(t.bool, no));
        let flags = std::array::from_fn(|_| b.local(t.bool, no));
        let zero = b.constant(op::CONSTANT, t.f32, &[0]);
        let (mut position, mut clips) = (0, [0; 8]);
        if stage == Stage::Vertex {
            let one = b.constant(op::CONSTANT, t.f32, &[1f32.to_bits()]);
            let vec4 = b.ty(op::TYPE_VECTOR, &[t.f32, 4]);
            let start = b.constant(op::CONSTANT_COMPOSITE, vec4, &[zero, zero, zero, one]);
            position = b.local(vec4, start);
            clips = std::array::from_fn(|_| b.local(t.f32, zero));
        }
        Self {
            b,
            t,
            stage,
            header,
            options,
            info: Info::default(),
            regs: HashMap::new(),
            known: HashMap::new(),
            preds,
            flags,
            consts: [0; CONST_SLOTS],
            samplers: Vec::new(),
            storages: Vec::new(),
            surfaces: Vec::new(),
            loaded: HashMap::new(),
            generics: HashMap::new(),
            builtins: HashMap::new(),
            position,
            clips,
            clips_used: false,
            point_size_set: false,
            memory: 0,
            shared: 0,
            block: Vec::new(),
            at: 0,
            problems: BTreeMap::new(),
        }
    }

    // ---- Kleine bouwstenen ----

    fn u(&mut self, v: u32) -> u32 {
        self.b.constant(op::CONSTANT, self.t.u32, &[v])
    }
    fn f(&mut self, v: f32) -> u32 {
        self.b.constant(op::CONSTANT, self.t.f32, &[v.to_bits()])
    }
    fn truth(&mut self, v: bool) -> u32 {
        self.b.constant(if v { op::CONSTANT_TRUE } else { op::CONSTANT_FALSE }, self.t.bool, &[])
    }
    fn vec(&mut self, ty: u32, n: u32) -> u32 {
        if n == 1 { ty } else { self.b.ty(op::TYPE_VECTOR, &[ty, n]) }
    }
    fn uop(&mut self, o: u16, args: &[u32]) -> u32 {
        self.b.op(o, self.t.u32, args)
    }
    fn bop(&mut self, o: u16, args: &[u32]) -> u32 {
        self.b.op(o, self.t.bool, args)
    }
    /// Rekenen met kommagetallen: niet samenvoegen of herschikken, anders sluiten vlakken die
    /// in twee keer getekend worden niet precies op elkaar aan.
    fn fop(&mut self, o: u16, args: &[u32]) -> u32 {
        let id = self.b.op(o, self.t.f32, args);
        self.b.decorate(id, &[decoration::NO_CONTRACTION]);
        id
    }
    fn fext(&mut self, f: u32, args: &[u32]) -> u32 {
        self.b.ext(self.t.f32, f, args)
    }
    fn as_f(&mut self, v: u32) -> u32 {
        self.b.op(op::BITCAST, self.t.f32, &[v])
    }
    fn as_i(&mut self, v: u32) -> u32 {
        self.b.op(op::BITCAST, self.t.i32, &[v])
    }
    fn as_u(&mut self, v: u32) -> u32 {
        self.b.op(op::BITCAST, self.t.u32, &[v])
    }
    fn select(&mut self, ty: u32, c: u32, a: u32, b: u32) -> u32 {
        self.b.op(op::SELECT, ty, &[c, a, b])
    }

    fn var(&mut self, r: u32) -> u32 {
        if let Some(v) = self.regs.get(&r) {
            return *v;
        }
        let zero = self.u(0);
        let v = self.b.local(self.t.u32, zero);
        self.regs.insert(r, v);
        v
    }
    fn reg(&mut self, r: u64) -> u32 {
        let r = (r & 255) as u32;
        if r == 255 {
            return self.u(0);
        }
        if let Some(v) = self.known.get(&r) {
            return *v;
        }
        let var = self.var(r);
        let v = self.b.op(op::LOAD, self.t.u32, &[var]);
        self.known.insert(r, v);
        v
    }
    fn freg(&mut self, r: u64) -> u32 {
        let v = self.reg(r);
        self.as_f(v)
    }
    fn set(&mut self, r: u64, v: u32) {
        let r = (r & 255) as u32;
        if r != 255 {
            let var = self.var(r);
            self.b.stmt(op::STORE, &[var, v]);
            self.known.insert(r, v);
        }
    }
    fn fset(&mut self, r: u64, v: u32) {
        let v = self.as_u(v);
        self.set(r, v);
    }

    /// Predicaat uit een veld van vier bits: nummer en daarboven "omgekeerd".
    fn pred(&mut self, field: u32) -> u32 {
        let not = field & 8 != 0;
        if field & 7 == 7 {
            return self.truth(!not);
        }
        let v = self.b.op(op::LOAD, self.t.bool, &[self.preds[(field & 7) as usize]]);
        if not { self.bop(op::LOGICAL_NOT, &[v]) } else { v }
    }
    fn set_pred(&mut self, n: u32, v: u32) {
        if n & 7 != 7 {
            self.b.stmt(op::STORE, &[self.preds[(n & 7) as usize], v]);
        }
    }
    /// En, of, uitsluitend-of.
    fn logic(&mut self, how: u32, a: u32, b: u32) -> u32 {
        self.bop([op::LOGICAL_AND, op::LOGICAL_OR, op::LOGICAL_NOT_EQUAL, op::LOGICAL_AND][how as usize & 3], &[a, b])
    }
    fn flag(&mut self, n: usize) -> u32 {
        self.b.op(op::LOAD, self.t.bool, &[self.flags[n]])
    }
    fn set_sign_flags(&mut self, v: u32) {
        let zero = self.u(0);
        let (z, i) = (self.bop(op::I_EQUAL, &[v, zero]), self.as_i(v));
        let n = self.bop(op::S_LESS, &[i, zero]);
        self.b.stmt(op::STORE, &[self.flags[0], z]);
        self.b.stmt(op::STORE, &[self.flags[1], n]);
    }

    fn const_buffer(&mut self, slot: u32, used: u32) -> R<u32> {
        let slot = slot as usize;
        if slot >= CONST_SLOTS {
            return Err(format!("constantentabel {slot}"));
        }
        self.info.consts[slot] = self.info.consts[slot].max(used.min(0x1_0000));
        if self.consts[slot] == 0 {
            let vec4 = self.vec(self.t.u32, 4);
            let count = self.u(4096);
            let array = self.b.ty(op::TYPE_ARRAY, &[vec4, count]);
            let known = self.b.ty(op::TYPE_STRUCT, &[array]);
            if self.consts.iter().all(|c| *c == 0) {
                self.b.decorate(array, &[decoration::ARRAY_STRIDE, 16]);
                self.b.decorate(known, &[decoration::BLOCK]);
                self.b.decorate_member(known, &[0, decoration::OFFSET, 0]);
            }
            let v = self.b.variable(storage::UNIFORM, known);
            self.bind(v, slot as u32);
            self.consts[slot] = v;
        }
        Ok(self.consts[slot])
    }
    fn bind(&mut self, v: u32, n: u32) {
        let first = if self.stage == Stage::Fragment { STAGE_BINDINGS } else { 0 };
        self.b.decorate(v, &[decoration::DESCRIPTOR_SET, 0]);
        self.b.decorate(v, &[decoration::BINDING, first + n]);
    }
    fn load_const(&mut self, slot: u32, offset: u32) -> R<u32> {
        let buffer = self.const_buffer(slot, offset + 4)?;
        let pointer = self.b.pointer(storage::UNIFORM, self.t.u32);
        let (zero, row, column) = (self.u(0), self.u(offset / 16), self.u(offset / 4 % 4));
        let p = self.b.op(op::ACCESS_CHAIN, pointer, &[buffer, zero, row, column]);
        let v = self.uop(op::LOAD, &[p]);
        self.loaded.insert(v, (slot, offset));
        Ok(v)
    }
    /// Constante op een berekend byteadres.
    fn load_const_at(&mut self, slot: u32, address: u32) -> R<u32> {
        let buffer = self.const_buffer(slot, u32::MAX)?;
        let pointer = self.b.pointer(storage::UNIFORM, self.t.u32);
        let (zero, two, three, four, last) = (self.u(0), self.u(2), self.u(3), self.u(4), self.u(4095));
        let row = self.uop(op::SHIFT_RIGHT_LOGICAL, &[address, four]);
        let row = self.uop(op::BITWISE_AND, &[row, last]);
        let column = self.uop(op::SHIFT_RIGHT_LOGICAL, &[address, two]);
        let column = self.uop(op::BITWISE_AND, &[column, three]);
        let p = self.b.op(op::ACCESS_CHAIN, pointer, &[buffer, zero, row, column]);
        Ok(self.uop(op::LOAD, &[p]))
    }

    fn const_operand(&mut self, o: u64) -> R<u32> {
        self.load_const(bits(o, 34, 5), bits(o, 20, 14) * 4)
    }
    /// Tweede waarde als geheel getal (ruwe bits).
    fn b_int(&mut self, o: u64, form: Form) -> R<u32> {
        match form {
            Form::Reg => Ok(self.reg(o >> 20)),
            Form::Const => self.const_operand(o),
            Form::Swapped => Ok(self.reg(o >> 39)),
            Form::Imm => Ok(self.u(bits(o, 20, 19) | if bit(o, 56) { 0xFFF8_0000 } else { 0 })),
        }
    }
    /// Tweede waarde als kommagetal.
    fn b_float(&mut self, o: u64, form: Form) -> R<u32> {
        if form == Form::Imm {
            let v = bits(o, 20, 19) << 12 | u32::from(bit(o, 56)) << 31;
            return Ok(self.b.constant(op::CONSTANT, self.t.f32, &[v]));
        }
        let v = self.b_int(o, form)?;
        Ok(self.as_f(v))
    }
    /// Derde waarde.
    fn c_int(&mut self, o: u64, form: Form) -> R<u32> {
        if form == Form::Swapped { self.const_operand(o) } else { Ok(self.reg(o >> 39)) }
    }
    fn f_mod(&mut self, mut v: u32, abs: bool, neg: bool) -> u32 {
        if abs {
            v = self.fext(std450::F_ABS, &[v]);
        }
        if neg {
            v = self.b.op(op::F_NEGATE, self.t.f32, &[v]);
        }
        v
    }
    fn saturate(&mut self, v: u32, on: bool) -> u32 {
        if !on {
            return v;
        }
        let (zero, one) = (self.f(0.0), self.f(1.0));
        self.fext(std450::N_CLAMP, &[v, zero, one])
    }
    fn negate(&mut self, v: u32, on: bool) -> u32 {
        let zero = self.u(0);
        if on { self.uop(op::I_SUB, &[zero, v]) } else { v }
    }
    fn invert(&mut self, v: u32, on: bool) -> u32 {
        if on { self.uop(op::NOT, &[v]) } else { v }
    }
    fn i_abs(&mut self, v: u32) -> u32 {
        let (zero, i) = (self.u(0), self.as_i(v));
        let (less, minus) = (self.bop(op::S_LESS, &[i, zero]), self.negate(v, true));
        self.select(self.t.u32, less, minus, v)
    }
    /// Deel van een woord, met of zonder teken.
    fn part(&mut self, v: u32, at: u32, len: u32, signed: bool) -> u32 {
        if len == 32 {
            return v;
        }
        let (at, len) = (self.u(at), self.u(len));
        if signed {
            let i = self.as_i(v);
            let r = self.b.op(op::BIT_FIELD_S_EXTRACT, self.t.i32, &[i, at, len]);
            self.as_u(r)
        } else {
            self.uop(op::BIT_FIELD_U_EXTRACT, &[v, at, len])
        }
    }

    // ---- Loop van de shader ----

    fn body(&mut self, blocks: &[flow::Block]) -> R<()> {
        let done = blocks.len() as u32;
        let zero = self.u(0);
        let next = self.b.local(self.t.u32, zero);
        let loops = flow::loops(blocks);
        let mut entries = vec![0u32; blocks.len()];
        for to in blocks.iter().flat_map(|b| [b.taken, b.next]).flatten() {
            entries[to] += 1;
        }
        // Open lussen: (eerste, laatste, kop, vervolg, eind)
        let mut open: Vec<(usize, usize, u32, u32, u32)> = Vec::new();
        let mut i = 0;
        while i < blocks.len() {
            if let Some((first, last)) = loops.iter().find(|l| l.0 == i) {
                let [head, inside, again, after] = [(); 4].map(|_| self.b.id());
                self.b.stmt(op::BRANCH, &[head]);
                self.b.label(head);
                self.b.stmt(op::LOOP_MERGE, &[after, again, 0]);
                self.b.stmt(op::BRANCH, &[inside]);
                self.b.label(inside);
                open.push((*first, *last, head, again, after));
            }
            self.known.clear();
            let sure = i == 0 && open.is_empty();
            let merge = self.b.id();
            if !sure {
                let now = self.uop(op::LOAD, &[next]);
                let me = self.u(i as u32);
                let here = self.bop(op::I_EQUAL, &[now, me]);
                let inside = self.b.id();
                self.b.stmt(op::SELECTION_MERGE, &[merge, 0]);
                self.b.stmt(op::BRANCH_CONDITIONAL, &[here, inside, merge]);
                self.b.label(inside);
            }
            loop {
                let block = &blocks[i];
                self.code(block)?;
                let follows = block.condition.is_none() && block.next == Some(i + 1) && entries[i + 1] == 1;
                let edge = loops.iter().any(|l| l.0 == i + 1) || open.iter().any(|l| l.1 == i);
                if !follows || edge {
                    break;
                }
                i += 1;
            }
            let block = &blocks[i];
            let target = |to: Option<usize>| to.map_or(done, |t| t as u32);
            let on = self.u(target(block.next));
            let to = match block.condition {
                None => on,
                Some(p) => {
                    let (c, taken) = (self.pred(p), self.u(target(block.taken)));
                    self.select(self.t.u32, c, taken, on)
                }
            };
            self.b.stmt(op::STORE, &[next, to]);
            if !sure {
                self.b.stmt(op::BRANCH, &[merge]);
                self.b.label(merge);
            }
            while let Some((first, last, head, again, after)) = open.last().copied().filter(|l| l.1 == i) {
                open.pop();
                self.b.stmt(op::BRANCH, &[again]);
                self.b.label(again);
                let now = self.uop(op::LOAD, &[next]);
                let (low, span) = (self.u(first as u32), self.u((last - first) as u32));
                let into = self.uop(op::I_SUB, &[now, low]);
                let more = self.bop(op::U_LESS_EQUAL, &[into, span]);
                self.b.stmt(op::BRANCH_CONDITIONAL, &[more, head, after]);
                self.b.label(after);
            }
            i += 1;
        }
        Ok(())
    }

    fn code(&mut self, block: &flow::Block) -> R<()> {
        self.block = block.code.clone();
        for at in 0..self.block.len() {
            self.at = at;
            let (pc, o) = self.block[at];
            let p = guard(o);
            if p == 15 {
                continue;
            }
            let result = if p == 7 {
                self.instruction(o)
            } else {
                let c = self.pred(p);
                let (inside, merge) = (self.b.id(), self.b.id());
                self.b.stmt(op::SELECTION_MERGE, &[merge, 0]);
                self.b.stmt(op::BRANCH_CONDITIONAL, &[c, inside, merge]);
                self.b.label(inside);
                let before = self.known.clone();
                let result = self.instruction(o);
                // Alleen wat al voor de voorwaarde bekend was en niet verandert, geldt hierna nog.
                self.known = before.into_iter().filter(|(r, v)| self.known.get(r) == Some(v)).collect();
                self.b.stmt(op::BRANCH, &[merge]);
                self.b.label(merge);
                result
            };
            // Doorgaan na een fout: dan staat in één keer in het verslag wat er allemaal ontbreekt.
            if let Err(e) = result {
                self.problems.entry((e, (o >> 48) as u32)).or_insert((o, pc));
            }
        }
        Ok(())
    }

    // ---- Instructies ----

    fn instruction(&mut self, o: u64) -> R<()> {
        let high = (o >> 48) as u32;
        let (group, form) = match high >> 8 {
            0x5C => (0x5C, Form::Reg),
            0x4C => (0x5C, Form::Const),
            0x38 | 0x39 => (0x5C, Form::Imm),
            0x5B => (0x5B, Form::Reg),
            0x4B => (0x5B, Form::Const),
            0x36 | 0x37 => (0x5B, Form::Imm),
            0x53 => (0x5B, Form::Swapped),
            0x58 => (0x58, Form::Reg),
            0x48 => (0x58, Form::Const),
            0x30 | 0x31 => (0x58, Form::Imm),
            0x59 => (0x59, Form::Reg),
            0x49 => (0x59, Form::Const),
            0x32 | 0x33 => (0x59, Form::Imm),
            0x51 if high & 0x80 != 0 => (0x59, Form::Swapped),
            0x51 => (0x51, Form::Swapped),
            0x4E | 0x4F => (0x51, Form::Const),
            0x5A => (0x5A, Form::Reg),
            0x4A => (0x5A, Form::Const),
            0x34 | 0x35 => (0x5A, Form::Imm),
            0x52 => (0x5A, Form::Swapped),
            g => (g, Form::Reg),
        };
        let sub = high & 0xF8;
        match (group, sub) {
            (0x5C, 0x00) => self.bfe(o, form),
            (0x5C, 0x08) => {
                let v = self.b_int(o, form)?;
                let v = self.invert(v, bit(o, 40));
                let v = self.uop(op::BIT_COUNT, &[v]);
                self.set(o, v);
                Ok(())
            }
            (0x5C, 0x10) => {
                let b = self.b_int(o, form)?;
                let a = self.reg(o >> 8);
                let sat = bit(o, 50);
                self.add(o, a, b, (bit(o, 49), bit(o, 48)), bit(o, 43), bit(o, 47), sat)
            }
            (0x5C, 0x18) => {
                let b = self.b_int(o, form)?;
                let (a, by) = (self.reg(o >> 8), self.u(bits(o, 39, 5)));
                let a = self.uop(op::SHIFT_LEFT_LOGICAL, &[a, by]);
                self.add(o, a, b, (bit(o, 49), bit(o, 48)), false, bit(o, 47), false)
            }
            (0x5C, 0x20) => {
                let (a, b, p) = (self.reg(o >> 8), self.b_int(o, form)?, self.pred(bits(o, 39, 4)));
                if bits(o, 43, 2) != 0 {
                    return Err("IMNMX van 64 bits".into());
                }
                let signed = bit(o, 48);
                let least = self.b.ext(self.t.u32, if signed { std450::S_MIN } else { std450::U_MIN }, &[a, b]);
                let most = self.b.ext(self.t.u32, if signed { std450::S_MAX } else { std450::U_MAX }, &[a, b]);
                let v = self.select(self.t.u32, p, least, most);
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x5C, 0x28 | 0x48) => self.shift(o, form, sub == 0x28),
            (0x5C, 0x30) => {
                let v = self.b_int(o, form)?;
                let v = self.invert(v, bit(o, 40));
                let v = if bit(o, 48) {
                    let i = self.as_i(v);
                    self.b.ext(self.t.u32, std450::FIND_S_MSB, &[i])
                } else {
                    self.b.ext(self.t.u32, std450::FIND_U_MSB, &[v])
                };
                let v = if bit(o, 41) {
                    let (none, last) = (self.u(u32::MAX), self.u(31));
                    let (missing, turned) = (self.bop(op::I_EQUAL, &[v, none]), self.uop(op::I_SUB, &[last, v]));
                    self.select(self.t.u32, missing, none, turned)
                } else {
                    v
                };
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x5C, 0x38) => {
                let (a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
                let v = self.multiply(a, b, bit(o, 41) || bit(o, 40), bit(o, 39));
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x5C, 0x40) => {
                let (a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
                let (a, b) = (self.invert(a, bit(o, 39)), self.invert(b, bit(o, 40)));
                let v = self.bitwise(bits(o, 41, 2), a, b);
                self.test_pred(bits(o, 44, 2), bits(o, 48, 3), v);
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x5C, 0x58) => {
                let (a, b) = (self.freg(o >> 8), self.b_float(o, form)?);
                let (a, b) = (self.f_mod(a, bit(o, 46), bit(o, 48)), self.f_mod(b, bit(o, 49), bit(o, 45)));
                let v = self.fop(op::F_ADD, &[a, b]);
                let v = self.saturate(v, bit(o, 50));
                self.fset(o, v);
                Ok(())
            }
            (0x5C, 0x60) => {
                let (a, b) = (self.freg(o >> 8), self.b_float(o, form)?);
                let (a, b) = (self.f_mod(a, bit(o, 46), bit(o, 48)), self.f_mod(b, bit(o, 49), bit(o, 45)));
                let p = self.pred(bits(o, 39, 4));
                let (least, most) = (self.fext(std450::N_MIN, &[a, b]), self.fext(std450::N_MAX, &[a, b]));
                let v = self.select(self.t.f32, p, least, most);
                self.fset(o, v);
                Ok(())
            }
            (0x5C, 0x68) => {
                let (a, b) = (self.freg(o >> 8), self.b_float(o, form)?);
                let b = self.f_mod(b, false, bit(o, 48));
                let scale = [1.0, 0.5, 0.25, 0.125, 8.0, 4.0, 2.0, 1.0][bits(o, 41, 3) as usize];
                let a = if scale != 1.0 {
                    let s = self.f(scale);
                    self.fop(op::F_MUL, &[a, s])
                } else {
                    a
                };
                self.fmul(o, a, b, bits(o, 44, 2), bit(o, 50))
            }
            // RRO: voorbewerking voor sinus en macht; onze versies hebben die niet nodig.
            (0x5C, 0x90) => {
                let b = self.b_float(o, form)?;
                let v = self.f_mod(b, bit(o, 49), bit(o, 45));
                self.fset(o, v);
                Ok(())
            }
            (0x5C, 0x98) => {
                let mut v = self.b_int(o, form)?;
                let lanes = bits(o, 39, 4);
                if lanes != 15 && self.stage == Stage::Fragment {
                    let old = self.reg(o);
                    let here = self.per_lane(std::array::from_fn(|i| lanes >> i & 1 != 0));
                    v = self.select(self.t.u32, here, v, old);
                }
                self.set(o, v);
                Ok(())
            }
            (0x5C, 0xA0) => {
                let (a, b, p) = (self.reg(o >> 8), self.b_int(o, form)?, self.pred(bits(o, 39, 4)));
                let v = self.select(self.t.u32, p, a, b);
                self.set(o, v);
                Ok(())
            }
            (0x5C, 0xA8) => self.f2f(o, form),
            (0x5C, 0xB0) => self.f2i(o, form),
            (0x5C, 0xB8) => self.i2f(o, form),
            (0x5C, 0xC0 | 0xC8) => self.iadd3(o, form),
            (0x5C, 0xE0) => self.i2i(o, form),
            (0x5C, 0xF8) => self.funnel(o, form, true),
            (0x5B, 0xF8) => self.funnel(o, form, false),
            (0x5B, 0x00..=0x38) | (0x51, _) => self.xmad(o, high >> 8),
            (0x5B, 0x40 | 0x48) => {
                let (a, b, c) = (self.reg(o >> 8), self.b_int(o, form)?, self.c_int(o, form)?);
                let zero = self.u(0);
                let p = self.compare(bits(o, 49, 3), c, zero, bit(o, 48));
                let v = self.select(self.t.u32, p, a, b);
                self.set(o, v);
                Ok(())
            }
            (0x5B, 0x50 | 0x58) => {
                let p = self.iset(o, form)?;
                self.truth_value(o, p, bit(o, 44));
                Ok(())
            }
            (0x5B, 0x60 | 0x68) => {
                let (a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
                let p = self.compare_wide(o, a, b);
                self.two_preds(o, p);
                Ok(())
            }
            (0x5B, 0xA0 | 0xA8) => {
                let (a, b, c) = (self.reg(o >> 8), self.b_int(o, form)?, self.c_int(o, form)?);
                let (c, zero) = (self.as_f(c), self.f(0.0));
                let p = self.f_compare(bits(o, 48, 4), c, zero);
                let v = self.select(self.t.u32, p, a, b);
                self.set(o, v);
                Ok(())
            }
            (0x5B, 0xB0 | 0xB8) => {
                let (a, b) = (self.freg(o >> 8), self.b_float(o, form)?);
                let (a, b) = (self.f_mod(a, bit(o, 7), bit(o, 43)), self.f_mod(b, bit(o, 44), bit(o, 6)));
                let p = self.f_compare(bits(o, 48, 4), a, b);
                self.two_preds(o, p);
                Ok(())
            }
            (0x5B, 0xD0) => self.lea(o, form),
            (0x5B, 0xD8) if form == Form::Reg => self.lea_high(o, form, bits(o, 28, 5), bit(o, 37), bit(o, 38)),
            (0x18..=0x1B, _) => self.lea_high(o, Form::Const, bits(o, 51, 5), bit(o, 56), bit(o, 57)),
            (0x5B, 0xE0) => {
                let (a, b, c) = (self.reg(o >> 8), self.reg(o >> 20), self.reg(o >> 39));
                let v = self.table(bits(o, 28, 8), a, b, c);
                self.test_pred(bits(o, 36, 2), bits(o, 48, 3), v);
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x02 | 0x03 | 0x3C..=0x3F, _) => {
                let (a, c) = (self.reg(o >> 8), self.reg(o >> 39));
                let b = self.b_int(o, if group < 4 { Form::Const } else { Form::Imm })?;
                let v = self.table(bits(o, 48, 8), a, b, c);
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x5B, 0xF0) => {
                let (a, b, c) = (self.reg(o >> 8), self.b_int(o, form)?, self.c_int(o, form)?);
                let (at, len) = (self.part(b, 0, 8, false), self.part(b, 8, 8, false));
                let (at, len) = self.field(at, len);
                let v = self.uop(op::BIT_FIELD_INSERT, &[c, a, at, len]);
                self.finish_int(o, v, bit(o, 47));
                Ok(())
            }
            (0x58, _) => {
                let (a, b) = (self.freg(o >> 8), self.b_float(o, form)?);
                let (a, b) = (self.f_mod(a, bit(o, 54), bit(o, 43)), self.f_mod(b, bit(o, 44), bit(o, 53)));
                let p = self.f_compare(bits(o, 48, 4), a, b);
                let q = self.pred(bits(o, 39, 4));
                let p = self.logic(bits(o, 45, 2), p, q);
                self.truth_value(o, p, bit(o, 52));
                Ok(())
            }
            (0x59, 0x80..) => {
                let (a, b, c) = (self.freg(o >> 8), self.b_float(o, form)?, self.c_int(o, form)?);
                let c = self.as_f(c);
                let (b, c) = (self.f_mod(b, false, bit(o, 48)), self.f_mod(c, false, bit(o, 49)));
                let v = self.fext(std450::FMA, &[a, b, c]);
                let v = self.saturate(v, bit(o, 50));
                self.fset(o, v);
                Ok(())
            }
            (0x5A, 0x00..=0x78) => {
                let (a, b, c) = (self.reg(o >> 8), self.b_int(o, form)?, self.c_int(o, form)?);
                let v = self.multiply(a, b, bit(o, 53) || bit(o, 48), bit(o, 54));
                self.add(o, v, c, (bit(o, 52), bit(o, 51)), bit(o, 49), bit(o, 47), false)
            }
            (0x01, 0x00..=0x08) => {
                let v = self.u((o >> 20) as u32);
                self.set(o, v);
                Ok(())
            }
            (0x04..=0x07, _) => {
                let (a, b) = (self.reg(o >> 8), self.u((o >> 20) as u32));
                let (a, b) = (self.invert(a, bit(o, 55)), self.invert(b, bit(o, 56)));
                let v = self.bitwise(bits(o, 53, 2), a, b);
                self.finish_int(o, v, bit(o, 52));
                Ok(())
            }
            (0x08..=0x0B, _) => {
                let (a, b) = (self.freg(o >> 8), self.b.constant(op::CONSTANT, self.t.f32, &[(o >> 20) as u32]));
                let (a, b) = (self.f_mod(a, bit(o, 54), bit(o, 56)), self.f_mod(b, bit(o, 57), bit(o, 53)));
                let v = self.fop(op::F_ADD, &[a, b]);
                self.fset(o, v);
                Ok(())
            }
            (0x0C..=0x0F, _) => {
                let (a, b, c) = (self.freg(o >> 8), self.b.constant(op::CONSTANT, self.t.f32, &[(o >> 20) as u32]), self.freg(o));
                let (b, c) = (self.f_mod(b, false, bit(o, 56)), self.f_mod(c, false, bit(o, 57)));
                let v = self.fext(std450::FMA, &[a, b, c]);
                let v = self.saturate(v, bit(o, 55));
                self.fset(o, v);
                Ok(())
            }
            (0x1C | 0x1D, _) => {
                let (a, b) = (self.reg(o >> 8), self.u((o >> 20) as u32));
                self.add(o, a, b, (bit(o, 56), false), bit(o, 53), bit(o, 52), bit(o, 54))
            }
            (0x14..=0x17, _) => {
                let (a, b, by) = (self.reg(o >> 8), self.u((o >> 20) as u32), self.u(bits(o, 53, 5)));
                let a = self.uop(op::SHIFT_LEFT_LOGICAL, &[a, by]);
                self.add(o, a, b, (false, false), false, bit(o, 52), false)
            }
            (0x1E, _) => {
                let (a, b) = (self.freg(o >> 8), self.b.constant(op::CONSTANT, self.t.f32, &[(o >> 20) as u32]));
                self.fmul(o, a, b, bits(o, 53, 2), bit(o, 55))
            }
            (0x1F, _) => {
                let (a, b) = (self.reg(o >> 8), self.u((o >> 20) as u32));
                let v = self.multiply(a, b, bit(o, 55) || bit(o, 54), bit(o, 53));
                self.finish_int(o, v, bit(o, 52));
                Ok(())
            }
            (0x50, 0x80) => self.mufu(o),
            (0x50, 0x88 | 0x90) => {
                let (a, b) = (self.pred(bits(o, 12, 4)), self.pred(bits(o, 29, 4)));
                let p = self.logic(bits(o, 24, 2), a, b);
                if sub == 0x90 {
                    self.two_preds(o, p);
                } else {
                    let q = self.pred(bits(o, 39, 4));
                    let p = self.logic(bits(o, 45, 2), p, q);
                    self.truth_value(o, p, bit(o, 44));
                }
                Ok(())
            }
            (0x50, 0xB0) => Ok(()),
            (0x50, 0x98 | 0xA0) => self.flags_to(o, sub == 0xA0),
            (0x5C, 0xE8) if form == Form::Imm => self.preds_to_reg(o),
            (0x5C, 0xF0) if form == Form::Imm => self.reg_to_preds(o),
            // MEMBAR en CCTL: volgorde en tussenopslag van geheugen; wij lezen alleen.
            (0xEF, 0x98) if self.stage == Stage::Compute => {
                let (scope, how) = (self.u(1), self.u(SEEN));
                self.b.stmt(op::MEMORY_BARRIER, &[scope, how]);
                Ok(())
            }
            (0xEF, 0x98 | 0x60 | 0x80) => Ok(()),
            (0xF0, 0xA8) if self.stage == Stage::Compute => {
                if bits(o, 32, 8) != 0x80 {
                    return Err("BAR van deze soort".into());
                }
                let (scope, how) = (self.u(2), self.u(SEEN));
                self.b.stmt(op::CONTROL_BARRIER, &[scope, scope, how]);
                Ok(())
            }
            (0xEF, 0x48) if self.stage == Stage::Compute => self.local(o, false, true),
            (0xEF, 0x58) if self.stage == Stage::Compute => self.local(o, true, true),
            (0xEC, _) if self.stage == Stage::Compute => self.atomic_shared(o),
            (0xED, _) if self.stage == Stage::Compute => self.atomic_global(o, bits(o, 52, 4), bits(o, 49, 3), o >> 20, Some(o)),
            (0xEB, 0xF8) if self.stage == Stage::Compute => self.atomic_global(o, bits(o, 23, 3), bits(o, 20, 3), o, None),
            (0xEE, 0xD8) if self.stage == Stage::Compute => self.stg(o),
            (0xEB, 0x00..=0x38) if self.stage == Stage::Compute => self.surface(o, sub & 0x20 != 0),
            (0xEF, 0x10 | 0xD8 | 0xF0) | (0x50, 0xF8) | (0xE0..=0xE2, _) if self.stage == Stage::Compute => Err("tekeninstructie in een rekenprogramma".into()),
            (0x50, 0xF8) => self.quad_add(o),
            (0xEF, 0x40) => self.local(o, false, false),
            (0xEF, 0x50) => self.local(o, true, false),
            (0xEF, 0x10) => self.quad_swap(o),
            (0x50, 0xC8) | (0xF0, 0xC8) => self.system(o),
            (0xEE, 0xD0) => self.ldg(o),
            (0xEF, 0x90) => self.ldc(o),
            (0xEF, 0xD8) => self.ald(o),
            (0xEF, 0xF0) => self.ast(o),
            (0xE0..=0xE2, _) if group == 0xE0 || sub == 0 && group == 0xE1 => self.ipa(o),
            (0xE3, 0x30) => {
                if self.stage != Stage::Fragment {
                    return Err("KIL buiten een pixelshader".into());
                }
                self.b.capability(5379);
                self.b.stmt(op::DEMOTE, &[]);
                Ok(())
            }
            // SAM en RAM: ook de hulppixels rekenen mee; dat doen ze bij ons altijd.
            (0xE3, 0x70 | 0x80) => Ok(()),
            (0xF0, 0xF0) => Ok(()),
            (0xC0..=0xC7, _) if sub & 0x38 == 0x38 => self.tex(o, false),
            (0xDE, 0xB8) => self.tex(o, true),
            (0xD0 | 0xD1 | 0xD8 | 0xD9, _) => self.texs(o),
            (0xD2 | 0xD3 | 0xDA | 0xDB, _) => self.tlds(o),
            (0xDC, 0x38) | (0xDD, 0x38) => self.tld(o, group == 0xDD),
            (0xC8..=0xCB, _) if sub & 0x38 == 0x38 => self.tld4(o, false),
            (0xDE, 0xF8) => self.tld4(o, true),
            (0xDF, 0x00..=0x38) => self.tld4s(o),
            (0xDE, 0x38) => self.txd(o, false),
            (0xDE, 0x78) => self.txd(o, true),
            (0xDF, 0x48 | 0x50) => self.txq(o, sub == 0x50),
            (0xDF, 0x58 | 0x60) => self.tmml(o, sub == 0x60),
            _ => Err("shader-instructie nog niet gebouwd".into()),
        }
    }

    /// LEA: een verschoven waarde bij een andere optellen.
    fn lea(&mut self, o: u64, form: Form) -> R<()> {
        if bits(o, 48, 3) != 7 || bit(o, 46) {
            return Err("LEA met predicaat of onthouden".into());
        }
        let (a, b, by) = (self.reg(o >> 8), self.b_int(o, form)?, self.u(bits(o, 39, 5)));
        let a = self.negate(a, bit(o, 45));
        let a = self.uop(op::SHIFT_LEFT_LOGICAL, &[a, by]);
        self.add(o, a, b, (false, false), false, bit(o, 47), false)
    }

    /// LEA.HI: de bovenste helft daarvan, met de hoge helft van de waarde apart.
    fn lea_high(&mut self, o: u64, form: Form, by: u32, neg: bool, extended: bool) -> R<()> {
        if bits(o, 48, 3) != 7 || extended {
            return Err("LEA.HI met predicaat of onthouden".into());
        }
        let (mut low, mut high, b) = (self.reg(o >> 8), self.reg(o >> 39), self.b_int(o, form)?);
        if neg {
            // Min over 64 bits: omkeren en er één bij; die loopt alleen door als de lage helft nul is.
            let (zero, one) = (self.u(0), self.u(1));
            let empty = self.bop(op::I_EQUAL, &[low, zero]);
            let carry = self.select(self.t.u32, empty, one, zero);
            let flipped = self.invert(high, true);
            (low, high) = (self.negate(low, true), self.uop(op::I_ADD, &[flipped, carry]));
        }
        if by > 0 {
            let (up, down) = (self.u(by), self.u(32 - by));
            let (x, y) = (self.uop(op::SHIFT_LEFT_LOGICAL, &[high, up]), self.uop(op::SHIFT_RIGHT_LOGICAL, &[low, down]));
            high = self.uop(op::BITWISE_OR, &[x, y]);
        }
        self.add(o, high, b, (false, false), false, bit(o, 47), false)
    }

    /// CSET en CSETP: een voorwaarde op de rekenvlaggen naar een register of predicaat.
    fn flags_to(&mut self, o: u64, to_pred: bool) -> R<()> {
        let (zero, negative) = (self.flag(0), self.flag(1));
        let not_zero = self.bop(op::LOGICAL_NOT, &[zero]);
        let positive = self.bop(op::LOGICAL_NOT, &[negative]);
        let test = match bits(o, 8, 5) {
            0 => self.truth(false),
            1 | 9 => self.bop(op::LOGICAL_AND, &[negative, not_zero]),
            2 | 10 => zero,
            3 | 11 => self.bop(op::LOGICAL_OR, &[negative, zero]),
            4 | 12 => self.bop(op::LOGICAL_AND, &[positive, not_zero]),
            5 | 13 => not_zero,
            6 | 14 => self.bop(op::LOGICAL_OR, &[positive, zero]),
            15 => self.truth(true),
            _ => return Err("CSET met deze voorwaarde".into()),
        };
        let (with, how) = (self.pred(bits(o, 39, 4)), bits(o, 45, 2));
        let v = self.logic(how, test, with);
        if to_pred {
            let not = self.bop(op::LOGICAL_NOT, &[test]);
            let other = self.logic(how, not, with);
            self.set_pred(bits(o, 3, 3), v);
            self.set_pred(bits(o, 0, 3), other);
            return Ok(());
        }
        let (yes, no) = (self.u(if bit(o, 44) { 1f32.to_bits() } else { u32::MAX }), self.u(0));
        let v = self.select(self.t.u32, v, yes, no);
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    /// P2R: predicaten als bits in één byte van een register.
    fn preds_to_reg(&mut self, o: u64) -> R<()> {
        if bit(o, 40) {
            return Err("P2R van de rekenvlaggen".into());
        }
        let (mask, first) = (bits(o, 20, 7), bits(o, 41, 2) * 8);
        let (mut all, zero) = (self.u(0), self.u(0));
        for i in (0..7).filter(|i| mask >> i & 1 != 0) {
            let (p, one) = (self.pred(i), self.u(1 << i));
            let v = self.select(self.t.u32, p, one, zero);
            all = self.uop(op::BITWISE_OR, &[all, v]);
        }
        let (old, at, len) = (self.reg(o >> 8), self.u(first), self.u(8));
        let v = self.uop(op::BIT_FIELD_INSERT, &[old, all, at, len]);
        self.set(o, v);
        Ok(())
    }

    /// R2P: het omgekeerde.
    fn reg_to_preds(&mut self, o: u64) -> R<()> {
        if bit(o, 40) {
            return Err("R2P naar de rekenvlaggen".into());
        }
        let (mask, first) = (bits(o, 20, 7), bits(o, 41, 2) * 8);
        let (v, zero) = (self.reg(o >> 8), self.u(0));
        for i in (0..7).filter(|i| mask >> i & 1 != 0) {
            let one = self.u(1 << (first + i));
            let one = self.uop(op::BITWISE_AND, &[v, one]);
            let p = self.bop(op::I_NOT_EQUAL, &[one, zero]);
            self.set_pred(i, p);
        }
        Ok(())
    }

    fn finish_int(&mut self, o: u64, v: u32, cc: bool) {
        self.set(o, v);
        if cc {
            self.set_sign_flags(v);
        }
    }

    /// Optellen met tekens, onthouden en afkappen. Min is "omkeren plus één", ook voor het onthouden.
    #[allow(clippy::too_many_arguments)]
    fn add(&mut self, o: u64, a: u32, b: u32, neg: (bool, bool), extended: bool, cc: bool, sat: bool) -> R<()> {
        let one = self.u(1);
        if !extended && !cc && !sat {
            let v = match neg {
                (true, true) => {
                    let v = self.uop(op::I_ADD, &[a, b]);
                    self.uop(op::I_ADD, &[v, one])
                }
                (true, false) => self.uop(op::I_SUB, &[b, a]),
                (false, true) => self.uop(op::I_SUB, &[a, b]),
                _ => self.uop(op::I_ADD, &[a, b]),
            };
            self.set(o, v);
            return Ok(());
        }
        // Beide tekens samen betekent hier "plus één" (PO).
        let (flip, more) = (neg.0 != neg.1, neg.0 || neg.1);
        let a = self.invert(a, flip && neg.0);
        let b = self.invert(b, flip && neg.1);
        let zero = self.u(0);
        let carry = if extended {
            let c = self.flag(3);
            self.select(self.t.u32, c, one, zero)
        } else {
            self.u(u32::from(more))
        };
        let sum = self.uop(op::I_ADD, &[a, b]);
        let v = self.uop(op::I_ADD, &[sum, carry]);
        let (c1, c2) = (self.bop(op::U_LESS, &[sum, a]), self.bop(op::U_LESS, &[v, sum]));
        let out = self.bop(op::LOGICAL_OR, &[c1, c2]);
        // Overloop: beide delen hebben hetzelfde teken en de uitkomst niet.
        let (x, y) = (self.uop(op::BITWISE_XOR, &[a, v]), self.uop(op::BITWISE_XOR, &[b, v]));
        let both = self.uop(op::BITWISE_AND, &[x, y]);
        let both = self.as_i(both);
        let over = self.bop(op::S_LESS, &[both, zero]);
        let v = if sat {
            let i = self.as_i(a);
            let low = self.bop(op::S_LESS, &[i, zero]);
            let (least, most) = (self.u(0x8000_0000), self.u(0x7FFF_FFFF));
            let limit = self.select(self.t.u32, low, least, most);
            self.select(self.t.u32, over, limit, v)
        } else {
            v
        };
        self.finish_int(o, v, cc);
        if cc {
            self.b.stmt(op::STORE, &[self.flags[2], over]);
            self.b.stmt(op::STORE, &[self.flags[3], out]);
        }
        Ok(())
    }

    fn multiply(&mut self, a: u32, b: u32, signed: bool, high: bool) -> u32 {
        if !high {
            return self.uop(op::I_MUL, &[a, b]);
        }
        let pair = self.b.ty(op::TYPE_STRUCT, &[self.t.u32, self.t.u32]);
        let v = self.b.op(if signed { op::S_MUL_EXTENDED } else { op::U_MUL_EXTENDED }, pair, &[a, b]);
        self.uop(op::COMPOSITE_EXTRACT, &[v, 1])
    }

    fn fmul(&mut self, o: u64, a: u32, b: u32, zero_rule: u32, sat: bool) -> R<()> {
        let mut v = self.fop(op::F_MUL, &[a, b]);
        if zero_rule == 2 {
            // Nul keer iets is altijd nul, ook bij oneindig.
            let zero = self.f(0.0);
            let (x, y) = (self.bop(op::F_ORD_EQUAL, &[a, zero]), self.bop(op::F_ORD_EQUAL, &[b, zero]));
            let any = self.bop(op::LOGICAL_OR, &[x, y]);
            v = self.select(self.t.f32, any, zero, v);
        }
        let v = self.saturate(v, sat);
        self.fset(o, v);
        Ok(())
    }

    fn bitwise(&mut self, how: u32, a: u32, b: u32) -> u32 {
        match how {
            0 => self.uop(op::BITWISE_AND, &[a, b]),
            1 => self.uop(op::BITWISE_OR, &[a, b]),
            2 => self.uop(op::BITWISE_XOR, &[a, b]),
            _ => b,
        }
    }

    /// Bitbewerking met drie waarden volgens een waarheidstabel.
    fn table(&mut self, table: u32, a: u32, b: u32, c: u32) -> u32 {
        let mut out = self.u(0);
        for i in (0..8).filter(|i| table >> i & 1 != 0) {
            let (x, y, z) = (self.invert(a, i & 4 == 0), self.invert(b, i & 2 == 0), self.invert(c, i & 1 == 0));
            let v = self.uop(op::BITWISE_AND, &[x, y]);
            let v = self.uop(op::BITWISE_AND, &[v, z]);
            out = self.uop(op::BITWISE_OR, &[out, v]);
        }
        out
    }

    fn test_pred(&mut self, how: u32, to: u32, v: u32) {
        let zero = self.u(0);
        let p = match how {
            0 => self.truth(false),
            1 => self.truth(true),
            2 => self.bop(op::I_EQUAL, &[v, zero]),
            _ => self.bop(op::I_NOT_EQUAL, &[v, zero]),
        };
        self.set_pred(to, p);
    }

    /// Houdt een bitveld binnen het woord; daarbuiten is het gedrag in Vulkan onbepaald.
    fn field(&mut self, at: u32, len: u32) -> (u32, u32) {
        let most = self.u(32);
        let at = self.b.ext(self.t.u32, std450::U_MIN, &[at, most]);
        let left = self.uop(op::I_SUB, &[most, at]);
        (at, self.b.ext(self.t.u32, std450::U_MIN, &[len, left]))
    }

    fn bfe(&mut self, o: u64, form: Form) -> R<()> {
        let (mut a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
        if bit(o, 40) {
            a = self.uop(op::BIT_REVERSE, &[a]);
        }
        let (at, len) = (self.part(b, 0, 8, false), self.part(b, 8, 8, false));
        let (at, len) = self.field(at, len);
        let v = if bit(o, 48) {
            let i = self.as_i(a);
            let v = self.b.op(op::BIT_FIELD_S_EXTRACT, self.t.i32, &[i, at, len]);
            self.as_u(v)
        } else {
            self.uop(op::BIT_FIELD_U_EXTRACT, &[a, at, len])
        };
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    fn shift(&mut self, o: u64, form: Form, right: bool) -> R<()> {
        let (mut a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
        if right && bit(o, 40) {
            a = self.uop(op::BIT_REVERSE, &[a]);
        }
        if bit(o, if right { 44 } else { 43 }) {
            return Err("schuiven met onthouden".into());
        }
        let signed = right && bit(o, 48);
        let (wrap, zero) = (bit(o, 39), self.u(0));
        let last = self.u(31);
        let by = if wrap {
            self.uop(op::BITWISE_AND, &[b, last])
        } else if signed {
            self.b.ext(self.t.u32, std450::U_MIN, &[b, last])
        } else {
            b
        };
        let safe = self.uop(op::BITWISE_AND, &[by, last]);
        let v = self.uop(if !right { op::SHIFT_LEFT_LOGICAL } else if signed { op::SHIFT_RIGHT_ARITHMETIC } else { op::SHIFT_RIGHT_LOGICAL }, &[a, safe]);
        let v = if wrap || signed {
            v
        } else {
            let fits = self.bop(op::U_LESS_EQUAL, &[by, last]);
            self.select(self.t.u32, fits, v, zero)
        };
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    /// SHF: schuift twee woorden als één geheel en geeft er een van terug.
    fn funnel(&mut self, o: u64, form: Form, right: bool) -> R<()> {
        let b = self.b_int(o, if form == Form::Imm { Form::Imm } else { Form::Reg })?;
        let (low, high) = (self.reg(o >> 8), self.reg(o >> 39));
        let (signed, top) = (bits(o, 37, 2) == 3, bit(o, 48));
        if bits(o, 37, 2) < 2 && bits(o, 37, 2) != 0 {
            return Err("SHF met deze soort".into());
        }
        if top {
            return Err("SHF van het hoge woord".into());
        }
        let (last, all, zero) = (self.u(31), self.u(32), self.u(0));
        let by = if bit(o, 50) { self.uop(op::BITWISE_AND, &[b, last]) } else { self.b.ext(self.t.u32, std450::U_MIN, &[b, all]) };
        let safe = self.uop(op::BITWISE_AND, &[by, last]);
        let rest = self.uop(op::I_SUB, &[all, by]);
        let rest_safe = self.uop(op::BITWISE_AND, &[rest, last]);
        let (none, whole) = (self.bop(op::I_EQUAL, &[by, zero]), self.bop(op::I_EQUAL, &[by, all]));
        let (first, second, one, other) =
            if right { (low, high, op::SHIFT_RIGHT_LOGICAL, op::SHIFT_LEFT_LOGICAL) } else { (high, low, op::SHIFT_LEFT_LOGICAL, op::SHIFT_RIGHT_LOGICAL) };
        let _ = signed; // maakt alleen uit voor het hoge woord
        let (x, y) = (self.uop(one, &[first, safe]), self.uop(other, &[second, rest_safe]));
        let v = self.uop(op::BITWISE_OR, &[x, y]);
        let v = self.select(self.t.u32, whole, second, v);
        let v = self.select(self.t.u32, none, first, v);
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    fn iadd3(&mut self, o: u64, form: Form) -> R<()> {
        let (mut a, mut b, mut c) = (self.reg(o >> 8), self.b_int(o, form)?, self.reg(o >> 39));
        if bit(o, 47) || bit(o, 48) {
            return Err("IADD3 met onthouden".into());
        }
        let mut shift = 0;
        if form == Form::Reg {
            let half = |t: &mut Self, v, how| match how {
                1 => t.part(v, 0, 16, false),
                2 => t.part(v, 16, 16, false),
                _ => v,
            };
            a = half(self, a, bits(o, 35, 2));
            b = half(self, b, bits(o, 33, 2));
            c = half(self, c, bits(o, 31, 2));
            shift = bits(o, 37, 2);
        }
        let (a, b, c) = (self.negate(a, bit(o, 51)), self.negate(b, bit(o, 50)), self.negate(c, bit(o, 49)));
        let mut v = self.uop(op::I_ADD, &[a, b]);
        let by = self.u(16);
        match shift {
            1 => v = self.uop(op::SHIFT_RIGHT_LOGICAL, &[v, by]),
            2 => v = self.uop(op::SHIFT_LEFT_LOGICAL, &[v, by]),
            _ => {}
        }
        let v = self.uop(op::I_ADD, &[v, c]);
        self.set(o, v);
        Ok(())
    }

    fn xmad(&mut self, o: u64, high: u32) -> R<()> {
        let a = self.reg(o >> 8);
        let (b, c, b_half, shift, merge, carry, mode) = match high {
            0x5B => (self.reg(o >> 20), self.reg(o >> 39), bit(o, 35), bit(o, 36), bit(o, 37), bit(o, 38), bits(o, 50, 3)),
            0x36 | 0x37 => (self.u(bits(o, 20, 16)), self.reg(o >> 39), false, bit(o, 36), bit(o, 37), bit(o, 38), bits(o, 50, 3)),
            0x51 => (self.reg(o >> 39), self.const_operand(o)?, bit(o, 52), false, false, bit(o, 54), bits(o, 50, 2)),
            _ => (self.const_operand(o)?, self.reg(o >> 39), bit(o, 52), bit(o, 55), bit(o, 56), bit(o, 54), bits(o, 50, 2)),
        };
        if carry || bit(o, 47) {
            return Err("XMAD met onthouden".into());
        }
        let (sa, sb) = (bit(o, 48), bit(o, 49));
        let x = self.part(a, if bit(o, 53) { 16 } else { 0 }, 16, sa);
        let y = self.part(b, if b_half { 16 } else { 0 }, 16, sb);
        let mut v = self.uop(op::I_MUL, &[x, y]);
        let sixteen = self.u(16);
        if shift {
            v = self.uop(op::SHIFT_LEFT_LOGICAL, &[v, sixteen]);
        }
        let c = match mode {
            0 => c,
            1 => self.part(c, 0, 16, false),
            2 => self.part(c, 16, 16, false),
            3 => {
                let mut c = c;
                for (v, signed) in [(x, sa), (y, sb)] {
                    if signed {
                        let (sign, top) = (self.u(0x8000), self.u(0x1_0000));
                        let (s, zero) = (self.uop(op::BITWISE_AND, &[v, sign]), self.u(0));
                        let n = self.bop(op::I_NOT_EQUAL, &[s, zero]);
                        let by = self.select(self.t.u32, n, top, zero);
                        c = self.uop(op::I_SUB, &[c, by]);
                    }
                }
                c
            }
            4 => {
                let b = self.uop(op::SHIFT_LEFT_LOGICAL, &[b, sixteen]);
                self.uop(op::I_ADD, &[c, b])
            }
            _ => return Err("XMAD met deze derde waarde".into()),
        };
        let mut v = self.uop(op::I_ADD, &[v, c]);
        if merge {
            let (at, len) = (self.u(16), self.u(16));
            v = self.uop(op::BIT_FIELD_INSERT, &[v, b, at, len]);
        }
        self.set(o, v);
        Ok(())
    }

    fn compare(&mut self, how: u32, a: u32, b: u32, signed: bool) -> u32 {
        let (s, x, y) = (usize::from(signed), a, b);
        match how {
            0 => self.truth(false),
            1 => self.bop([op::U_LESS, op::S_LESS][s], &[x, y]),
            2 => self.bop(op::I_EQUAL, &[x, y]),
            3 => self.bop([op::U_LESS_EQUAL, op::S_LESS_EQUAL][s], &[x, y]),
            4 => self.bop([op::U_GREATER, op::S_GREATER][s], &[x, y]),
            5 => self.bop(op::I_NOT_EQUAL, &[x, y]),
            6 => self.bop([op::U_GREATER_EQUAL, op::S_GREATER_EQUAL][s], &[x, y]),
            _ => self.truth(true),
        }
    }

    /// Vergelijken, ook van het hoge deel van 64 bits: dan telt de vorige vergelijking mee.
    fn compare_wide(&mut self, o: u64, a: u32, b: u32) -> u32 {
        let (how, signed) = (bits(o, 49, 3), bit(o, 48));
        if !bit(o, 43) {
            return self.compare(how, a, b, signed);
        }
        // De vlaggen komen van "laag min laag": nul, en onthouden = niet kleiner.
        let (zero, above) = (self.flag(0), self.flag(3));
        let same = self.bop(op::I_EQUAL, &[a, b]);
        match how {
            0 | 7 => self.truth(how == 7),
            2 => self.bop(op::LOGICAL_AND, &[same, zero]),
            5 => {
                let p = self.bop(op::LOGICAL_AND, &[same, zero]);
                self.bop(op::LOGICAL_NOT, &[p])
            }
            _ => {
                let strict = self.compare(if how < 4 { 1 } else { 4 }, a, b, signed);
                let low = match how {
                    1 => self.bop(op::LOGICAL_NOT, &[above]),
                    6 => above,
                    3 => {
                        let less = self.bop(op::LOGICAL_NOT, &[above]);
                        self.bop(op::LOGICAL_OR, &[less, zero])
                    }
                    _ => {
                        let other = self.bop(op::LOGICAL_NOT, &[zero]);
                        self.bop(op::LOGICAL_AND, &[above, other])
                    }
                };
                let tie = self.bop(op::LOGICAL_AND, &[same, low]);
                self.bop(op::LOGICAL_OR, &[strict, tie])
            }
        }
    }

    fn iset(&mut self, o: u64, form: Form) -> R<u32> {
        let (a, b) = (self.reg(o >> 8), self.b_int(o, form)?);
        let p = self.compare_wide(o, a, b);
        let q = self.pred(bits(o, 39, 4));
        Ok(self.logic(bits(o, 45, 2), p, q))
    }

    fn f_compare(&mut self, how: u32, a: u32, b: u32) -> u32 {
        // Vanaf 8 telt "geen getal" als waar.
        let ordered = match how & 7 {
            0 if how == 0 => return self.truth(false),
            7 if how == 15 => return self.truth(true),
            1 => op::F_ORD_LESS,
            2 => op::F_ORD_EQUAL,
            3 => op::F_ORD_LESS_EQUAL,
            4 => op::F_ORD_GREATER,
            5 => op::F_ORD_NOT_EQUAL,
            6 => op::F_ORD_GREATER_EQUAL,
            _ => {
                let (x, y) = (self.bop(op::IS_NAN, &[a]), self.bop(op::IS_NAN, &[b]));
                let any = self.bop(op::LOGICAL_OR, &[x, y]);
                return if how == 8 { any } else { self.bop(op::LOGICAL_NOT, &[any]) };
            }
        };
        self.bop(ordered + u16::from(how >= 8), &[a, b])
    }

    /// Waar of onwaar in een register: 1,0 als kommagetal of allemaal enen.
    fn truth_value(&mut self, o: u64, p: u32, float: bool) {
        let (yes, no) = (self.u(if float { 1f32.to_bits() } else { u32::MAX }), self.u(0));
        let v = self.select(self.t.u32, p, yes, no);
        self.finish_int(o, v, bit(o, 47));
    }

    /// Zet een predicaat en zijn tegendeel, beide gecombineerd met een derde.
    fn two_preds(&mut self, o: u64, p: u32) {
        let how = bits(o, 45, 2);
        let q = self.pred(bits(o, 39, 4));
        let first = self.logic(how, p, q);
        let not = self.bop(op::LOGICAL_NOT, &[p]);
        let second = self.logic(how, not, q);
        self.set_pred(bits(o, 3, 3), first);
        self.set_pred(bits(o, 0, 3), second);
    }

    fn mufu(&mut self, o: u64) -> R<()> {
        let a = self.freg(o >> 8);
        let a = self.f_mod(a, bit(o, 46), bit(o, 48));
        let v = match bits(o, 20, 4) {
            0 => self.fext(std450::COS, &[a]),
            1 => self.fext(std450::SIN, &[a]),
            2 => self.fext(std450::EXP2, &[a]),
            3 => self.fext(std450::LOG2, &[a]),
            4 => {
                let one = self.f(1.0);
                self.fop(op::F_DIV, &[one, a])
            }
            5 => self.fext(std450::INVERSE_SQRT, &[a]),
            8 => self.fext(std450::SQRT, &[a]),
            _ => return Err("MUFU van 64 bits".into()),
        };
        let v = self.saturate(v, bit(o, 50));
        self.fset(o, v);
        Ok(())
    }

    fn half(&mut self, v: u32, upper: bool) -> u32 {
        let pair = self.vec(self.t.f32, 2);
        let v = self.b.ext(pair, std450::UNPACK_HALF, &[v]);
        self.b.op(op::COMPOSITE_EXTRACT, self.t.f32, &[v, u32::from(upper)])
    }
    fn pack(&mut self, a: u32, b: u32) -> u32 {
        let pair = self.vec(self.t.f32, 2);
        let v = self.b.op(op::COMPOSITE_CONSTRUCT, pair, &[a, b]);
        self.b.ext(self.t.u32, std450::PACK_HALF, &[v])
    }
    /// Bron van een omzetting: 16 of 32 bits.
    fn f_source(&mut self, o: u64, form: Form) -> R<u32> {
        let v = match bits(o, 10, 2) {
            2 => self.b_float(o, form)?,
            1 => {
                let v = self.b_int(o, form)?;
                self.half(v, bit(o, 41))
            }
            _ => return Err("omzetting van 64 bits".into()),
        };
        Ok(self.f_mod(v, bit(o, 49), bit(o, 45)))
    }
    fn round(&mut self, v: u32, how: u32) -> u32 {
        self.fext([std450::ROUND_EVEN, std450::FLOOR, std450::CEIL, std450::TRUNC][how as usize & 3], &[v])
    }

    fn f2f(&mut self, o: u64, form: Form) -> R<()> {
        let mut v = self.f_source(o, form)?;
        if bit(o, 42) {
            v = self.round(v, bits(o, 39, 2));
        }
        let v = self.saturate(v, bit(o, 50));
        match bits(o, 8, 2) {
            2 => self.fset(o, v),
            1 => {
                let zero = self.f(0.0);
                let v = self.pack(v, zero);
                self.set(o, v);
            }
            _ => return Err("F2F naar 64 bits".into()),
        }
        Ok(())
    }

    fn f2i(&mut self, o: u64, form: Form) -> R<()> {
        let v = self.f_source(o, form)?;
        let v = self.round(v, bits(o, 39, 2));
        let (size, signed) = (bits(o, 8, 2), bit(o, 12));
        // De grootste kommagetallen die er nog in passen; "geen getal" wordt nul.
        let (low, high) = match (size, signed) {
            (2, true) => (-2147483648.0, 2147483520.0),
            (2, false) => (0.0, 4294967040.0),
            (1, true) => (-32768.0, 32767.0),
            (1, false) => (0.0, 65535.0),
            (0, true) => (-128.0, 127.0),
            (0, false) => (0.0, 255.0),
            _ => return Err("F2I naar 64 bits".into()),
        };
        let (bad, zero, top) = (self.bop(op::IS_NAN, &[v]), self.f(0.0), self.f(high));
        // Boven de grens hoort het grootste gehele getal eruit te komen.
        let above = self.bop(op::F_ORD_GREATER, &[v, top]);
        let v = self.select(self.t.f32, bad, zero, v);
        let low = self.f(low);
        let v = self.fext(std450::N_CLAMP, &[v, low, top]);
        let v = if signed {
            let v = self.b.op(op::F_TO_S, self.t.i32, &[v]);
            self.as_u(v)
        } else {
            self.uop(op::F_TO_U, &[v])
        };
        let v = if size == 2 {
            let most = self.u(if signed { 0x7FFF_FFFF } else { u32::MAX });
            self.select(self.t.u32, above, most, v)
        } else {
            self.part(v, 0, 8 << size, false)
        };
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    fn int_source(&mut self, o: u64, form: Form) -> R<u32> {
        let v = self.b_int(o, form)?;
        let (size, signed) = (bits(o, 10, 2), bit(o, 13));
        let mut v = match size {
            0 | 1 => self.part(v, bits(o, 41, 2) * 8, 8 << size, signed),
            2 => v,
            _ => return Err("omzetting van 64 bits".into()),
        };
        if bit(o, 49) {
            v = self.i_abs(v);
        }
        Ok(self.negate(v, bit(o, 45)))
    }

    fn i2f(&mut self, o: u64, form: Form) -> R<()> {
        let v = self.int_source(o, form)?;
        let v = if bit(o, 13) {
            let i = self.as_i(v);
            self.b.op(op::S_TO_F, self.t.f32, &[i])
        } else {
            self.b.op(op::U_TO_F, self.t.f32, &[v])
        };
        match bits(o, 8, 2) {
            2 => self.fset(o, v),
            1 => {
                let zero = self.f(0.0);
                let v = self.pack(v, zero);
                self.set(o, v);
            }
            _ => return Err("I2F naar 64 bits".into()),
        }
        Ok(())
    }

    fn i2i(&mut self, o: u64, form: Form) -> R<()> {
        let mut v = self.int_source(o, form)?;
        let (size, signed, from_signed) = (bits(o, 8, 2), bit(o, 12), bit(o, 13));
        if size == 3 {
            return Err("I2I naar 64 bits".into());
        }
        let len = 8u32 << size;
        if bit(o, 50) {
            let (low, high) = if signed { ((1u32 << (len - 1)).wrapping_neg(), (1u32 << (len - 1)) - 1) } else { (0, u32::MAX >> (32 - len)) };
            let (low, high) = (self.u(low), self.u(high));
            if from_signed {
                v = self.b.ext(self.t.u32, std450::S_MAX, &[v, low]);
            }
            let compare_signed = from_signed && (signed || len < 32);
            v = self.b.ext(self.t.u32, if compare_signed { std450::S_MIN } else { std450::U_MIN }, &[v, high]);
        } else {
            v = self.part(v, 0, len, signed);
        }
        self.finish_int(o, v, bit(o, 47));
        Ok(())
    }

    /// LDL en STL: eigen geheugen van de shader, vooral voor lijsten met een berekend nummer.
    fn local(&mut self, o: u64, store: bool, shared: bool) -> R<()> {
        let size = if shared { self.header[3] } else { (self.header[1] & 0xFF_FFFF) + (self.header[2] & 0xFF_FFFF) };
        let count = (size / 4).clamp(4, 0x4000);
        let array = self.u(count);
        let array = self.b.ty(op::TYPE_ARRAY, &[self.t.u32, array]);
        let (memory, class) = if shared {
            (self.shared_memory(array), storage::WORKGROUP)
        } else {
            (self.memory, storage::FUNCTION)
        };
        let memory = if memory == 0 {
            let empty = self.b.constant(op::CONSTANT_NULL, array, &[]);
            self.memory = self.b.local(array, empty);
            self.memory
        } else {
            memory
        };
        let offset = (bits(o, 20, 24) << 8) as i32 >> 8;
        let (base, offset) = (self.reg(o >> 8), self.u(offset as u32));
        let at = self.uop(op::I_ADD, &[base, offset]);
        let (two, last) = (self.u(2), self.u(count - 1));
        let first = self.uop(op::SHIFT_RIGHT_LOGICAL, &[at, two]);
        let kind = bits(o, 48, 3);
        let pointer = self.b.pointer(class, self.t.u32);
        let words = match kind {
            0..=4 => 1,
            5 => 2,
            6 => 4,
            _ => return Err("lokaal geheugen van deze breedte".into()),
        };
        for i in 0..words {
            let n = self.u(i);
            let n = self.uop(op::I_ADD, &[first, n]);
            let n = self.b.ext(self.t.u32, std450::U_MIN, &[n, last]);
            let p = self.b.op(op::ACCESS_CHAIN, pointer, &[memory, n]);
            // Bytes en halve woorden: welk stuk van het woord.
            let piece = (kind < 4).then(|| {
                let (three, mask) = (self.u(3), self.u(if kind < 2 { 3 } else { 2 }));
                let v = self.uop(op::BITWISE_AND, &[at, mask]);
                (self.uop(op::SHIFT_LEFT_LOGICAL, &[v, three]), self.u(if kind < 2 { 8 } else { 16 }))
            });
            if store {
                let mut v = self.reg_at(o, i);
                if let Some((at, len)) = piece {
                    let old = self.uop(op::LOAD, &[p]);
                    v = self.uop(op::BIT_FIELD_INSERT, &[old, v, at, len]);
                }
                self.b.stmt(op::STORE, &[p, v]);
            } else {
                let mut v = self.uop(op::LOAD, &[p]);
                if let Some((at, len)) = piece {
                    v = if kind & 1 != 0 {
                        let i = self.as_i(v);
                        let i = self.b.op(op::BIT_FIELD_S_EXTRACT, self.t.i32, &[i, at, len]);
                        self.as_u(i)
                    } else {
                        self.uop(op::BIT_FIELD_U_EXTRACT, &[v, at, len])
                    };
                }
                if o & 255 != 255 {
                    self.set((o & 255) + u64::from(i), v);
                }
            }
        }
        Ok(())
    }
    fn reg_at(&mut self, o: u64, i: u32) -> u32 {
        if o & 255 == 255 { self.u(0) } else { self.reg((o & 255) + u64::from(i)) }
    }

    /// Waar of onwaar naar de plek in het blokje van twee bij twee: linksboven, rechtsboven, linksonder, rechtsonder.
    fn per_lane(&mut self, on: [bool; 4]) -> u32 {
        let one = self.u(1);
        let odd: [u32; 2] = std::array::from_fn(|i| {
            let v = self.frag_coord(i as u32);
            let v = self.uop(op::F_TO_U, &[v]);
            let v = self.uop(op::BITWISE_AND, &[v, one]);
            self.bop(op::I_EQUAL, &[v, one])
        });
        let on = on.map(|v| self.truth(v));
        let (top, low) = (self.select(self.t.bool, odd[0], on[1], on[0]), self.select(self.t.bool, odd[0], on[3], on[2]));
        self.select(self.t.bool, odd[1], low, top)
    }

    /// SHFL: de waarde van een andere pixel in hetzelfde blokje van twee bij twee. Zo rekent de chip
    /// uit hoe snel iets over het beeld verandert.
    fn quad_swap(&mut self, o: u64) -> R<()> {
        let way = bits(o, 30, 2);
        let by = if bit(o, 28) { bits(o, 20, 5) } else { self.fixed(o >> 20).unwrap_or(4) };
        let allowed = by < 4 && (way == 0 || way == 3 && by > 0);
        if self.stage != Stage::Fragment || !bit(o, 29) || bits(o, 34, 13) != 0x1C03 || !allowed {
            return Err("SHFL met deze keuze".into());
        }
        self.b.capability(61);
        self.b.capability(68);
        let (v, scope) = (self.reg(o >> 8), self.u(3));
        // Vast nummer binnen het blokje, of de buur ernaast, eronder of schuin.
        let (code, n) = if way == 0 { (365, by) } else { (366, by - 1) };
        let n = self.u(n);
        let v = self.uop(code, &[scope, v, n]);
        self.set(o, v);
        Ok(())
    }

    /// FSWZADD: optellen of aftrekken, verschillend per pixel in het blokje van twee bij twee.
    fn quad_add(&mut self, o: u64) -> R<()> {
        if self.stage != Stage::Fragment {
            return Err("FSWZADD buiten een pixelshader".into());
        }
        let (a, b) = (self.freg(o >> 8), self.freg(o >> 20));
        // Per pixel: 0 is a + b, 1 is b - a, 2 is a - b en 3 is alleen b.
        let how: [u32; 4] = std::array::from_fn(|lane| bits(o, 34 - lane as u32 * 2, 2));
        let (one, minus, zero) = (self.f(1.0), self.f(-1.0), self.f(0.0));
        let part = |t: &mut Self, v: u32, less: u32| {
            let less = t.per_lane(how.map(|h| h == less));
            let sign = t.select(t.t.f32, less, minus, one);
            t.fop(op::F_MUL, &[v, sign])
        };
        let (a, b) = (part(self, a, 1), part(self, b, 2));
        let only = self.per_lane(how.map(|h| h == 3));
        let a = self.select(self.t.f32, only, zero, a);
        let v = self.fop(op::F_ADD, &[a, b]);
        self.fset(o, v);
        Ok(())
    }

    fn system(&mut self, o: u64) -> R<()> {
        let n = bits(o, 20, 8);
        if self.stage == Stage::Compute {
            let three = self.vec(self.t.u32, 3);
            let mut axis = |which: u32, i: u32| {
                let v = self.builtin(storage::INPUT, three, which);
                let p = self.component(storage::INPUT, self.t.u32, v, i);
                self.uop(op::LOAD, &[p])
            };
            let v = match n {
                // Alle drie in één woord: 16, 10 en 6 bits.
                0x20 => {
                    let [x, y, z] = [0, 1, 2].map(|i| axis(built_in::LOCAL_INVOCATION_ID, i));
                    let (up, far) = (self.u(16), self.u(26));
                    let (y, z) = (self.uop(op::SHIFT_LEFT_LOGICAL, &[y, up]), self.uop(op::SHIFT_LEFT_LOGICAL, &[z, far]));
                    let v = self.uop(op::BITWISE_OR, &[x, y]);
                    Some(self.uop(op::BITWISE_OR, &[v, z]))
                }
                0x21..=0x23 => Some(axis(built_in::LOCAL_INVOCATION_ID, n - 0x21)),
                0x25..=0x27 => Some(axis(built_in::WORKGROUP_ID, n - 0x25)),
                0x29..=0x2B => Some(self.u(self.header[4 + n as usize - 0x29])),
                0x2D..=0x2F => Some(axis(built_in::NUM_WORKGROUPS, n - 0x2D)),
                _ => None,
            };
            if let Some(v) = v {
                self.set(o, v);
                return Ok(());
            }
        }
        let v = match n {
            // Richting van Y: 1 is naar beneden.
            0x12 => self.u(1f32.to_bits()),
            0x13 => self.u(0),
            n => return Err(format!("systeemwaarde {n:#x}")),
        };
        self.set(o, v);
        Ok(())
    }

    fn ldc(&mut self, o: u64) -> R<()> {
        let (slot, offset) = (bits(o, 36, 5), bits(o, 20, 16) as i32 as i16);
        if bits(o, 44, 2) != 0 {
            return Err("LDC met deze adressering".into());
        }
        let index = o >> 8 & 255;
        let to = o & 255;
        let words = match bits(o, 48, 3) {
            4 => 1,
            5 => 2,
            _ => return Err("LDC van een deel van een woord".into()),
        };
        let base = self.reg(index);
        for i in 0..words {
            let v = if index == RZ {
                self.load_const(slot, offset as u16 as u32 + i * 4)?
            } else {
                let by = self.u((i32::from(offset) + i as i32 * 4) as u32);
                let at = self.uop(op::I_ADD, &[base, by]);
                self.load_const_at(slot, at)?
            };
            if to + u64::from(i) < 255 {
                self.set(to + u64::from(i), v);
            }
        }
        Ok(())
    }

    /// LDG: lezen uit het hele geheugen. In de praktijk is dat altijd een opslagbuffer waarvan het
    /// programma adres en grootte in de eerste tabel constanten zet; die buffer sluiten we aan.
    /// Geeft de buffer, het byteadres daarin, het nummer van het eerste woord en het aantal woorden.
    fn global(&mut self, o: u64, more: i32) -> R<(u32, u32, u32, u32)> {
        /// Hier zet de bibliotheek van Nintendo ze neer; andere bibliotheken kiezen een eigen plek.
        const USUAL: std::ops::Range<u32> = 0x110..0x610;
        if o >> 8 & 255 == RZ {
            return Err("geheugen op een vast adres".into());
        }
        let address = self.reg(o >> 8);
        let fits = |id: u32, usual: bool| self.loaded.get(&id).copied().filter(|(slot, offset)| *slot == 0 && offset % 16 == 0 && (!usual || USUAL.contains(offset)));
        let from = self.b.origin(address, |id| fits(id, true)).or_else(|| self.b.origin(address, |id| fits(id, false)));
        let from = from.ok_or("geheugen op een onbekend adres")?;
        let n = match self.info.storages.iter().position(|s| *s == from) {
            Some(n) => n,
            None => self.add_storage(from)?,
        };
        let buffer = self.storages[n];
        if (o >> 48) as u32 & 0xFFF8 != 0xEED0 {
            self.info.written |= 1 << n;
        }
        let base = self.load_const(from.0, from.1)?;
        let (more, two) = (self.u(more as u32), self.u(2));
        let at = self.uop(op::I_SUB, &[address, base]);
        let at = self.uop(op::I_ADD, &[at, more]);
        let first = self.uop(op::SHIFT_RIGHT_LOGICAL, &[at, two]);
        let count = self.uop(op::ARRAY_LENGTH, &[buffer, 0]);
        Ok((buffer, at, first, count))
    }

    /// Welk stuk van het woord, bij bytes en halve woorden.
    fn piece(&mut self, kind: u32, at: u32) -> Option<(u32, u32)> {
        (kind < 4).then(|| {
            let (three, mask) = (self.u(3), self.u(if kind < 2 { 3 } else { 2 }));
            let v = self.uop(op::BITWISE_AND, &[at, mask]);
            (self.uop(op::SHIFT_LEFT_LOGICAL, &[v, three]), self.u(if kind < 2 { 8 } else { 16 }))
        })
    }

    fn ldg(&mut self, o: u64) -> R<()> {
        let kind = bits(o, 48, 3);
        let words = [1, 1, 1, 1, 1, 2, 4, 0][kind as usize];
        if words == 0 {
            return Err("LDG van deze breedte".into());
        }
        let (buffer, at, first, count) = self.global(o, (bits(o, 20, 24) << 8) as i32 >> 8)?;
        let pointer = self.b.pointer(storage::STORAGE_BUFFER, self.t.u32);
        let zero = self.u(0);
        for i in 0..words {
            let n = self.u(i);
            let n = self.uop(op::I_ADD, &[first, n]);
            // Buiten de buffer lezen geeft nul.
            let inside = self.bop(op::U_LESS, &[n, count]);
            let n = self.select(self.t.u32, inside, n, zero);
            let p = self.b.op(op::ACCESS_CHAIN, pointer, &[buffer, zero, n]);
            let v = self.uop(op::LOAD, &[p]);
            let mut v = self.select(self.t.u32, inside, v, zero);
            if let Some((at, len)) = self.piece(kind, at) {
                v = if kind & 1 != 0 {
                    let i = self.as_i(v);
                    let i = self.b.op(op::BIT_FIELD_S_EXTRACT, self.t.i32, &[i, at, len]);
                    self.as_u(i)
                } else {
                    self.uop(op::BIT_FIELD_U_EXTRACT, &[v, at, len])
                };
            }
            if (o & 255) + u64::from(i) < 255 {
                self.set((o & 255) + u64::from(i), v);
            }
        }
        Ok(())
    }

    /// STG: schrijven in een opslagbuffer.
    fn stg(&mut self, o: u64) -> R<()> {
        let kind = bits(o, 48, 3);
        let words = [1, 1, 1, 1, 1, 2, 4, 0][kind as usize];
        if words == 0 {
            return Err("STG van deze breedte".into());
        }
        let (buffer, at, first, count) = self.global(o, (bits(o, 20, 24) << 8) as i32 >> 8)?;
        let values: Vec<u32> = (0..words).map(|i| self.reg_at(o, i)).collect();
        let pointer = self.b.pointer(storage::STORAGE_BUFFER, self.t.u32);
        let zero = self.u(0);
        for (i, mut v) in values.into_iter().enumerate() {
            let n = self.u(i as u32);
            let n = self.uop(op::I_ADD, &[first, n]);
            let on = self.bop(op::U_LESS, &[n, count]);
            let piece = self.piece(kind, at);
            let (inside, merge) = (self.b.id(), self.b.id());
            self.b.stmt(op::SELECTION_MERGE, &[merge, 0]);
            self.b.stmt(op::BRANCH_CONDITIONAL, &[on, inside, merge]);
            self.b.label(inside);
            let p = self.b.op(op::ACCESS_CHAIN, pointer, &[buffer, zero, n]);
            if let Some((at, len)) = piece {
                let old = self.uop(op::LOAD, &[p]);
                v = self.uop(op::BIT_FIELD_INSERT, &[old, v, at, len]);
            }
            self.b.stmt(op::STORE, &[p, v]);
            self.b.stmt(op::BRANCH, &[merge]);
            self.b.label(merge);
        }
        Ok(())
    }

    fn shared_memory(&mut self, array: u32) -> u32 {
        if self.shared == 0 {
            self.shared = self.b.variable(storage::WORKGROUP, array);
        }
        self.shared
    }

    /// Bewerking die in één keer gebeurt, ook als anderen tegelijk bezig zijn.
    fn atomic(&mut self, p: u32, scope: u32, how: u32, kind: u32, v: u32) -> R<u32> {
        let code = match (how, kind) {
            (0, 0 | 1) => op::ATOMIC_I_ADD,
            (1, 0) => op::ATOMIC_U_MIN,
            (1, 1) => op::ATOMIC_S_MIN,
            (2, 0) => op::ATOMIC_U_MAX,
            (2, 1) => op::ATOMIC_S_MAX,
            (5, 0 | 1) => op::ATOMIC_AND,
            (6, 0 | 1) => op::ATOMIC_OR,
            (7, 0 | 1) => op::ATOMIC_XOR,
            (8, 0 | 1) => op::ATOMIC_EXCHANGE,
            _ => return Err(format!("atomische bewerking {how} soort {kind}")),
        };
        let (scope, seen) = (self.u(scope), self.u(0));
        Ok(self.uop(code, &[p, scope, seen, v]))
    }

    fn atomic_shared(&mut self, o: u64) -> R<()> {
        let count = (self.header[3] / 4).clamp(4, 0x4000);
        let array = self.u(count);
        let array = self.b.ty(op::TYPE_ARRAY, &[self.t.u32, array]);
        let memory = self.shared_memory(array);
        let (base, more) = (self.reg(o >> 8), self.u(((bits(o, 30, 22) << 10) as i32 >> 10 << 2) as u32));
        let at = self.uop(op::I_ADD, &[base, more]);
        let (two, last, v) = (self.u(2), self.u(count - 1), self.reg(o >> 20));
        let n = self.uop(op::SHIFT_RIGHT_LOGICAL, &[at, two]);
        let n = self.b.ext(self.t.u32, std450::U_MIN, &[n, last]);
        let pointer = self.b.pointer(storage::WORKGROUP, self.t.u32);
        let p = self.b.op(op::ACCESS_CHAIN, pointer, &[memory, n]);
        let old = self.atomic(p, 2, bits(o, 52, 4), bits(o, 28, 3), v)?;
        self.set(o, old);
        Ok(())
    }

    /// ATOM, en RED als niemand de oude waarde hoeft.
    fn atomic_global(&mut self, o: u64, how: u32, kind: u32, value: u64, to: Option<u64>) -> R<()> {
        let (buffer, _, first, count) = self.global(o, (bits(o, 28, 20) << 12) as i32 >> 12)?;
        let (zero, one, v) = (self.u(0), self.u(1), self.reg(value));
        let last = self.uop(op::I_SUB, &[count, one]);
        let n = self.b.ext(self.t.u32, std450::U_MIN, &[first, last]);
        let pointer = self.b.pointer(storage::STORAGE_BUFFER, self.t.u32);
        let p = self.b.op(op::ACCESS_CHAIN, pointer, &[buffer, zero, n]);
        let old = self.atomic(p, 1, how, kind, v)?;
        if let Some(to) = to {
            self.set(to, old);
        }
        Ok(())
    }

    /// SULD en SUST: rechtstreeks lezen en schrijven in een beeld, op hele beeldpunten.
    fn surface(&mut self, o: u64, store: bool) -> R<()> {
        let (dim, axes, array) = match bits(o, 32, 4) {
            0 => (Dim::D1, 1, false),
            4 => (Dim::D1, 1, true),
            6 => (Dim::D2, 2, false),
            8 => (Dim::D2, 2, true),
            10 => (Dim::D3, 3, false),
            _ => return Err("beeld schrijven in een buffer".into()),
        };
        let raw = bit(o, 52);
        let (slot, offset) = if bit(o, 51) { (HANDLES, bits(o, 36, 13) * 4) } else { self.const_source(o >> 39).ok_or("beeld uit een onbekend register")? };
        let surface = Surface { slot, offset, dim, array, raw };
        let i = match self.info.surfaces.iter().position(|s| s.0 == surface) {
            Some(i) => i,
            None => {
                let i = self.info.surfaces.len();
                if i >= 16 {
                    return Err("te veel beelden om in te schrijven".into());
                }
                self.info.surfaces.push((surface, false));
                let ty = self.surface_type(i);
                let v = self.b.variable(storage::UNIFORM_CONSTANT, ty);
                self.bind(v, SURFACE_FIRST + i as u32);
                self.surfaces.push(v);
                i
            }
        };
        self.info.surfaces[i].1 |= store;
        let ty = self.surface_type(i);
        let number = if raw { Number::Uint } else { self.options.surfaces.get(i).copied().unwrap_or_default() };
        let scalar = self.number_type(number);
        let vec4 = self.vec(scalar, 4);
        let image = self.b.op(op::LOAD, ty, &[self.surfaces[i]]);
        let mut at = self.coords(o >> 8, axes, true);
        if dim == Dim::D1 {
            at.push(self.b.constant(op::CONSTANT, self.t.i32, &[0]));
        }
        if array {
            let layer = self.reg((o >> 8 & 255) + axes as u64);
            at.push(self.as_i(layer));
        }
        let whole = self.vec(self.t.i32, at.len() as u32);
        let at = self.b.op(op::COMPOSITE_CONSTRUCT, whole, &at);
        // Ruw: 0 tot 4 zijn hooguit één woord, 5 is er twee en 6 vier. Anders een masker per kleur.
        let mask = if raw { [1, 1, 1, 1, 1, 3, 15, 0][bits(o, 20, 3) as usize] } else { bits(o, 20, 4) };
        if mask == 0 {
            return Err("beeld lezen of schrijven met deze breedte".into());
        }
        if store {
            self.b.capability(56);
            let mut r = 0;
            let parts: Vec<u32> = (0..4)
                .map(|c| {
                    let v = if mask >> c & 1 != 0 {
                        r += 1;
                        self.reg_at(o, r - 1)
                    } else {
                        self.u(0)
                    };
                    if number == Number::Uint { v } else { self.b.op(op::BITCAST, scalar, &[v]) }
                })
                .collect();
            let v = self.b.op(op::COMPOSITE_CONSTRUCT, vec4, &parts);
            self.b.stmt(op::IMAGE_WRITE, &[image, at, v]);
        } else {
            self.b.capability(55);
            let v = self.b.op(op::IMAGE_READ, vec4, &[image, at]);
            let parts = std::array::from_fn(|c| {
                let v = self.b.op(op::COMPOSITE_EXTRACT, scalar, &[v, c as u32]);
                if number == Number::Uint { v } else { self.as_u(v) }
            });
            self.write_mask(o, mask, parts);
        }
        Ok(())
    }

    fn surface_type(&mut self, i: usize) -> u32 {
        let s = self.info.surfaces[i].0;
        let number = if s.raw { Number::Uint } else { self.options.surfaces.get(i).copied().unwrap_or_default() };
        let scalar = self.number_type(number);
        self.b.ty(op::TYPE_IMAGE, &[scalar, if s.dim == Dim::D3 { 2 } else { 1 }, 0, u32::from(s.array), 0, 2, 0])
    }

    fn add_storage(&mut self, from: (u32, u32)) -> R<usize> {
        let n = self.storages.len();
        if n as u32 >= STAGE_BINDINGS - STORAGE_FIRST {
            return Err("te veel opslagbuffers".into());
        }
        let array = self.b.ty(op::TYPE_RUNTIME_ARRAY, &[self.t.u32]);
        let whole = self.b.ty(op::TYPE_STRUCT, &[array]);
        if n == 0 {
            self.b.decorate(array, &[decoration::ARRAY_STRIDE, 4]);
            self.b.decorate(whole, &[decoration::BLOCK]);
            self.b.decorate_member(whole, &[0, decoration::OFFSET, 0]);
            if self.stage != Stage::Compute {
                self.b.decorate_member(whole, &[0, decoration::NON_WRITABLE]);
            }
        }
        let v = self.b.variable(storage::STORAGE_BUFFER, whole);
        self.bind(v, STORAGE_FIRST + n as u32);
        self.storages.push(v);
        self.info.storages.push(from);
        Ok(n)
    }

    // ---- In- en uitgangen ----

    /// Variabele voor een vaste in- of uitgang van Vulkan.
    fn builtin(&mut self, class: u32, ty: u32, which: u32) -> u32 {
        if let Some(v) = self.builtins.get(&which) {
            return *v;
        }
        let v = self.b.variable(class, ty);
        self.b.decorate(v, &[decoration::BUILT_IN, which]);
        // Hele getallen als ingang van een pixelshader moeten "vlak" zijn.
        self.builtins.insert(which, v);
        v
    }

    fn component(&mut self, class: u32, ty: u32, v: u32, n: u32) -> u32 {
        let (pointer, n) = (self.b.pointer(class, ty), self.u(n));
        self.b.op(op::ACCESS_CHAIN, pointer, &[v, n])
    }

    /// Ingang van een hoekpunt als ruwe bits.
    fn vertex_input(&mut self, offset: u32) -> R<u32> {
        match offset {
            0x80..=0x27F => {
                let (n, c) = ((offset - 0x80) / 16, offset / 4 % 4);
                let (number, three) = self.options.inputs.get(n as usize).copied().unwrap_or_default();
                if three && c == 3 {
                    return Ok(self.u(if matches!(number, Number::Int | Number::Uint) { 1 } else { 1f32.to_bits() }));
                }
                let ty = match number {
                    Number::Float => self.t.f32,
                    Number::Int | Number::IntToFloat => self.t.i32,
                    Number::Uint | Number::UintToFloat => self.t.u32,
                };
                self.info.inputs |= 1 << n;
                let var = match self.generics.get(&n) {
                    Some(v) => *v,
                    None => {
                        let vec4 = self.vec(ty, 4);
                        let v = self.b.variable(storage::INPUT, vec4);
                        self.b.decorate(v, &[decoration::LOCATION, n]);
                        self.generics.insert(n, v);
                        v
                    }
                };
                let p = self.component(storage::INPUT, ty, var, c);
                let v = self.b.op(op::LOAD, ty, &[p]);
                let v = match number {
                    Number::IntToFloat => self.b.op(op::S_TO_F, self.t.f32, &[v]),
                    Number::UintToFloat => self.b.op(op::U_TO_F, self.t.f32, &[v]),
                    Number::Uint => return Ok(v),
                    _ => v,
                };
                Ok(self.as_u(v))
            }
            0x2F8 => {
                // Vulkan telt het eerste exemplaar mee, de chip niet.
                self.b.capability(4427);
                let (all, first) = (self.builtin(storage::INPUT, self.t.i32, built_in::INSTANCE_INDEX), self.builtin(storage::INPUT, self.t.i32, built_in::BASE_INSTANCE));
                let (all, first) = (self.b.op(op::LOAD, self.t.i32, &[all]), self.b.op(op::LOAD, self.t.i32, &[first]));
                Ok(self.uop(op::I_SUB, &[all, first]))
            }
            0x2FC => {
                self.info.vertex_id = true;
                let v = self.builtin(storage::INPUT, self.t.i32, built_in::VERTEX_INDEX);
                let v = self.b.op(op::LOAD, self.t.i32, &[v]);
                Ok(self.as_u(v))
            }
            _ => Err(format!("ingang {offset:#x}")),
        }
    }

    fn ald(&mut self, o: u64) -> R<()> {
        if self.stage != Stage::Vertex {
            return Err("ALD buiten hoekpunten".into());
        }
        let (at, count) = (bits(o, 20, 10), bits(o, 47, 2) + 1);
        if o >> 8 & 255 != RZ || bit(o, 32) || bit(o, 31) {
            return Err("ALD met een berekende plek".into());
        }
        for i in 0..count {
            let v = self.vertex_input(at + i * 4)?;
            self.set((o & 255) + u64::from(i), v);
        }
        Ok(())
    }

    fn generic_output(&mut self, n: u32) -> u32 {
        if let Some(v) = self.generics.get(&(n + 64)) {
            return *v;
        }
        let vec4 = self.vec(self.t.f32, 4);
        let v = self.b.variable(storage::OUTPUT, vec4);
        self.b.decorate(v, &[decoration::LOCATION, n]);
        self.generics.insert(n + 64, v);
        v
    }

    fn ast(&mut self, o: u64) -> R<()> {
        let (at, count) = (bits(o, 20, 10), bits(o, 47, 2) + 1);
        if self.stage != Stage::Vertex || o >> 8 & 255 != RZ || bit(o, 31) {
            return Err("AST met een berekende plek".into());
        }
        for i in 0..count {
            let r = o & 255;
            let v = self.freg(if r == RZ { RZ } else { r + u64::from(i) });
            let at = at + i * 4;
            let p = match at {
                0x70..=0x7C => self.component(storage::FUNCTION, self.t.f32, self.position, (at - 0x70) / 4),
                0x80..=0x27C => {
                    let n = (at - 0x80) / 16;
                    // Wat de pixelshader niet leest hoeft er niet uit; veel videokaarten hebben er minder dan 32.
                    if self.options.wanted >> n & 1 == 0 {
                        continue;
                    }
                    let var = self.generic_output(n);
                    self.component(storage::OUTPUT, self.t.f32, var, at / 4 % 4)
                }
                0x2C0..=0x2DC => {
                    self.clips_used = true;
                    self.clips[(at as usize - 0x2C0) / 4]
                }
                0x6C => {
                    self.point_size_set = true;
                    self.builtin(storage::OUTPUT, self.t.f32, built_in::POINT_SIZE)
                }
                // Laag en venster kiezen, oude vaste kleuren: nog zonder gevolg.
                0x64 | 0x68 => return Err("laag of venster kiezen in de shader".into()),
                _ => continue,
            };
            self.b.stmt(op::STORE, &[p, v]);
        }
        Ok(())
    }

    /// Hoe ingang `n` van de pixelshader over het vlak verloopt: 1 vast, 2 met perspectief, 3 recht.
    fn blend_mode(&self, n: u32) -> u32 {
        let byte = self.header[6 + n as usize / 4] >> (n % 4 * 8) & 0xFF;
        (0..4).map(|c| byte >> (c * 2) & 3).find(|m| *m != 0).unwrap_or(0)
    }

    fn frag_coord(&mut self, c: u32) -> u32 {
        let vec4 = self.vec(self.t.f32, 4);
        let v = self.builtin(storage::INPUT, vec4, built_in::FRAG_COORD);
        let p = self.component(storage::INPUT, self.t.f32, v, c);
        self.b.op(op::LOAD, self.t.f32, &[p])
    }

    fn ipa(&mut self, o: u64) -> R<()> {
        if self.stage != Stage::Fragment {
            return Err("IPA buiten een pixelshader".into());
        }
        if bit(o, 38) {
            return Err("IPA met een berekende plek".into());
        }
        let at = bits(o, 28, 10);
        let mut v = match at {
            0x70..=0x7C => self.frag_coord((at - 0x70) / 4),
            0x80..=0x27C => {
                let (n, c) = ((at - 0x80) / 16, at / 4 % 4);
                let mode = self.blend_mode(n);
                self.info.inputs |= 1 << n;
                let var = match self.generics.get(&n) {
                    Some(v) => *v,
                    None => {
                        let vec4 = self.vec(self.t.f32, 4);
                        let v = self.b.variable(storage::INPUT, vec4);
                        self.b.decorate(v, &[decoration::LOCATION, n]);
                        match mode {
                            1 => self.b.decorate(v, &[decoration::FLAT]),
                            3 => self.b.decorate(v, &[decoration::NO_PERSPECTIVE]),
                            _ => {}
                        }
                        self.generics.insert(n, v);
                        v
                    }
                };
                let p = self.component(storage::INPUT, self.t.f32, var, c);
                let v = self.b.op(op::LOAD, self.t.f32, &[p]);
                if mode == 2 && bits(o, 54, 2) != 2 {
                    // De chip geeft de waarde gedeeld door w; de shader vermenigvuldigt zelf terug.
                    let w = self.frag_coord(3);
                    self.fop(op::F_MUL, &[v, w])
                } else {
                    v
                }
            }
            0x2E0 | 0x2E4 => {
                let pair = self.vec(self.t.f32, 2);
                let v = self.builtin(storage::INPUT, pair, built_in::POINT_COORD);
                let p = self.component(storage::INPUT, self.t.f32, v, at / 4 % 2);
                self.b.op(op::LOAD, self.t.f32, &[p])
            }
            0x3FC => {
                let v = self.builtin(storage::INPUT, self.t.bool, built_in::FRONT_FACING);
                let front = self.bop(op::LOAD, &[v]);
                let (yes, no) = (self.u(u32::MAX), self.u(0));
                let v = self.select(self.t.u32, front, yes, no);
                self.set(o, v);
                return Ok(());
            }
            0x280..=0x2BC => self.f(0.0),
            _ => return Err(format!("ingang {at:#x}")),
        };
        if bits(o, 54, 2) == 1 && o >> 20 & 255 != RZ {
            let by = self.freg(o >> 20);
            v = self.fop(op::F_MUL, &[v, by]);
        }
        let v = self.saturate(v, bit(o, 51));
        self.fset(o, v);
        Ok(())
    }

    // ---- Beelden ----

    /// Zoekt terug waar de waarde van een register vandaan komt.
    fn origin(&self, r: u64) -> Option<(usize, u64)> {
        let r = r & 255;
        self.block[..self.at].iter().enumerate().rev().find(|(_, (_, o))| {
            let to = o & 255;
            let words = match (o >> 48) as u32 {
                h if h & 0xFFF8 == 0xEF90 && bits(*o, 48, 3) == 5 => 2,
                _ => 1,
            };
            to <= r && r < to + words && o >> 56 != 0xEF - 1
        }).filter(|(_, (_, o))| guard(*o) == 7).map(|(i, (_, o))| (i, *o))
    }

    /// Constante waarde van een register, als die vaststaat.
    fn fixed(&self, r: u64) -> Option<u32> {
        if r & 255 == RZ {
            return Some(0);
        }
        let (_, o) = self.origin(r)?;
        match (o >> 48) as u32 {
            h if h & 0xFFF0 == 0x0100 => Some((o >> 20) as u32),
            h if h & 0xFEF8 == 0x3898 => Some(bits(o, 20, 19) | if bit(o, 56) { 0xFFF8_0000 } else { 0 }),
            _ => None,
        }
    }

    /// Plek in de constanten waar een register uit gelezen is.
    fn const_source(&self, r: u64) -> Option<(u32, u32)> {
        let (_, o) = self.origin(r)?;
        match (o >> 48) as u32 {
            h if h & 0xFFF8 == 0x4C98 => Some((bits(o, 34, 5), bits(o, 20, 14) * 4)),
            h if h & 0xFFF8 == 0xEF90 && o >> 8 & 255 == RZ => Some((bits(o, 36, 5), bits(o, 20, 16) + ((r & 255) - (o & 255)) as u32 * 4)),
            _ => None,
        }
    }

    /// Beeld en sampler via een register: uit de constanten, samen of los.
    fn bindless(&self, r: u64) -> R<(u32, u32, Sampler)> {
        if let Some((slot, offset)) = self.const_source(r) {
            return Ok((slot, offset, None));
        }
        let (_, o) = self.origin(r).ok_or("beeld uit een onbekend register")?;
        // LOP.OR van beeldnummer en samplernummer
        if (o >> 48) as u32 & 0xFFF8 == 0x5C40 && bits(o, 41, 2) == 1 {
            if let (Some(a), Some(b)) = (self.const_source(o >> 8), self.const_source(o >> 20)) {
                return Ok((a.0, a.1, Some(b)));
            }
        }
        Err("beeld uit een berekend nummer".into())
    }

    /// Nummer van het beeld in de lijst; maakt het aan als het nieuw is.
    fn texture(&mut self, which: (u32, u32, Sampler), dim: Dim, array: bool, shadow: bool) -> R<usize> {
        let texture = Texture { slot: which.0, offset: which.1, sampler: which.2, dim, array, shadow };
        if let Some(i) = self.info.textures.iter().position(|t| *t == texture) {
            return Ok(i);
        }
        let i = self.info.textures.len();
        if i as u32 + CONST_SLOTS as u32 >= STORAGE_FIRST {
            return Err("te veel beelden".into());
        }
        let sampled = self.number(i);
        let sampled = self.number_type(sampled);
        let kind = match dim {
            Dim::D1 | Dim::D2 => 1,
            Dim::D3 => 2,
            Dim::Cube => 3,
        };
        if dim == Dim::Cube && array {
            self.b.capability(45);
        }
        let image = self.b.ty(op::TYPE_IMAGE, &[sampled, kind, u32::from(shadow), u32::from(array), 0, 1, 0]);
        let both = self.b.ty(op::TYPE_SAMPLED_IMAGE, &[image]);
        let v = self.b.variable(storage::UNIFORM_CONSTANT, both);
        self.bind(v, (CONST_SLOTS + i) as u32);
        self.info.textures.push(texture);
        self.samplers.push(v);
        Ok(i)
    }
    fn number(&self, i: usize) -> Number {
        self.options.textures.get(i).copied().unwrap_or_default()
    }
    fn number_type(&self, n: Number) -> u32 {
        match n {
            Number::Int => self.t.i32,
            Number::Uint => self.t.u32,
            _ => self.t.f32,
        }
    }
    fn image_types(&mut self, i: usize) -> (u32, u32) {
        let t = self.info.textures[i];
        let sampled = self.number(i);
        let sampled = self.number_type(sampled);
        let kind = match t.dim {
            Dim::D1 | Dim::D2 => 1,
            Dim::D3 => 2,
            Dim::Cube => 3,
        };
        let image = self.b.ty(op::TYPE_IMAGE, &[sampled, kind, u32::from(t.shadow), u32::from(t.array), 0, 1, 0]);
        (image, self.b.ty(op::TYPE_SAMPLED_IMAGE, &[image]))
    }

    /// Leest het beeld. `coords` zijn kommagetallen (of hele getallen bij `fetch`).
    fn sample(&mut self, i: usize, s: Sample) -> R<[u32; 4]> {
        let t = self.info.textures[i];
        let (image_type, both) = self.image_types(i);
        let image = self.b.op(op::LOAD, both, &[self.samplers[i]]);
        let fetch = matches!(s.how, How::Fetch(_));
        let scalar = if fetch { self.t.i32 } else { self.t.f32 };
        let mut coords = s.coords.clone();
        let size = match t.dim {
            Dim::D1 => {
                // Eendimensionale beelden zijn bij ons één rij hoog.
                let middle = if fetch { self.b.constant(op::CONSTANT, self.t.i32, &[0]) } else { self.f(0.5) };
                coords.push(middle);
                2
            }
            Dim::D2 => 2,
            _ => 3,
        };
        if coords.len() != size {
            return Err("verkeerd aantal coördinaten".into());
        }
        if let Some(layer) = s.layer {
            coords.push(if fetch { self.as_i(layer) } else { self.b.op(op::U_TO_F, self.t.f32, &[layer]) });
        }
        let whole = self.vec(scalar, coords.len() as u32);
        let coords = self.b.op(op::COMPOSITE_CONSTRUCT, whole, &coords);
        // Extra's: bias 1, lod 2, afgeleiden 4, vaste verschuiving 8, verschuiving 16
        let (mut mask, mut extra) = (0, Vec::new());
        let mut how = s.how;
        if self.stage != Stage::Fragment && matches!(how, How::Auto | How::Bias(_)) {
            how = How::Lod(self.f(0.0));
        }
        match how {
            How::Bias(v) => (mask, extra) = (1, vec![v]),
            How::Lod(v) | How::Fetch(v) => (mask, extra) = (2, vec![v]),
            How::Slopes(x, y) => (mask, extra) = (4, vec![x, y]),
            _ => {}
        }
        if let Some(offset) = s.offset {
            let parts: Vec<u32> = (0..size).map(|n| self.b.constant(op::CONSTANT, self.t.i32, &[offset[n] as u32])).collect();
            let ty = self.vec(self.t.i32, size as u32);
            extra.push(self.b.constant(op::CONSTANT_COMPOSITE, ty, &parts));
            mask |= 8;
        }
        let number = self.number(i);
        let sampled = self.number_type(number);
        let vec4 = self.vec(sampled, 4);
        let mut args = vec![image, coords];
        let (code, result) = match (how, s.compare) {
            (How::Gather(c), None) => {
                let c = self.u(c);
                args.push(c);
                (op::IMAGE_GATHER, vec4)
            }
            (How::Gather(_), Some(r)) => {
                args.push(r);
                (op::IMAGE_DREF_GATHER, vec4)
            }
            (How::Fetch(_), _) => {
                args[0] = self.b.op(op::IMAGE, image_type, &[image]);
                (op::IMAGE_FETCH, vec4)
            }
            (How::Auto | How::Bias(_), None) => (op::IMAGE_SAMPLE_IMPLICIT, vec4),
            (_, None) => (op::IMAGE_SAMPLE_EXPLICIT, vec4),
            (How::Auto | How::Bias(_), Some(r)) => {
                args.push(r);
                (op::IMAGE_SAMPLE_DREF_IMPLICIT, sampled)
            }
            (_, Some(r)) => {
                args.push(r);
                (op::IMAGE_SAMPLE_DREF_EXPLICIT, sampled)
            }
        };
        if mask != 0 {
            args.push(mask);
            args.extend(extra);
        }
        let v = self.b.op(code, result, &args);
        Ok(std::array::from_fn(|n| {
            let v = if result == vec4 {
                self.b.op(op::COMPOSITE_EXTRACT, sampled, &[v, n as u32])
            } else if n == 3 {
                self.f(1.0)
            } else {
                v
            };
            if number == Number::Uint { v } else { self.as_u(v) }
        }))
    }

    fn coords(&mut self, r: u64, n: usize, fetch: bool) -> Vec<u32> {
        (0..n as u64)
            .map(|i| {
                let v = self.reg(if r & 255 == RZ { RZ } else { r + i });
                if fetch { self.as_i(v) } else { self.as_f(v) }
            })
            .collect()
    }

    /// Verschuiving: per as `width` bits met teken. Moet vaststaan.
    fn offsets(&self, r: u64, width: u32) -> R<[i32; 3]> {
        let v = self.fixed(r).ok_or("beeld met een berekende verschuiving")?;
        let step = if width == 4 { 4 } else { 8 };
        Ok(std::array::from_fn(|i| ((v >> (i as u32 * step)) << (32 - width)) as i32 >> (32 - width)))
    }

    fn write_mask(&mut self, r: u64, mask: u32, v: [u32; 4]) {
        let mut to = r & 255;
        for (_, v) in v.into_iter().enumerate().filter(|(i, _)| mask >> i & 1 != 0) {
            if to < RZ {
                self.set(to, v);
                to += 1;
            }
        }
    }

    fn shape(o: u64) -> (Dim, usize) {
        [(Dim::D1, 1), (Dim::D2, 2), (Dim::D3, 3), (Dim::Cube, 3)][bits(o, 29, 2) as usize]
    }

    /// Welk beeld: vast nummer, of via het eerstvolgende register van de tweede groep.
    fn handle(&mut self, o: u64, more: &mut u64, by_reg: bool) -> R<(u32, u32, Sampler)> {
        if !by_reg {
            return Ok((HANDLES, bits(o, 36, 13) * 4, None));
        }
        let r = *more;
        *more += 1;
        self.bindless(r)
    }

    fn layered(&mut self, first: u64, array: bool) -> (Option<u32>, u64) {
        if !array {
            return (None, first);
        }
        let v = self.reg(first);
        (Some(self.part(v, 0, 16, false)), first + 1)
    }

    fn tex(&mut self, o: u64, by_reg: bool) -> R<()> {
        let ((dim, n), array, shadow) = (Self::shape(o), bit(o, 28), bit(o, 50));
        let (mode, offset) = if by_reg { (bits(o, 37, 3), bit(o, 36)) } else { (bits(o, 55, 3), bit(o, 54)) };
        let mut more = o >> 20 & 255;
        let (layer, first) = self.layered(o >> 8 & 255, array);
        let coords = self.coords(first, n, false);
        let which = self.handle(o, &mut more, by_reg)?;
        let how = match mode {
            0 => How::Auto,
            1 => How::Lod(self.f(0.0)),
            2 | 3 | 6 | 7 => {
                let v = self.freg(more);
                more += 1;
                if mode & 1 == 0 { How::Bias(v) } else { How::Lod(v) }
            }
            _ => return Err("TEX met deze detailkeuze".into()),
        };
        let offset = if offset {
            more += 1;
            Some(self.offsets(more - 1, 4)?)
        } else {
            None
        };
        let compare = shadow.then(|| self.freg(more));
        let i = self.texture(which, dim, array, shadow)?;
        let v = self.sample(i, Sample { coords, layer, how, offset, compare })?;
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    fn texs(&mut self, o: u64) -> R<()> {
        let (a, b) = (o >> 8 & 255, o >> 20 & 255);
        let zero = self.f(0.0);
        // Soort, coördinaten, laag, detail en vergelijking per variant
        let (dim, regs, layer, how, compare): (Dim, Vec<u64>, Option<u64>, How, Option<u64>) = match bits(o, 53, 4) {
            0 => (Dim::D1, vec![a], None, How::Lod(zero), None),
            1 => (Dim::D2, vec![a, b], None, How::Auto, None),
            2 => (Dim::D2, vec![a, b], None, How::Lod(zero), None),
            3 => (Dim::D2, vec![a, a + 1], None, How::Lod(self.freg(b)), None),
            4 => (Dim::D2, vec![a, a + 1], None, How::Auto, Some(b)),
            5 => (Dim::D2, vec![a, a + 1], None, How::Lod(self.freg(b)), Some(b + 1)),
            6 => (Dim::D2, vec![a, a + 1], None, How::Lod(zero), Some(b)),
            7 => (Dim::D2, vec![a + 1, b], Some(a), How::Auto, None),
            8 => (Dim::D2, vec![a + 1, b], Some(a), How::Lod(zero), None),
            9 => (Dim::D2, vec![a + 1, b], Some(a), How::Lod(zero), Some(b + 1)),
            10 => (Dim::D3, vec![a, a + 1, b], None, How::Auto, None),
            11 => (Dim::D3, vec![a, a + 1, b], None, How::Lod(zero), None),
            12 => (Dim::Cube, vec![a, a + 1, b], None, How::Auto, None),
            13 => (Dim::Cube, vec![a, a + 1, b], None, How::Lod(self.freg(b + 1)), None),
            _ => return Err("TEXS met deze soort".into()),
        };
        let coords = regs.into_iter().map(|r| self.freg(r)).collect();
        let layer = layer.map(|r| {
            let v = self.reg(r);
            self.part(v, 0, 16, false)
        });
        let compare = compare.map(|r| self.freg(r));
        let i = self.texture((HANDLES, bits(o, 36, 13) * 4, None), dim, layer.is_some(), compare.is_some())?;
        let v = self.sample(i, Sample { coords, layer, how, offset: None, compare })?;
        self.write_short(o, v, bit(o, 59))
    }

    /// Uitvoer van de korte beeldinstructies: twee registers, of vier halve getallen.
    fn write_short(&mut self, o: u64, v: [u32; 4], whole: bool) -> R<()> {
        let (to, second, pick) = (o & 255, o >> 28 & 255, bits(o, 50, 3) as usize);
        let mask = if second == RZ { [1, 2, 4, 8, 3, 9, 10, 12][pick] } else { [7, 11, 13, 14, 15, 0, 0, 0][pick] };
        if mask == 0 {
            return Err("TEXS met deze uitvoer".into());
        }
        let v: Vec<u32> = (0..4).filter(|i| mask >> i & 1 != 0).map(|i| v[i]).collect();
        if whole {
            for (i, v) in v.into_iter().enumerate() {
                let r = if i < 2 { to } else { second };
                if r != RZ {
                    self.set(r + i as u64 % 2, v);
                }
            }
        } else {
            for (i, pair) in v.chunks(2).enumerate() {
                let a = self.as_f(pair[0]);
                let b = if let Some(b) = pair.get(1) { self.as_f(*b) } else { self.f(0.0) };
                let v = self.pack(a, b);
                self.set(if i == 0 { to } else { second }, v);
            }
        }
        Ok(())
    }

    fn tlds(&mut self, o: u64) -> R<()> {
        let (a, b) = (o >> 8 & 255, o >> 20 & 255);
        let none = self.b.constant(op::CONSTANT, self.t.i32, &[0]);
        let (dim, regs, layer, lod, offset): (Dim, Vec<u64>, Option<u64>, Option<u64>, Option<u64>) = match bits(o, 53, 4) {
            0 => (Dim::D1, vec![a], None, None, None),
            1 => (Dim::D1, vec![a], None, Some(b), None),
            2 => (Dim::D2, vec![a, b], None, None, None),
            4 => (Dim::D2, vec![a, a + 1], None, None, Some(b)),
            5 => (Dim::D2, vec![a, a + 1], None, Some(b), None),
            7 => (Dim::D3, vec![a, a + 1, b], None, None, None),
            8 => (Dim::D2, vec![b, b + 1], Some(a), None, None),
            12 => (Dim::D2, vec![a, a + 1], None, Some(b), Some(b + 1)),
            _ => return Err("TLDS met deze soort".into()),
        };
        let coords = regs
            .into_iter()
            .map(|r| {
                let v = self.reg(r);
                self.as_i(v)
            })
            .collect();
        let layer = layer.map(|r| {
            let v = self.reg(r);
            self.part(v, 0, 16, false)
        });
        let lod = match lod {
            Some(r) => {
                let v = self.reg(r);
                self.as_i(v)
            }
            None => none,
        };
        let offset = offset.map(|r| self.offsets(r, 4)).transpose()?;
        let i = self.texture((HANDLES, bits(o, 36, 13) * 4, None), dim, layer.is_some(), false)?;
        let v = self.sample(i, Sample { coords, layer, how: How::Fetch(lod), offset, compare: None })?;
        self.write_short(o, v, bit(o, 59))
    }

    fn tld(&mut self, o: u64, by_reg: bool) -> R<()> {
        let ((dim, n), array) = (Self::shape(o), bit(o, 28));
        if bit(o, 50) {
            return Err("TLD met meerdere monsters".into());
        }
        let mut more = o >> 20 & 255;
        let (layer, first) = self.layered(o >> 8 & 255, array);
        let coords = self.coords(first, n, true);
        let which = self.handle(o, &mut more, by_reg)?;
        let lod = if bit(o, 55) {
            more += 1;
            let v = self.reg(more - 1);
            self.as_i(v)
        } else {
            self.b.constant(op::CONSTANT, self.t.i32, &[0])
        };
        let offset = if bit(o, 35) { Some(self.offsets(more, 4)?) } else { None };
        let i = self.texture(which, dim, array, false)?;
        let v = self.sample(i, Sample { coords, layer, how: How::Fetch(lod), offset, compare: None })?;
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    fn tld4(&mut self, o: u64, by_reg: bool) -> R<()> {
        let ((dim, n), array, shadow) = (Self::shape(o), bit(o, 28), bit(o, 50));
        let (part, offset) = if by_reg { (bits(o, 38, 2), bits(o, 36, 2)) } else { (bits(o, 56, 2), bits(o, 54, 2)) };
        if offset > 1 {
            return Err("TLD4 met vier verschuivingen".into());
        }
        let mut more = o >> 20 & 255;
        let (layer, first) = self.layered(o >> 8 & 255, array);
        let coords = self.coords(first, n, false);
        let which = self.handle(o, &mut more, by_reg)?;
        let offset = if offset == 1 {
            more += 1;
            Some(self.offsets(more - 1, 6)?)
        } else {
            None
        };
        let compare = shadow.then(|| self.freg(more));
        let i = self.texture(which, dim, array, shadow)?;
        let v = self.sample(i, Sample { coords, layer, how: How::Gather(part), offset, compare })?;
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    fn tld4s(&mut self, o: u64) -> R<()> {
        let (a, b, offset, shadow) = (o >> 8 & 255, o >> 20 & 255, bit(o, 51), bit(o, 50));
        let regs = if offset || shadow { [a, a + 1] } else { [a, b] };
        let coords = regs.into_iter().map(|r| self.freg(r)).collect();
        let shift = if offset { Some(self.offsets(b, 6)?) } else { None };
        let compare = shadow.then(|| self.freg(b + u64::from(offset)));
        let i = self.texture((HANDLES, bits(o, 36, 13) * 4, None), Dim::D2, false, shadow)?;
        let v = self.sample(i, Sample { coords, layer: None, how: How::Gather(bits(o, 52, 2)), offset: shift, compare })?;
        let (to, second) = (o & 255, o >> 28 & 255);
        if bit(o, 55) {
            // Halve getallen, per twee in een register
            for (i, r) in [to, second].into_iter().enumerate() {
                let (x, y) = (self.as_f(v[i * 2]), self.as_f(v[i * 2 + 1]));
                let v = self.pack(x, y);
                self.set(r, v);
            }
        } else {
            for (i, v) in v.into_iter().enumerate() {
                let r = if i < 2 { to } else { second };
                if r != RZ {
                    self.set(r + i as u64 % 2, v);
                }
            }
        }
        Ok(())
    }

    fn txd(&mut self, o: u64, by_reg: bool) -> R<()> {
        let ((dim, n), array) = (Self::shape(o), bit(o, 28));
        if n > 2 {
            return Err("TXD van deze soort".into());
        }
        let first = o >> 8 & 255;
        let (which, first) = if by_reg { (self.bindless(first)?, first + 1) } else { ((HANDLES, bits(o, 36, 13) * 4, None), first) };
        let coords = self.coords(first, n, false);
        // Laag en verschuiving delen een register achter de coördinaten.
        let last = first + n as u64;
        let layer = array.then(|| {
            let v = self.reg(last);
            self.part(v, 0, 16, false)
        });
        let offset = if bit(o, 35) {
            let v = self.fixed(last).ok_or("beeld met een berekende verschuiving")? >> 16;
            Some(std::array::from_fn(|i| (v >> (i * 4) << 28) as i32 >> 28))
        } else {
            None
        };
        let slopes = o >> 20 & 255;
        let zero = self.f(0.0);
        let pair = self.vec(self.t.f32, 2);
        let side = |t: &mut Self, s: u64| {
            let x = t.freg(slopes + s);
            let y = if n == 2 { t.freg(slopes + 2 + s) } else { zero };
            t.b.op(op::COMPOSITE_CONSTRUCT, pair, &[x, y])
        };
        let (x, y) = (side(self, 0), side(self, 1));
        let i = self.texture(which, dim, array, false)?;
        let v = self.sample(i, Sample { coords, layer, how: How::Slopes(x, y), offset, compare: None })?;
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    fn txq(&mut self, o: u64, by_reg: bool) -> R<()> {
        if bits(o, 22, 6) != 1 {
            return Err("TXQ van deze soort".into());
        }
        let first = o >> 8 & 255;
        let (which, lod) = if by_reg { (self.bindless(first)?, first + 1) } else { ((HANDLES, bits(o, 36, 13) * 4, None), first) };
        // De soort staat niet in de instructie; neem wat de shader er verder mee doet.
        let known = self.info.textures.iter().position(|t| (t.slot, t.offset, t.sampler) == which);
        let i = match known {
            Some(i) => i,
            None => self.texture(which, Dim::D2, false, false)?,
        };
        let t = self.info.textures[i];
        let (image_type, both) = self.image_types(i);
        self.b.capability(50);
        let image = self.b.op(op::LOAD, both, &[self.samplers[i]]);
        let image = self.b.op(op::IMAGE, image_type, &[image]);
        let parts = if t.dim == Dim::D3 { 3 } else { 2 } + u32::from(t.array);
        let (lod, ty) = (self.reg(lod), self.vec(self.t.u32, parts));
        let size = self.b.op(op::IMAGE_QUERY_SIZE_LOD, ty, &[image, lod]);
        let one = self.u(1);
        let levels = self.uop(op::IMAGE_QUERY_LEVELS, &[image]);
        let v = std::array::from_fn(|n| match n as u32 {
            3 => levels,
            n if n < parts && !(t.dim == Dim::D1 && n == 1) => self.uop(op::COMPOSITE_EXTRACT, &[size, n]),
            _ => one,
        });
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    fn tmml(&mut self, o: u64, by_reg: bool) -> R<()> {
        let ((dim, n), array) = (Self::shape(o), bit(o, 28));
        if self.stage != Stage::Fragment {
            return Err("TMML buiten een pixelshader".into());
        }
        let mut more = o >> 20 & 255;
        let (_, first) = self.layered(o >> 8 & 255, array);
        let mut coords = self.coords(first, n, false);
        let which = self.handle(o, &mut more, by_reg)?;
        let i = self.texture(which, dim, array, false)?;
        let (_, both) = self.image_types(i);
        self.b.capability(50);
        let image = self.b.op(op::LOAD, both, &[self.samplers[i]]);
        if dim == Dim::D1 {
            coords.push(self.f(0.5));
        }
        let ty = self.vec(self.t.f32, coords.len() as u32);
        let coords = self.b.op(op::COMPOSITE_CONSTRUCT, ty, &coords);
        let pair = self.vec(self.t.f32, 2);
        let lod = self.b.op(op::IMAGE_QUERY_LOD, pair, &[image, coords]);
        let (zero, scale) = (self.u(0), self.f(256.0));
        let v = std::array::from_fn(|n| {
            if n > 1 {
                return zero;
            }
            let v = self.b.op(op::COMPOSITE_EXTRACT, self.t.f32, &[lod, n as u32]);
            let v = self.fop(op::F_MUL, &[v, scale]);
            let v = self.b.op(op::F_TO_S, self.t.i32, &[v]);
            self.as_u(v)
        });
        self.write_mask(o, bits(o, 31, 4), v);
        Ok(())
    }

    // ---- Afronden ----

    fn finish(mut self) -> Shader {
        self.known.clear();
        let (model, modes, count) = match self.stage {
            Stage::Vertex => {
                self.end_vertex();
                (0, [0, 0, 0, 0], 0)
            }
            Stage::Fragment => {
                let depth = self.end_fragment();
                // Oorsprong linksboven; eventueel eigen diepte
                (4, [7, 12, 0, 0], if depth { 2 } else { 1 })
            }
            Stage::Compute => (5, [17, self.header[4].max(1), self.header[5].max(1), self.header[6].max(1)], 3),
        };
        self.b.stmt(op::RETURN, &[]);
        debug_assert!(self.t.void != 0);
        let modes: &[&[u32]] = match count {
            0 => &[],
            1 => &[&modes[..1]],
            2 => &[&modes[..1], &modes[1..2]],
            _ => &[&modes[..]],
        };
        Shader { code: self.b.finish(model, modes), info: self.info }
    }

    fn end_vertex(&mut self) {
        let vec4 = self.vec(self.t.f32, 4);
        let mut p = self.b.op(op::LOAD, vec4, &[self.position]);
        if self.options.wide_depth {
            let (z, w) = (self.b.op(op::COMPOSITE_EXTRACT, self.t.f32, &[p, 2]), self.b.op(op::COMPOSITE_EXTRACT, self.t.f32, &[p, 3]));
            let (sum, half) = (self.fop(op::F_ADD, &[z, w]), self.f(0.5));
            let z = self.fop(op::F_MUL, &[sum, half]);
            p = self.b.op(82, vec4, &[z, p, 2]);
        }
        let out = self.builtin(storage::OUTPUT, vec4, built_in::POSITION);
        self.b.stmt(op::STORE, &[out, p]);
        if let (Some(size), false) = (self.options.point_size, self.point_size_set) {
            let out = self.builtin(storage::OUTPUT, self.t.f32, built_in::POINT_SIZE);
            let size = self.b.constant(op::CONSTANT, self.t.f32, &[size]);
            self.b.stmt(op::STORE, &[out, size]);
        }
        if self.clips_used {
            self.b.capability(32);
            let eight = self.u(8);
            let array = self.b.ty(op::TYPE_ARRAY, &[self.t.f32, eight]);
            let out = self.builtin(storage::OUTPUT, array, built_in::CLIP_DISTANCE);
            for i in 0..8 {
                let v = self.b.op(op::LOAD, self.t.f32, &[self.clips[i]]);
                let p = self.component(storage::OUTPUT, self.t.f32, out, i as u32);
                self.b.stmt(op::STORE, &[p, v]);
            }
        }
        // Alles wat de pixelshader leest moet bestaan, ook als deze shader het niet zet.
        for n in (0..32).filter(|n| self.options.wanted >> n & 1 != 0) {
            if !self.generics.contains_key(&(n + 64)) {
                let out = self.generic_output(n);
                let (zero, one) = (self.f(0.0), self.f(1.0));
                let v = self.b.constant(op::CONSTANT_COMPOSITE, vec4, &[zero, zero, zero, one]);
                self.b.stmt(op::STORE, &[out, v]);
            }
        }
    }

    /// De kleuren staan aan het eind in de eerste registers, aaneengesloten volgens de kop.
    fn end_fragment(&mut self) -> bool {
        let (targets, rest) = (self.header[18], self.header[19]);
        let mut r = 0;
        for target in 0..8 {
            let mask = targets >> (target * 4) & 15;
            if mask == 0 {
                continue;
            }
            let number = self.options.outputs[target as usize];
            let ty = self.number_type(number);
            let zero = self.b.constant(op::CONSTANT, ty, &[0]);
            let parts: Vec<u32> = (0..4)
                .map(|c| {
                    if mask >> c & 1 == 0 {
                        return zero;
                    }
                    let v = self.reg(r);
                    r += 1;
                    if number == Number::Uint { v } else { self.b.op(op::BITCAST, ty, &[v]) }
                })
                .collect();
            if let (0, Number::Float, Some((how, limit))) = (target, number, self.options.alpha_test) {
                self.alpha_test(how, limit, parts[3]);
            }
            let vec4 = self.vec(ty, 4);
            let out = self.b.variable(storage::OUTPUT, vec4);
            self.b.decorate(out, &[decoration::LOCATION, target]);
            let v = self.b.op(op::COMPOSITE_CONSTRUCT, vec4, &parts);
            self.b.stmt(op::STORE, &[out, v]);
        }
        let depth = rest >> 1 & 1 != 0;
        if depth {
            // Het register voor het masker telt altijd mee.
            let v = self.freg(r + 1);
            let out = self.builtin(storage::OUTPUT, self.t.f32, built_in::FRAG_DEPTH);
            self.b.stmt(op::STORE, &[out, v]);
        }
        depth
    }

    fn alpha_test(&mut self, how: u32, limit: u32, alpha: u32) {
        let limit = self.b.constant(op::CONSTANT, self.t.f32, &[limit]);
        let keep = self.f_compare(how, alpha, limit);
        let (inside, merge) = (self.b.id(), self.b.id());
        self.b.capability(5379);
        self.b.stmt(op::SELECTION_MERGE, &[merge, 0]);
        self.b.stmt(op::BRANCH_CONDITIONAL, &[keep, merge, inside]);
        self.b.label(inside);
        self.b.stmt(op::DEMOTE, &[]);
        self.b.stmt(op::BRANCH, &[merge]);
        self.b.label(merge);
    }
}

/// Vervangt het nummer van de tabel met beeldnummers: die kiest het programma met een register.
pub const HANDLES: u32 = u32::MAX;

#[derive(Clone, Copy)]
enum How {
    /// Detailniveau volgt uit de helling in beeld.
    Auto,
    Bias(u32),
    Lod(u32),
    Slopes(u32, u32),
    Gather(u32),
    Fetch(u32),
}

struct Sample {
    coords: Vec<u32>,
    layer: Option<u32>,
    how: How,
    offset: Option<[i32; 3]>,
    compare: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Losse instructies, die elk te vertalen moeten zijn. Met `HRG_SPIRV=map` ook om te controleren met `spirv-val`.
    #[test]
    fn translates_single_instructions() {
        let list: [(&str, u64); 11] = [
            ("lea", 0x5BD7_0200_0037_0201),
            ("lea_min_cc", 0x36D7_A200_0037_0201),
            ("lea_const", 0x4BD7_0200_0037_0201),
            ("lea_high", 0x5BDF_0220_4037_0201),
            ("lea_high_const", 0x1927_0200_0037_0201),
            ("cset", 0x5098_0380_0007_0F01),
            ("csetp", 0x50A0_0380_0007_0207),
            ("p2r", 0x38E8_0200_07F7_0201),
            ("r2p", 0x38F0_0200_07F7_0200),
            ("membar", 0xEF98_0000_0007_0000),
            ("isetp", 0x5B66_0380_0037_0207),
        ];
        for (name, op) in list {
            // Eén regel volgorde, dan drie instructies.
            let code = [0, op, 0xE300_0000_0007_000F, 0];
            let mut header = [0; HEADER];
            header[18] = 15;
            let made = translate(Stage::Fragment, &header, |pc| code.get(pc as usize / 8).copied(), &Options::default());
            let made = made.unwrap_or_else(|e| panic!("{name}: {e}"));
            if let Ok(dir) = std::env::var("HRG_SPIRV") {
                std::fs::write(format!("{dir}/{name}.spv"), made.code.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
            }
        }
    }

    /// Een rekenprogramma met alles erin, gemaakt van `tests/nx/homebrew/shaders/reken.comp`.
    #[test]
    fn translates_compute() {
        let raw = include_bytes!("../../../../tests/nx/data/reken.bin");
        let fetch = |pc: u32| raw.get(pc as usize..pc as usize + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        let mut header = [0; HEADER];
        header[3..7].copy_from_slice(&[132, 8, 4, 1]);
        let made = translate(Stage::Compute, &header, fetch, &Options::default()).unwrap();
        assert_eq!((made.info.storages.len(), made.info.written, made.info.textures.len()), (1, 1, 1));
        assert_eq!(made.info.surfaces.iter().map(|s| (s.0.raw, s.1)).collect::<Vec<_>>(), [(false, true), (false, true), (true, false)]);
        if let Ok(dir) = std::env::var("HRG_SPIRV") {
            std::fs::write(format!("{dir}/reken.spv"), made.code.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()).unwrap();
        }
    }
}
