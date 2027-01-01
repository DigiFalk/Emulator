//! Het deel van Horizon OS dat programma's zien: threads, sloten, handles en geheugenbeheer.
//!
//! Alle threads van het programma draaien om de beurt op één hostthread. Elke kern van de
//! Switch kiest zijn belangrijkste thread die verder kan, net als op het echte apparaat.

use super::cpu::{Cpu, Stop};
use super::jit::Jit;
use super::display::{Display, Frame};
use super::gpu::Gpu;
use super::input::{self, Pad};
use super::ipc::{self, Message, Reply};
use super::audio::{self, Audio};
use super::trace::Calls;
use super::fonts::Fonts;
use super::fs::{Reader, Reading};
use super::game::Start;
use super::mem::{self, Fault, Kind, Memory, PAGE, R, W, X};
use super::nca::Source;
use super::services::{self, Service};
use super::Error;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PROCESS_ID: u64 = 0x51;
pub const CLOCK_SOURCE: [u8; 16] = *b"DigiFalkEmulator";

pub(super) const CODE: u64 = 0x0800_0000;
const STACK_REGION: (u64, u64) = (0x2_0000_0000, 0x1_0000_0000);
const ALIAS_REGION: (u64, u64) = (0x4_0000_0000, 0x4_0000_0000);
const HEAP_REGION: (u64, u64) = (0x8_0000_0000, 0x2_0000_0000);
const TLS_BASE: u64 = 0xF_0000_0000;
const MAIN_STACK: u64 = STACK_REGION.0 + 0x10_0000;
/// Wat een gewoon spel op een Switch krijgt.
const TOTAL_MEMORY: u64 = 0xCD50_0000;
const CORES: usize = 3;
const CORE_MASK: u64 = 0b111;
const MAX_THREADS: usize = 256;

const CURRENT_THREAD: u32 = 0xFFFF_8000;
const CURRENT_PROCESS: u32 = 0xFFFF_8001;
const WAITERS: u32 = 0x4000_0000;

const REFRESH: Duration = Duration::from_nanos(16_666_667);
const INPUT: Duration = Duration::from_millis(4);
const SLICE: u64 = 20_000;
/// Zo lang werkt de videochip achter elkaar door; daarna zijn geluid en andere threads aan de beurt.
const CHIP_SLICE: Duration = Duration::from_millis(1);
/// En zo lang krijgen die threads dan samen, als er iets te doen is.
const CPU_SLICE: Duration = Duration::from_micros(500);

mod code {
    pub const OK: u32 = 0;
    pub const INVALID_SIZE: u32 = 0xCA01;
    pub const INVALID_ADDRESS: u32 = 0xCC01;
    pub const OUT_OF_RESOURCE: u32 = 0xCE01;
    pub const INVALID_MEMORY_STATE: u32 = 0xD401;
    pub const INVALID_MEMORY_RANGE: u32 = 0xDC01;
    pub const INVALID_HANDLE: u32 = 0xE401;
    pub const INVALID_COMBINATION: u32 = 0xE801;
    pub const TIMED_OUT: u32 = 0xEA01;
    pub const CANCELLED: u32 = 0xEC01;
    pub const OUT_OF_RANGE: u32 = 0xEE01;
    pub const INVALID_ENUM: u32 = 0xF001;
    pub const NOT_FOUND: u32 = 0xF201;
    pub const INVALID_STATE: u32 = 0xFA01;
}

/// Een sein waar threads op kunnen wachten; blijft aan tot het wordt gewist.
#[derive(Clone)]
pub struct Event(Arc<AtomicBool>);

impl Event {
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }
    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::Relaxed);
    }
    pub(super) fn same(&self, other: &Event) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Verbinding met een dienst, eventueel als domein met meerdere objecten.
pub struct Session {
    service: Service,
    domain: Option<Vec<Option<Service>>>,
}

#[derive(Clone)]
pub(super) struct ThreadRef {
    slot: usize,
    pub(super) id: u64,
    /// Staat aan als de thread klaar is.
    done: Event,
}

#[derive(Clone)]
pub enum Object {
    Thread(#[allow(private_interfaces)] ThreadRef),
    Event(Event),
    Session(Arc<Mutex<Session>>),
    Shared(Arc<Vec<mem::Frame>>),
    Transfer { addr: u64, size: u64 },
}

impl Object {
    fn signal(&self) -> Option<&Event> {
        match self {
            Object::Thread(t) => Some(&t.done),
            Object::Event(e) => Some(e),
            _ => None,
        }
    }
}

/// Alles wat de diensten delen.
pub struct Os {
    handles: HashMap<u32, Object>,
    next_handle: u32,
    pub display: Display,
    pub gpu: Gpu,
    pub audio: Audio,
    /// Seint dat er een bericht van het systeem klaarstaat.
    pub messages: Event,
    queue: VecDeque<u32>,
    pub sd: PathBuf,
    /// Map voor opgeslagen voortgang; homebrew heeft die niet.
    pub saves: Option<PathBuf>,
    /// Nummer van het programma.
    pub program: u64,
    pub romfs: Option<Arc<dyn Source>>,
    pub reader: Reader,
    /// Deze vraag kan pas als de videochip zo ver is; daarna stelt de thread hem opnieuw.
    pub postponed: Option<u64>,
    /// Pakketten uit de firmware, op nummer.
    pub system: HashMap<u64, Arc<dyn Source>>,
    /// Lettertype voor als de firmware er geen heeft.
    pub font: Vec<u8>,
    pub fonts: Option<Fonts>,
    pub time_page: Arc<Vec<mem::Frame>>,
    pub input_pages: Arc<Vec<mem::Frame>>,
    pub styles: u32,
    pub hold_type: u64,
    /// Aan de tv in plaats van in de hand: spellen tekenen dan scherper.
    pub docked: bool,
    pub exit: bool,
    /// Het spel heeft nog niet gevraagd welke gebruiker er speelt.
    pub user_waiting: bool,
    pub fatal: Option<u32>,
    started: Instant,
    /// Wat het programma vroeg en nog niet bestaat.
    gaps: BTreeSet<String>,
    pub(super) calls: Calls,
    /// De traagste vraag aan een dienst sinds het vorige verslag.
    pub(super) slowest: (Duration, String),
    /// Welke dienst welk sein uitgaf.
    pub(super) origins: Vec<(Event, String)>,
    /// De dienst die nu aan het werk is.
    caller: String,
}

impl Os {
    pub fn add(&mut self, object: Object) -> u32 {
        loop {
            self.next_handle = if self.next_handle >= 0x3FFF_FFFF { 0x8001 } else { self.next_handle + 1 };
            if !self.handles.contains_key(&self.next_handle) {
                self.handles.insert(self.next_handle, object);
                return self.next_handle;
            }
        }
    }
    pub fn event(&mut self, event: &Event) -> u32 {
        if !self.caller.is_empty() && self.origins.len() < 500 && !self.origins.iter().any(|(known, _)| known.same(event)) {
            self.origins.push((event.clone(), self.caller.clone()));
        }
        self.add(Object::Event(event.clone()))
    }
    fn session(&mut self, service: Service) -> u32 {
        self.add(Object::Session(Arc::new(Mutex::new(Session { service, domain: None }))))
    }
    /// Geeft de opdracht aan de dienst en onthoudt wat er gevraagd is.
    fn ask(&mut self, service: &Service, mem: &mut Memory, req: &ipc::Request) -> Result<Reply, u32> {
        self.caller = match service {
            Service::Sm if req.id == 1 => format!("open dienst {}", String::from_utf8_lossy(&req.u64(0).to_le_bytes()).trim_end_matches('\0')),
            _ => format!("{} {}", service.label(), req.id),
        };
        let began = Instant::now();
        let reply = service.call(self, mem, req);
        let caller = std::mem::take(&mut self.caller);
        if began.elapsed() > self.slowest.0 {
            self.slowest = (began.elapsed(), caller.clone());
        }
        self.calls.add(caller, reply.as_ref().err().copied().unwrap_or(0));
        reply
    }
    pub fn next_message(&mut self) -> Option<u32> {
        let message = self.queue.pop_front();
        self.messages.set(!self.queue.is_empty());
        message
    }
    pub fn missing(&mut self, what: String) {
        if self.gaps.len() < 200 {
            self.gaps.insert(what);
        }
    }
    pub fn unix_time() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }
    pub fn steady_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }
}

/// Verbinding met de buitenwereld: tekst, beeld en knoppen.
pub trait Host {
    /// Om de paar seconden; `stuck` als er geen nieuwe beelden meer komen. Zie `Machine::report`.
    fn report(&mut self, _text: String, _stuck: bool) {}
    fn text(&mut self, _bytes: &[u8]) {}
    fn frame(&mut self, _frame: Frame) {}
    /// Het volgende stukje geluid, `audio::RATE` monsters per seconde.
    fn sound(&mut self, _samples: &audio::Chunk) {}
    /// Hoeveel miljoensten langer een schermverversing moet duren om met het echte scherm gelijk te lopen.
    fn drift(&mut self) -> i32 {
        0
    }
    fn pad(&mut self) -> Pad {
        Pad::default()
    }
}

/// Om de zoveel tijd kijken we of er nog beelden komen.
const CHECK: Duration = Duration::from_secs(3);
/// Berichten van het systeem aan het programma.
const FOCUS_CHANGED: u32 = 15;
const IN_FOREGROUND: u32 = 1;

/// Zoveel geluid halen we hooguit in.
const MAX_SOUND_LAG: Duration = Duration::from_millis(60);

pub(super) enum Wait {
    Sleep,
    Objects(Vec<Object>),
    Lock { addr: u64 },
    Condition { key: u64, lock: u64 },
    Address(u64),
}

pub(super) enum State {
    Created,
    Ready,
    Waiting { on: Wait, until: Option<Instant> },
}

pub(super) struct Thread {
    pub(super) cpu: Cpu,
    pub(super) this: ThreadRef,
    pub(super) state: State,
    pub(super) priority: u32,
    pub(super) core: usize,
    mask: u64,
    last_run: u64,
    /// Eigen handle, zoals sloten die gebruiken.
    tag: u32,
    cancelled: bool,
    /// Door het programma zelf stilgezet.
    pub(super) paused: bool,
    /// Wacht tot de videochip deze opdracht af heeft. Andere threads op dezelfde kern kunnen door.
    pub(super) chip: Option<u64>,
    /// De vraag die hij nu stelt is er een die al op de videochip gewacht heeft.
    again: bool,
    /// Wacht op een stuk bestand, met waar het antwoord staat en of dat bij een domein hoort.
    pub(super) reading: Option<(Reading, u64, bool)>,
}

pub struct Machine {
    pub mem: Memory,
    pub instructions: u64,
    /// Vertaler; `None` als de processor of het systeem hem niet aankan.
    jit: Option<Jit>,
    pub(super) threads: Vec<Option<Thread>>,
    current: usize,
    pub(super) os: Os,
    /// Naam, begin en eind van elk deel van het programma.
    pub(super) modules: Vec<(String, u64, u64)>,
    pub(super) began: Option<Instant>,
    /// Wanneer we weer kijken of er nog beelden komen, en hoeveel er toen waren.
    next_check: (Instant, u64),
    core: usize,
    turn: u64,
    next_id: u64,
    heap: u64,
    next_refresh: Instant,
    refreshes: u64,
    /// Eén op de zoveel schermverversingen laten we zien.
    show_every: u64,
    /// Adressen waartussen de programmacode staat, per module.
    text: Vec<(u64, u64)>,
    stack: u64,
    reserved: u64,
    /// Hoeveel daarvan in gebruik is.
    mapped: u64,
    next_input: Instant,
    next_sound: Instant,
    samples: u64,
    chip_slice: Duration,
    /// Tot dan zijn de threads aan de beurt, daarna weer de videochip.
    chip_rests: Instant,
    pub(super) pulse: Pulse,
}

/// Of het geluid op tijd aan de beurt kwam sinds het vorige verslag.
#[derive(Default)]
pub(super) struct Pulse {
    last: Option<Instant>,
    /// Langste tijd waarin het geluid geen beurt kreeg.
    pub(super) longest: Duration,
    /// De stap die het langst aan een stuk duurde: wat het was, en een nummer erbij.
    pub(super) slowest: (Duration, &'static str, u64),
    /// Gemengde stukjes, hoeveel daarvan in één ruk werden ingehaald, en hoe vaak er geluid verviel.
    pub(super) mixed: u32,
    pub(super) rushed: u32,
    pub(super) dropped: u32,
}

impl Pulse {
    fn step(&mut self, since: Instant, what: &'static str, number: u64) {
        let took = since.elapsed();
        if took > self.slowest.0 {
            self.slowest = (took, what, number);
        }
    }
}

/// Uitkomst van een systeemaanroep voor de thread die hem deed.
enum Flow {
    Continue,
    Switch,
    Exit,
}

fn deadline(ns: u64) -> Option<Instant> {
    if (ns as i64) < 0 { None } else { Instant::now().checked_add(Duration::from_nanos(ns)) }
}

impl Machine {
    pub(super) fn new(start: Start, sd: PathBuf, romfs: Option<Arc<dyn Source>>) -> Self {
        let mut mem = Memory::default();
        let cpu = Cpu::default();
        let now = Instant::now();
        let time_page = Arc::new(mem.new_frames(1));
        let input_pages = Arc::new(mem.new_frames(input::PAGES));
        input::setup(&mut mem, &input_pages, false);
        // Gedeelde klok: onze "steady clock" begint bij nul, de rest is verschil met de echte tijd.
        let mut clock = 0u64.to_le_bytes().to_vec();
        clock.extend(CLOCK_SOURCE);
        mem.write_frames(&time_page, 8, &clock);
        let mut context = Os::unix_time().to_le_bytes().to_vec();
        context.extend(0u64.to_le_bytes());
        context.extend(CLOCK_SOURCE);
        for at in [0x38, 0x80] {
            mem.write_frames(&time_page, at + 8, &context);
        }
        let os = Os {
            handles: HashMap::new(),
            next_handle: 0x7FFF,
            display: Display::default(),
            reader: Reader::default(),
            postponed: None,
            gpu: Gpu::default(),
            audio: Audio::default(),
            messages: Event::new(true),
            // Zo begint elk programma: het staat in beeld en krijgt de knoppen.
            queue: VecDeque::from([FOCUS_CHANGED, IN_FOREGROUND]),
            sd,
            saves: None,
            program: start.id,
            romfs,
            system: HashMap::new(),
            font: Vec::new(),
            fonts: None,
            time_page,
            input_pages,
            styles: 0x1F,
            hold_type: 0,
            docked: false,
            exit: false,
            user_waiting: true,
            fatal: None,
            started: cpu.started,
            gaps: BTreeSet::new(),
            calls: Calls::default(),
            origins: Vec::new(),
            caller: String::new(),
            slowest: Default::default(),
        };
        let mut machine = Self {
            mem,
            instructions: 0,
            jit: Jit::new(),
            threads: Vec::new(),
            current: 0,
            os,
            modules: Vec::new(),
            began: None,
            next_check: (now, 0),
            core: 0,
            turn: 0,
            next_id: 1,
            heap: 0,
            next_refresh: now + REFRESH,
            refreshes: 0,
            show_every: 1,
            text: Vec::new(),
            stack: start.stack,
            reserved: start.reserved,
            mapped: 0,
            next_input: now,
            next_sound: now,
            samples: 0,
            chip_slice: CHIP_SLICE,
            chip_rests: now,
            pulse: Pulse::default(),
        };
        assert!(machine.mem.map(MAIN_STACK, start.stack, Kind::Stack, R | W));
        let handle = machine.add_thread(CODE, 0, MAIN_STACK + start.stack, start.priority, start.core).expect("eerste thread");
        let main = machine.threads[0].as_mut().expect("eerste thread");
        main.state = State::Ready;
        main.cpu.x[1] = handle as u64;
        machine
    }

    pub(super) fn load_segment(&mut self, offset: u64, data: &[u8], size: u64, perm: u64) -> bool {
        let kind = if perm & W != 0 { Kind::CodeMutable } else { Kind::CodeStatic };
        if perm & X != 0 {
            self.text.push((CODE + offset, CODE + offset + data.len() as u64));
        }
        size == 0 || self.mem.map(CODE + offset, size, kind, perm) && self.mem.load_image(CODE + offset, data).is_ok()
    }

    pub(super) fn system(&mut self, data: HashMap<u64, Arc<dyn Source>>, font: Vec<u8>) {
        (self.os.system, self.os.font) = (data, font);
    }

    /// `dir` is de map voor opgeslagen voortgang.
    pub fn save_to(&mut self, dir: PathBuf) {
        self.os.saves = Some(dir);
    }

    fn add_thread(&mut self, entry: u64, arg: u64, sp: u64, priority: u32, core: usize) -> Option<u32> {
        let slot = self.threads.iter().position(Option::is_none).unwrap_or(self.threads.len());
        if slot >= MAX_THREADS {
            return None;
        }
        if slot == self.threads.len() {
            self.threads.push(None);
        }
        let tls = TLS_BASE + slot as u64 * PAGE;
        if !self.mem.map(tls, PAGE, Kind::ThreadLocal, R | W) {
            return None;
        }
        let this = ThreadRef { slot, id: self.next_id, done: Event::new(false) };
        self.next_id += 1;
        let mut cpu = Cpu { pc: entry, sp, tpidrro: tls, started: self.os.started, ..Default::default() };
        cpu.x[0] = arg;
        let tag = self.os.add(Object::Thread(this.clone()));
        self.threads[slot] =
            Some(Thread { cpu, this, state: State::Created, priority, core, mask: 1 << core, last_run: 0, tag, cancelled: false, paused: false, chip: None, again: false, reading: None });
        Some(tag)
    }

    /// Wat het programma vroeg en nog niet gebouwd is; voor het logboek.
    pub fn gaps(&self) -> impl Iterator<Item = &str> {
        self.os.gaps.iter().chain(&self.os.gpu.gaps).map(String::as_str)
    }

    pub fn frames(&self) -> u64 {
        self.os.display.frames
    }

    /// Beelden die op tijd kwamen, en momenten waarop er geen nieuw beeld was.
    pub fn shown(&self) -> (u64, u64) {
        (self.os.display.shown, self.os.display.missed)
    }

    /// Hoeveel stukken code er tot nu toe zijn vertaald.
    pub fn compiled(&self) -> u64 {
        self.jit.as_ref().map_or(0, |jit| jit.compiled)
    }

    /// Laat hooguit 30 of 60 beelden per seconde zien, in een vast ritme. Het programma zelf merkt
    /// er niets van: voor hem ververst het scherm altijd 60 keer, dus het speelt op de goede snelheid.
    pub fn limit_fps(&mut self, fps: u32) {
        self.show_every = if fps >= 60 { 1 } else { 2 };
    }

    /// Vertaalt de code vooraf; te doen voor `run`. Zie `Jit::prepare`.
    pub fn prepare(&mut self, mut progress: impl FnMut(f32) -> bool) {
        if let Some(jit) = &mut self.jit {
            let total = self.text.iter().map(|(a, b)| b - a).sum::<u64>().max(1) as f32;
            let (mut before, mut go) = (0, true);
            for text in self.text.clone() {
                let size = text.1 - text.0;
                jit.prepare(&mut self.mem, text.0, text, |part| {
                    go = progress((before as f32 + part * size as f32) / total);
                    go
                });
                if !go {
                    break;
                }
                before += size;
            }
        }
    }

    /// Zet de vertaler uit: veel trager, maar handig om te vergelijken.
    pub fn interpret_only(&mut self) {
        self.jit = None;
    }

    /// Hoe lang de videochip achter elkaar mag werken; voor tests en metingen.
    pub fn slice_chip(&mut self, slice: Duration) {
        self.chip_slice = slice;
    }

    /// Slaat de instructie over waarop `run` is gestopt (voor tests).
    pub fn skip_instruction(&mut self) {
        self.cpu().pc += 4;
    }

    fn cpu(&mut self) -> &mut Cpu {
        &mut self.threads[self.current].as_mut().expect("lopende thread").cpu
    }

    /// Draait tot het programma klaar is, `stop` waar wordt of er iets misgaat.
    pub fn run(&mut self, stop: &AtomicBool, host: &mut impl Host) -> Result<(), Error> {
        let now = Instant::now();
        (self.began, self.next_check) = (Some(now), (now + CHECK, 0));
        while !stop.load(Ordering::Relaxed) {
            self.timers(host)?;
            if self.os.gpu.is_busy() && Instant::now() >= self.chip_rests {
                self.run_chip();
                continue;
            }
            let Some(slot) = self.pick() else {
                if self.os.gpu.is_busy() {
                    self.run_chip();
                    continue;
                }
                if self.threads.iter().all(Option::is_none) {
                    return Ok(());
                }
                self.idle();
                continue;
            };
            self.current = slot;
            let mut budget = SLICE;
            loop {
                let began = Instant::now();
                let thread = self.threads[slot].as_mut().expect("lopende thread");
                let (done, event) = match &mut self.jit {
                    Some(jit) => jit.run(&mut thread.cpu, &mut self.mem, budget),
                    None => thread.cpu.run(&mut self.mem, budget),
                };
                self.instructions += done;
                self.pulse.step(began, "spelcode, stappen", done);
                budget = budget.saturating_sub(done);
                let flow = match event {
                    None => Flow::Switch,
                    Some(Stop::Svc(number)) => {
                        // De aanroep zelf telt mee, zodat een lus van aanroepen ook een keer wisselt.
                        budget = budget.saturating_sub(200);
                        let began = Instant::now();
                        let flow = self.svc(number, host)?;
                        self.pulse.step(began, "aanroep", number.into());
                        flow
                    }
                    Some(stop) => return Err(Error::Cpu { stop, pc: self.cpu().pc }),
                };
                if let (Some(ticket), Some(thread)) = (self.os.gpu.ticket(), &mut self.threads[slot]) {
                    thread.chip = Some(ticket);
                    budget = 0;
                }
                budget = if self.threads[slot].as_ref().is_some_and(|t| t.reading.is_some()) { 0 } else { budget };
                match flow {
                    Flow::Exit => return Ok(()),
                    Flow::Continue if budget > 0 => {}
                    _ => break,
                }
            }
            if let Some(thread) = &mut self.threads[slot] {
                // Een andere kern kan het geheugen veranderd hebben als deze weer aan de beurt is.
                thread.cpu.clear_exclusive();
            }
        }
        Ok(())
    }

    /// Zoals aan de tv: spellen tekenen scherper, en er is één losse controller. Voor het begint.
    pub fn dock(&mut self) {
        self.os.docked = true;
        input::setup(&mut self.mem, &self.os.input_pages, true);
    }

    /// Liever een voorwerp dat iets later verschijnt dan een spel dat stilvalt.
    pub fn hasty(&mut self) {
        self.os.gpu.hasty();
    }

    /// Laat de videochip een stukje werken, naast de drie kernen.
    fn run_chip(&mut self) {
        let began = Instant::now();
        self.os.gpu.step(&mut self.mem, self.chip_slice);
        self.pulse.step(began, "videochip", 0);
        self.chip_rests = Instant::now() + CPU_SLICE;
    }

    /// Gelezen stukken bestand in het geheugen zetten, hooguit een stukje per beurt.
    fn read_on(&mut self) {
        for thread in self.threads.iter_mut().flatten() {
            let Some((reading, addr, domain)) = &mut thread.reading else { continue };
            let Some(result) = reading.step(&mut self.mem) else { continue };
            if let Err(e) = result {
                // Het antwoord zei al dat het goed was; dat klopt dus niet.
                let _ = self.mem.write(*addr, &ipc::build(Err(e), domain.then_some(&[])));
            }
            thread.reading = None;
        }
    }

    /// Per kern de belangrijkste thread die verder kan; bij gelijke stand wie het langst wacht.
    fn pick(&mut self) -> Option<usize> {
        self.turn += 1;
        // Hier, en niet alleen na een beurt van de chip: een andere thread kan hem ook laten afmaken.
        for thread in self.threads.iter_mut().flatten() {
            if thread.chip.is_some_and(|ticket| self.os.gpu.is_done(ticket)) {
                thread.chip = None;
            }
        }
        self.read_on();
        for i in 1..=CORES {
            let core = (self.core + i) % CORES;
            let best = self
                .threads
                .iter()
                .enumerate()
                .filter_map(|(slot, t)| t.as_ref().map(|t| (slot, t)))
                .filter(|(_, t)| t.core == core && !t.paused && t.chip.is_none() && t.reading.is_none() && matches!(t.state, State::Ready))
                .min_by_key(|(_, t)| (t.priority, t.last_run))
                .map(|(slot, _)| slot);
            if let Some(slot) = best {
                self.core = core;
                self.threads[slot].as_mut().expect("gekozen thread").last_run = self.turn;
                return Some(slot);
            }
        }
        None
    }

    /// Niemand kan verder: wacht tot de eerstvolgende gebeurtenis.
    fn idle(&mut self) {
        let first = self
            .threads
            .iter()
            .flatten()
            .filter_map(|t| if let State::Waiting { until, .. } = t.state { until } else { None })
            .chain([self.next_refresh, self.next_input])
            .chain(self.os.audio.active().then_some(self.next_sound))
            // Een beeld of een stuk bestand dat bijna klaar is: kijk vlot weer.
            .chain((self.os.display.waiting() || self.threads.iter().flatten().any(|t| t.reading.is_some())).then(|| Instant::now() + Duration::from_millis(1)))
            .min()
            .expect("altijd een schermverversing");
        let began = Instant::now();
        std::thread::sleep(first.saturating_duration_since(began));
        self.pulse.step(began, "niets te doen", 0);
    }

    /// Schermverversing, invoer, en threads waarvan het wachten voorbij is.
    fn timers(&mut self, host: &mut impl Host) -> Result<(), Error> {
        let now = Instant::now();
        if let Some(last) = self.pulse.last.replace(now) {
            self.pulse.longest = self.pulse.longest.max(now - last);
        }
        if now >= self.next_check.0 {
            host.report(self.report(), self.frames() == self.next_check.1);
            self.next_check = (now + CHECK, self.frames());
            self.pulse.step(now, "verslag", 0);
        }
        if now >= self.next_input {
            self.next_input = now + INPUT;
            input::update(&mut self.mem, &self.os.input_pages, self.samples, &host.pad(), self.os.docked);
            self.samples += 1;
        }
        if now >= self.next_sound {
            // Was de kern even druk, dan halen we het geluid in. Was er een pauze, dan niet.
            if now - self.next_sound > MAX_SOUND_LAG {
                self.next_sound = now;
                self.pulse.dropped += 1;
            }
            let (mut first, began) = (true, Instant::now());
            while now >= self.next_sound {
                self.next_sound += audio::PERIOD;
                self.pulse.mixed += 1;
                self.pulse.rushed += u32::from(!std::mem::take(&mut first));
                if let Some(chunk) = self.os.audio.next(&mut self.mem) {
                    host.sound(&chunk);
                }
            }
            self.pulse.step(began, "geluid", 0);
        }
        let began = Instant::now();
        let ready = if now < self.next_refresh {
            self.os.display.arrived(&mut self.mem, &mut self.os.gpu)
        } else {
            // Achterstand niet inhalen, wel in hetzelfde ritme blijven.
            let refresh = Duration::from_nanos((REFRESH.as_nanos() as i64 * (1_000_000 + host.drift() as i64) / 1_000_000) as u64);
            let passed = (now - self.next_refresh).as_nanos() / refresh.as_nanos() + 1;
            self.next_refresh += refresh * passed as u32;
            let before = self.refreshes / self.show_every;
            self.refreshes += passed as u64;
            let due = self.refreshes / self.show_every - before;
            self.os.display.refresh(&mut self.mem, &mut self.os.gpu, due)
        };
        match ready {
            Some(Ok(frame)) => {
                host.frame(frame);
                // Stond het spel op pauze, dan is dat geen achterstand.
                if now.elapsed() > Duration::from_millis(200) {
                    self.next_refresh = Instant::now() + REFRESH;
                }
            }
            Some(Err(e)) => return Err(Error::Display(e)),
            None => {}
        }
        self.pulse.step(began, "beeld tonen", 0);
        for slot in 0..self.threads.len() {
            let Some(thread) = &mut self.threads[slot] else { continue };
            let State::Waiting { on, until } = &thread.state else { continue };
            let expired = until.is_some_and(|t| now >= t);
            match on {
                Wait::Objects(objects) => {
                    if let Some(i) = objects.iter().position(|o| o.signal().is_some_and(Event::is_set)) {
                        thread.cpu.x[1] = i as u64;
                        self.wake(slot, code::OK);
                    } else if expired {
                        self.wake(slot, code::TIMED_OUT);
                    }
                }
                Wait::Sleep if expired => self.wake(slot, code::OK),
                _ if expired => self.wake(slot, code::TIMED_OUT),
                _ => {}
            }
        }
        Ok(())
    }

    fn wake(&mut self, slot: usize, result: u32) {
        if let Some(thread) = &mut self.threads[slot] {
            thread.cpu.x[0] = result as u64;
            thread.state = State::Ready;
        }
    }

    fn wait(&mut self, on: Wait, until: Option<Instant>) -> Flow {
        self.threads[self.current].as_mut().expect("lopende thread").state = State::Waiting { on, until };
        Flow::Switch
    }

    /// Wachtenden die voldoen, de belangrijkste eerst.
    fn waiters(&self, test: impl Fn(&Wait) -> bool) -> Vec<usize> {
        let mut found: Vec<_> = (0..self.threads.len())
            .filter_map(|i| self.threads[i].as_ref().map(|t| (i, t)))
            .filter(|(_, t)| matches!(&t.state, State::Waiting { on, .. } if test(on)))
            .map(|(i, t)| (t.priority, t.last_run, i))
            .collect();
        found.sort();
        found.into_iter().map(|(.., i)| i).collect()
    }

    /// Geeft het slot aan de volgende wachtende, of maakt het vrij.
    fn unlock(&mut self, addr: u64) -> Result<(), Fault> {
        let waiting = self.waiters(|w| matches!(w, Wait::Lock { addr: a } if *a == addr));
        let owner = match waiting.first() {
            Some(&slot) => {
                let tag = self.threads[slot].as_ref().map_or(0, |t| t.tag);
                self.wake(slot, code::OK);
                tag | if waiting.len() > 1 { WAITERS } else { 0 }
            }
            None => 0,
        };
        self.mem.write_u32(addr, owner)
    }

    /// Een wachtende op een conditie krijgt het slot, of gaat daarvoor in de rij staan.
    fn relock(&mut self, slot: usize, addr: u64) -> Result<(), Fault> {
        let tag = self.threads[slot].as_ref().map_or(0, |t| t.tag);
        match self.mem.read_u32(addr)? {
            0 => {
                self.mem.write_u32(addr, tag)?;
                self.wake(slot, code::OK);
            }
            owner => {
                self.mem.write_u32(addr, owner | WAITERS)?;
                if let Some(thread) = &mut self.threads[slot] {
                    thread.state = State::Waiting { on: Wait::Lock { addr }, until: None };
                }
            }
        }
        Ok(())
    }

    fn object(&self, handle: u32) -> Option<Object> {
        if handle == CURRENT_THREAD {
            return self.threads[self.current].as_ref().map(|t| Object::Thread(t.this.clone()));
        }
        self.os.handles.get(&handle).cloned()
    }

    fn thread(&mut self, handle: u32) -> Option<&mut Thread> {
        let Some(Object::Thread(this)) = self.object(handle) else { return None };
        self.threads[this.slot].as_mut().filter(|t| t.this.id == this.id)
    }

    fn svc(&mut self, number: u16, host: &mut impl Host) -> Result<Flow, Error> {
        let pc = self.cpu().pc - 4;
        self.dispatch(number, host).unwrap_or_else(|f| Err(Error::Cpu { stop: f.into(), pc })).map_err(|e| match e {
            Error::Svc { number, .. } => Error::Svc { number, pc },
            e => e,
        })
    }

    /// Voert de aanroep uit. De buitenste fout is ongeldig geheugen van het programma.
    fn dispatch(&mut self, number: u16, host: &mut impl Host) -> Result<Result<Flow, Error>, Fault> {
        use code::*;
        let x: [u64; 8] = self.cpu().x[..8].try_into().unwrap();
        let handle = |v: u64| v as u32;
        let page = |v: u64| v.is_multiple_of(PAGE);
        let mut second = None;
        let result = match number {
            0x01 => {
                // SetHeapSize
                if !x[1].is_multiple_of(0x20_0000) || x[1] > HEAP_REGION.1 {
                    INVALID_SIZE
                } else if x[1] > TOTAL_MEMORY {
                    OUT_OF_RESOURCE
                } else {
                    let (base, old, new) = (HEAP_REGION.0, self.heap, x[1]);
                    if new < old {
                        self.mem.unmap(base + new, old - new, true);
                    } else if new > old && !self.mem.map(base + old, new - old, Kind::Heap, R | W) {
                        return Ok(self.finish(INVALID_MEMORY_STATE, None));
                    }
                    self.heap = new;
                    second = Some(base);
                    OK
                }
            }
            0x02 => match x[2] {
                // SetMemoryPermission
                0 | 1 | 3 if page(x[0]) && page(x[1]) => {
                    if self.mem.protect(x[0], x[1], x[2]) { OK } else { INVALID_MEMORY_STATE }
                }
                0 | 1 | 3 => INVALID_ADDRESS,
                _ => 0xD801,
            },
            0x03 => if self.mem.set_attr(x[0], x[1], x[2], x[3]) { OK } else { INVALID_MEMORY_STATE },
            0x04 => {
                // MapMemory: het geheugen verhuist naar een nieuw adres, het oude wordt ontoegankelijk
                let (dst, src, size) = (x[0], x[1], x[2]);
                match self.mem.frames(src, size) {
                    Some(frames) if self.mem.map_frames(dst, &frames, Kind::Stack, R | W) => {
                        self.mem.protect(src, size, 0);
                        OK
                    }
                    _ => INVALID_MEMORY_STATE,
                }
            }
            0x05 => {
                let (dst, src, size) = (x[0], x[1], x[2]);
                if self.mem.is_mapped(dst, size) && self.mem.is_mapped(src, size) {
                    self.mem.unmap(dst, size, false);
                    self.mem.protect(src, size, R | W);
                    OK
                } else {
                    INVALID_MEMORY_STATE
                }
            }
            0x06 => {
                // QueryMemory
                let i = self.mem.query(x[2]);
                let mut out = [i.addr, i.size].map(u64::to_le_bytes).concat();
                out.extend([i.kind as u32, i.attr as u32, i.perm as u32, 0, 0, 0].map(u32::to_le_bytes).concat());
                self.mem.write(x[0], &out)?;
                second = Some(0);
                OK
            }
            0x07 => return Ok(Ok(Flow::Exit)),
            0x08 => {
                // CreateThread(ingang, argument, stapel, belang, kern)
                let core = if x[5] as i32 == -2 { 0 } else { x[5] as u32 as usize };
                if core >= CORES || x[4] > 0x3F {
                    INVALID_COMBINATION
                } else {
                    match self.add_thread(x[1], x[2], x[3], x[4] as u32, core) {
                        Some(new) => {
                            second = Some(new as u64);
                            OK
                        }
                        None => OUT_OF_RESOURCE,
                    }
                }
            }
            0x09 => match self.thread(handle(x[0])) {
                Some(t) if matches!(t.state, State::Created) => {
                    t.state = State::Ready;
                    OK
                }
                Some(_) => INVALID_STATE,
                None => INVALID_HANDLE,
            },
            0x0A => {
                // ExitThread
                let slot = self.current;
                if let Some(thread) = self.threads[slot].take() {
                    thread.this.done.set(true);
                    self.mem.unmap(TLS_BASE + slot as u64 * PAGE, PAGE, true);
                }
                return Ok(Ok(Flow::Switch));
            }
            0x0B => {
                // SleepThread; nul en negatief betekenen: laat een ander even voorgaan
                if x[0] as i64 <= 0 {
                    return Ok(Ok(Flow::Switch));
                }
                return Ok(Ok(self.wait(Wait::Sleep, deadline(x[0]))));
            }
            0x0C => match self.thread(handle(x[1])) {
                Some(t) => {
                    second = Some(t.priority as u64);
                    OK
                }
                None => INVALID_HANDLE,
            },
            0x0D => match self.thread(handle(x[0])) {
                Some(_) if x[1] > 0x3F => 0xE001,
                Some(t) => {
                    t.priority = x[1] as u32;
                    OK
                }
                None => INVALID_HANDLE,
            },
            0x0E => match self.thread(handle(x[2])) {
                Some(t) => {
                    let (core, mask) = (t.core as u64, t.mask);
                    self.cpu().x[2] = mask;
                    second = Some(core);
                    OK
                }
                None => INVALID_HANDLE,
            },
            0x0F => {
                let mask = x[2] & CORE_MASK;
                match self.thread(handle(x[0])) {
                    Some(t) => {
                        let ideal = x[1] as i32;
                        if ideal >= 0 && (ideal as usize) < CORES {
                            t.core = ideal as usize;
                        } else if mask != 0 && mask >> t.core & 1 == 0 {
                            t.core = mask.trailing_zeros() as usize;
                        }
                        t.mask = if mask == 0 { 1 << t.core } else { mask };
                        OK
                    }
                    None => INVALID_HANDLE,
                }
            }
            0x10 => {
                let core = self.threads[self.current].as_ref().map_or(0, |t| t.core);
                self.cpu().x[0] = core as u64;
                return Ok(Ok(Flow::Continue));
            }
            0x11 | 0x12 | 0x17 => match self.object(handle(x[0])) {
                // SignalEvent, ClearEvent, ResetSignal
                Some(Object::Event(e)) => {
                    if number == 0x17 && !e.is_set() {
                        INVALID_STATE
                    } else {
                        e.set(number == 0x11);
                        OK
                    }
                }
                Some(Object::Thread(t)) if number == 0x17 => if t.done.is_set() { OK } else { INVALID_STATE },
                _ => INVALID_HANDLE,
            },
            0x13 => match self.object(handle(x[0])) {
                // MapSharedMemory
                Some(Object::Shared(frames)) if frames.len() as u64 * PAGE == x[2] => {
                    if self.mem.map_frames(x[1], &frames, Kind::Shared, x[3] & (R | W)) { OK } else { INVALID_MEMORY_STATE }
                }
                Some(Object::Shared(_)) => INVALID_SIZE,
                _ => INVALID_HANDLE,
            },
            0x14 => {
                self.mem.unmap(x[1], x[2], false);
                OK
            }
            0x15 => {
                // CreateTransferMemory
                if !self.mem.is_mapped(x[1], x[2]) {
                    INVALID_MEMORY_STATE
                } else {
                    second = Some(self.os.add(Object::Transfer { addr: x[1], size: x[2] }) as u64);
                    OK
                }
            }
            0x51 => match self.object(handle(x[0])) {
                Some(Object::Transfer { addr, size }) if size == x[2] => match self.mem.frames(addr, size) {
                    Some(frames) if self.mem.map_frames(x[1], &frames, Kind::Transfer, R | W) => OK,
                    _ => INVALID_MEMORY_STATE,
                },
                _ => INVALID_HANDLE,
            },
            0x52 => {
                self.mem.unmap(x[1], x[2], false);
                OK
            }
            0x16 => match self.os.handles.remove(&handle(x[0])) {
                Some(_) => OK,
                None => INVALID_HANDLE,
            },
            0x18 => {
                // WaitSynchronization
                let count = x[2] as u32;
                if count > 0x40 {
                    OUT_OF_RANGE
                } else {
                    let mut objects = Vec::new();
                    for i in 0..count as u64 {
                        let h = self.mem.read_u32(x[1] + i * 4)?;
                        match self.object(h) {
                            Some(o) => objects.push(o),
                            None => return Ok(self.finish(INVALID_HANDLE, None)),
                        }
                    }
                    let me = self.threads[self.current].as_mut().expect("lopende thread");
                    if let Some(i) = objects.iter().position(|o| o.signal().is_some_and(Event::is_set)) {
                        second = Some(i as u64);
                        OK
                    } else if std::mem::take(&mut me.cancelled) {
                        CANCELLED
                    } else if x[3] == 0 {
                        TIMED_OUT
                    } else {
                        return Ok(Ok(self.wait(Wait::Objects(objects), deadline(x[3]))));
                    }
                }
            }
            0x19 => {
                // CancelSynchronization
                let Some(t) = self.thread(handle(x[0])) else { return Ok(self.finish(INVALID_HANDLE, None)) };
                let slot = t.this.slot;
                if matches!(t.state, State::Waiting { on: Wait::Objects(_), .. }) {
                    self.wake(slot, CANCELLED);
                } else {
                    t.cancelled = true;
                }
                OK
            }
            0x1A => {
                // ArbitrateLock(eigenaar, slot, ik)
                if self.mem.read_u32(x[1])? != x[0] as u32 | WAITERS {
                    OK
                } else if self.object(handle(x[0])).is_none() {
                    INVALID_HANDLE
                } else {
                    self.threads[self.current].as_mut().expect("lopende thread").tag = x[2] as u32;
                    return Ok(Ok(self.wait(Wait::Lock { addr: x[1] }, None)));
                }
            }
            0x1B => {
                self.unlock(x[0])?;
                OK
            }
            0x1C => {
                // WaitProcessWideKeyAtomic(slot, conditie, ik, tijd)
                self.threads[self.current].as_mut().expect("lopende thread").tag = x[2] as u32;
                self.mem.write_u32(x[1], 1)?;
                self.unlock(x[0])?;
                if x[3] == 0 {
                    TIMED_OUT
                } else {
                    return Ok(Ok(self.wait(Wait::Condition { key: x[1], lock: x[0] }, deadline(x[3]))));
                }
            }
            0x1D => {
                // SignalProcessWideKey
                let waiting = self.waiters(|w| matches!(w, Wait::Condition { key, .. } if *key == x[0]));
                let count = if x[1] as i32 <= 0 { usize::MAX } else { x[1] as u32 as usize };
                for &slot in waiting.iter().take(count) {
                    let Some(Thread { state: State::Waiting { on: Wait::Condition { lock, .. }, .. }, .. }) = self.threads[slot] else { continue };
                    self.relock(slot, lock)?;
                }
                if waiting.len() <= count {
                    self.mem.write_u32(x[0], 0)?;
                }
                return Ok(Ok(Flow::Continue)); // geen uitkomst
            }
            0x1E => {
                let ticks = self.cpu().ticks();
                self.cpu().x[0] = ticks;
                return Ok(Ok(Flow::Continue));
            }
            0x1F => {
                // ConnectToNamedPort
                let mut name = [0; 12];
                self.mem.read_into(x[1], &mut name)?;
                if name.starts_with(b"sm:\0") {
                    second = Some(self.os.session(Service::Sm) as u64);
                    OK
                } else {
                    NOT_FOUND
                }
            }
            0x21 => {
                let tls = self.cpu().tpidrro;
                match self.send(tls, handle(x[0]))? {
                    Some(result) => result,
                    None => return Ok(Ok(Flow::Switch)),
                }
            }
            0x22 => match self.send(x[0], handle(x[2]))? {
                Some(result) => result,
                None => return Ok(Ok(Flow::Switch)),
            },
            0x24 => {
                second = Some(PROCESS_ID);
                if handle(x[1]) == CURRENT_PROCESS || self.object(handle(x[1])).is_some() { OK } else { INVALID_HANDLE }
            }
            0x25 => match self.thread(handle(x[1])) {
                Some(t) => {
                    second = Some(t.this.id);
                    OK
                }
                None => INVALID_HANDLE,
            },
            0x26 => {
                // Met de hoogste bit aan is het alleen een melding
                if x[0] & 0x8000_0000 != 0 {
                    OK
                } else {
                    if x[2] == 4 {
                        let code = self.mem.read_u32(x[1]).unwrap_or(0);
                        self.os.calls.say(&format!("\nFoutcode bij het stoppen: {code:#x}\n"));
                    }
                    return Ok(Err(Error::Break(x[0])));
                }
            }
            0x27 => {
                let text = self.mem.bytes(x[0], x[1])?;
                host.text(&text);
                OK
            }
            0x29 => match self.info(x[1] as u32, x[3]) {
                Ok(value) => {
                    second = Some(value);
                    OK
                }
                Err(e) => e,
            },
            0x2A | 0x2B => OK, // caches bestaan hier niet
            0x2C => {
                // MapPhysicalMemory
                let end = x[0].checked_add(x[1]);
                if !page(x[0]) || !page(x[1]) || end.is_none_or(|e| x[0] < ALIAS_REGION.0 || e > ALIAS_REGION.0 + ALIAS_REGION.1) {
                    INVALID_MEMORY_RANGE
                } else {
                    for at in (x[0]..x[0] + x[1]).step_by(PAGE as usize) {
                        // Wat er al stond blijft staan.
                        self.mapped += if self.mem.map(at, PAGE, Kind::Heap, R | W) { PAGE } else { 0 };
                    }
                    OK
                }
            }
            0x2D => {
                // UnmapPhysicalMemory; tel alleen wat er echt stond
                let inside = x[0] >= ALIAS_REGION.0 && x[0].checked_add(x[1]).is_some_and(|e| e <= ALIAS_REGION.0 + ALIAS_REGION.1);
                if !inside || !page(x[0]) || !page(x[1]) {
                    return Ok(self.finish(INVALID_MEMORY_RANGE, None));
                }
                let there = (x[0]..x[0] + x[1]).step_by(PAGE as usize).filter(|at| self.mem.is_mapped(*at, PAGE)).count() as u64;
                self.mapped = self.mapped.saturating_sub(there * PAGE);
                self.mem.unmap(x[0], x[1], true);
                OK
            }
            0x32 => match self.thread(handle(x[0])) {
                // SetThreadActivity
                Some(_) if x[1] as u32 > 1 => INVALID_ENUM,
                Some(t) if t.paused == (x[1] as u32 == 1) => INVALID_STATE,
                Some(t) => {
                    t.paused = x[1] as u32 == 1;
                    OK
                }
                None => INVALID_HANDLE,
            },
            0x36 => OK, // kernen wisselen hier alleen op vaste momenten
            0x34 => {
                // WaitForAddress(adres, soort, waarde, tijd)
                let value = self.mem.read_u32(x[0])? as i32;
                let want = x[2] as i32;
                let waits = match x[1] as u32 {
                    0 => value < want,
                    1 => {
                        if value < want {
                            self.mem.write_u32(x[0], value.wrapping_sub(1) as u32)?;
                        }
                        value < want
                    }
                    2 => value == want,
                    _ => return Ok(self.finish(INVALID_ENUM, None)),
                };
                if !waits {
                    INVALID_STATE
                } else if x[3] == 0 {
                    TIMED_OUT
                } else {
                    return Ok(Ok(self.wait(Wait::Address(x[0]), deadline(x[3]))));
                }
            }
            0x35 => {
                // SignalToAddress(adres, soort, waarde, aantal)
                let waiting = self.waiters(|w| matches!(w, Wait::Address(a) if *a == x[0]));
                let count = if x[3] as i32 <= 0 { usize::MAX } else { x[3] as u32 as usize };
                let want = x[2] as i32;
                let new = match x[1] as u32 {
                    0 => None,
                    1 => Some(want.wrapping_add(1)),
                    2 if waiting.is_empty() => Some(want.wrapping_add(1)),
                    2 if x[3] as i32 <= 0 => Some(want.wrapping_sub(2)),
                    2 if waiting.len() <= count => Some(want.wrapping_sub(1)),
                    2 => Some(want),
                    _ => return Ok(self.finish(INVALID_ENUM, None)),
                };
                if let Some(new) = new {
                    if self.mem.read_u32(x[0])? as i32 != want {
                        return Ok(self.finish(INVALID_STATE, None));
                    }
                    self.mem.write_u32(x[0], new as u32)?;
                }
                for &slot in waiting.iter().take(count) {
                    self.wake(slot, OK);
                }
                OK
            }
            0x45 => {
                // CreateEvent: schrijf- en leeskant van hetzelfde sein
                let event = Event::new(false);
                let read = self.os.event(&event);
                self.cpu().x[2] = read as u64;
                second = Some(self.os.event(&event) as u64);
                OK
            }
            _ => return Ok(Err(Error::Svc { number, pc: 0 })),
        };
        // Wachttijd voorbij en onderbroken horen bij normaal gebruik.
        if !matches!(result, OK | TIMED_OUT | CANCELLED) {
            self.os.calls.add(format!("systeemaanroep {number:#04x}"), result);
        }
        Ok(self.finish(result, second))
    }

    fn finish(&mut self, result: u32, second: Option<u64>) -> Result<Flow, Error> {
        if let Some(code) = self.os.fatal {
            return Err(Error::Break(code as u64));
        }
        if self.os.exit {
            return Ok(Flow::Exit);
        }
        let cpu = self.cpu();
        cpu.x[0] = result as u64;
        if let Some(v) = second {
            cpu.x[1] = v;
        }
        Ok(Flow::Continue)
    }

    fn info(&mut self, kind: u32, sub: u64) -> Result<u64, u32> {
        let used = self.heap + self.stack + 0x100_0000;
        Ok(match kind {
            0 => CORE_MASK,
            1 => u64::MAX,
            2 => ALIAS_REGION.0,
            3 => ALIAS_REGION.1,
            4 => HEAP_REGION.0,
            5 => HEAP_REGION.1,
            6 | 21 => TOTAL_MEMORY,
            7 | 22 => used.min(TOTAL_MEMORY),
            8 | 10 | 20 => 0,
            11 => {
                // Willekeur per start, aangevuld met welk van de vier getallen gevraagd wordt
                use std::hash::{BuildHasher, RandomState};
                RandomState::new().hash_one(sub)
            }
            12 => CODE,
            13 => mem::LIMIT - CODE,
            14 => STACK_REGION.0,
            15 => STACK_REGION.1,
            16 => self.reserved,
            17 => self.mapped.min(self.reserved),
            28 => 0,
            18 => self.os.program,
            23 => 1,
            24 => (MAX_THREADS - self.threads.iter().flatten().count()) as u64,
            25 | 0xF000_0002 => self.cpu().ticks(),
            _ => return Err(code::INVALID_ENUM),
        })
    }

    /// SendSyncRequest: het bericht staat op `addr`, het antwoord komt op dezelfde plek.
    /// Geeft niets als de thread straks dezelfde vraag opnieuw moet stellen.
    fn send(&mut self, addr: u64, handle: u32) -> Result<Option<u32>, Fault> {
        let Some(Object::Session(session)) = self.object(handle) else { return Ok(Some(code::INVALID_HANDLE)) };
        let waited = std::mem::take(&mut self.threads[self.current].as_mut().expect("lopende thread").again);
        self.os.gpu.excuse(waited);
        let raw = self.mem.bytes(addr, ipc::MESSAGE as u64)?;
        let Some(message) = ipc::parse(&raw) else { return Ok(Some(code::INVALID_COMBINATION)) };
        let (os, mem) = (&mut self.os, &mut self.mem);
        const NO_OBJECT: u32 = 0x1_AC0A;
        let mut guard = session.lock().unwrap();
        let domain = matches!(message, Message::Domain { .. });
        let answer = match message {
            Message::Close => return Ok(Some(code::OK)),
            Message::Control(req) => {
                let reply = match req.id {
                    0 => {
                        let service = guard.service.clone();
                        let domain = guard.domain.get_or_insert_with(|| vec![Some(service)]);
                        debug_assert!(!domain.is_empty());
                        Ok(Reply::u32(1))
                    }
                    1 => {
                        let index = (req.u32(0) as usize).wrapping_sub(1);
                        match guard.domain.as_ref().and_then(|d| d.get(index).cloned().flatten()) {
                            Some(service) => Ok(Reply { moved: vec![os.session(service)], ..Reply::default() }),
                            None => Err(NO_OBJECT),
                        }
                    }
                    2 | 4 => {
                        let copy = os.add(Object::Session(session.clone()));
                        Ok(Reply { moved: vec![copy], ..Reply::default() })
                    }
                    3 => Ok(Reply::data(&services::POINTER_BUFFER.to_le_bytes())),
                    _ => Err(NO_OBJECT),
                };
                ipc::build(reply, None)
            }
            Message::Request(req) => {
                let service = guard.service.clone();
                let mut reply = os.ask(&service, mem, &req);
                if let Ok(reply) = &mut reply {
                    for service in std::mem::take(&mut reply.services) {
                        reply.moved.push(os.session(service));
                    }
                }
                ipc::build(reply, None)
            }
            Message::Domain { object, request } => {
                let index = (object as usize).wrapping_sub(1);
                let service = guard.domain.as_ref().and_then(|d| d.get(index).cloned().flatten());
                let mut reply = match service {
                    Some(service) => os.ask(&service, mem, &request),
                    None => Err(NO_OBJECT),
                };
                let mut objects = Vec::new();
                if let (Ok(reply), Some(domain)) = (&mut reply, &mut guard.domain) {
                    for service in std::mem::take(&mut reply.services) {
                        let at = domain.iter().position(Option::is_none).unwrap_or_else(|| {
                            domain.push(None);
                            domain.len() - 1
                        });
                        domain[at] = Some(service);
                        objects.push(at as u32 + 1);
                    }
                }
                ipc::build(reply, Some(&objects))
            }
            Message::DomainClose(object) => {
                if let Some(slot) = guard.domain.as_mut().and_then(|d| d.get_mut((object as usize).wrapping_sub(1))) {
                    *slot = None;
                }
                ipc::build(Ok(Reply::default()), Some(&[]))
            }
        };
        if let Some(ticket) = self.os.postponed.take() {
            let thread = self.threads[self.current].as_mut().expect("lopende thread");
            (thread.chip, thread.again) = (Some(ticket), true);
            // Terug naar de aanroep zelf; het bericht staat er nog.
            thread.cpu.pc -= 4;
            return Ok(None);
        }
        self.mem.write(addr, &answer)?;
        if let Some(reading) = self.os.reader.started.take() {
            self.threads[self.current].as_mut().expect("lopende thread").reading = Some((reading, addr, domain));
        }
        Ok(Some(code::OK))
    }
}

/// Rechten van de drie delen van een programma: code, vaste gegevens en gegevens.
pub(super) const SEGMENTS: [u64; 3] = [R | X, R, R | W];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_the_chip_always_ends() {
        let mut machine = Machine::new(Start::default(), std::env::temp_dir().join("bestaat-niet"), None);
        let first = machine.pick();
        assert!(first.is_some());
        let wait = |machine: &mut Machine, ticket| machine.threads[first.unwrap()].as_mut().unwrap().chip = Some(ticket);
        wait(&mut machine, 1);
        assert_eq!(machine.pick(), None, "opdracht 1 is nog niet af");
        // Opdracht 0 is al af, zonder dat de chip via deze thread een beurt kreeg.
        wait(&mut machine, 0);
        assert!(!machine.os.gpu.is_busy());
        assert_eq!(machine.pick(), first);
    }
}
