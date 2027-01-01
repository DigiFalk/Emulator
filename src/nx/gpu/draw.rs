//! Zet de stand van de registers om in tekenopdrachten voor de videokaart.

use super::channel::{ConstBuffer, Draw, Engine3d, Regs};
use super::formats::{self, Format, Kind, Number};
use super::images::{hash, unpacked, Images, View};
use super::pipelines::Improver;
use super::shader::{self, Options, Stage, CONST_SLOTS, HANDLES, STAGE_BINDINGS, STORAGE_FIRST};
use super::texture::Layout;
use super::textures::{self, compare};
use super::trail::Trail;
use super::vulkan::{Buffer, Garbage, Result, Vulkan};
use super::work::{Kind as Did, Work};
use super::Space;
use crate::nx::mem::Memory;
use ash::vk;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

type Gaps = BTreeSet<String>;

fn missing(gaps: &mut Gaps, what: impl AsRef<str>) {
    if gaps.len() < 200 {
        gaps.insert(format!("videochip: {}", what.as_ref()));
    }
}

/// Wat een tekenopdracht tegenhoudt: iets dat nog niet kan, of een fout van de videokaart.
enum Stop {
    /// Er valt niets te tekenen; met de reden, voor het verslag.
    Skip(&'static str),
    Gap(String),
    Card(vk::Result),
}
impl From<vk::Result> for Stop {
    fn from(e: vk::Result) -> Self {
        Stop::Card(e)
    }
}
impl From<String> for Stop {
    fn from(e: String) -> Self {
        Stop::Gap(e)
    }
}
impl From<&str> for Stop {
    fn from(e: &str) -> Self {
        Stop::Gap(e.into())
    }
}
type Go<T> = std::result::Result<T, Stop>;

#[derive(Default)]
enum State {
    #[default]
    Untried,
    Broken,
    Ready(Box<Painter>),
}

/// Het tekenende deel. Vulkan wordt pas gestart als er echt iets te tekenen valt.
/// Laagste en hoogste hoekpunt en het aantal nummers.
type Range = (u32, u32, u32);

#[derive(Default)]
pub struct Renderer {
    state: State,
    pub work: Work,
}

impl Renderer {
    fn with(&mut self, gaps: &mut Gaps, f: impl FnOnce(&mut Painter, &mut Gaps, &mut Work) -> Go<()>) {
        if let State::Untried = self.state {
            self.state = match Vulkan::new() {
                Ok(vk) => {
                    self.work.card = vk.name.clone();
                    State::Ready(Box::new(Painter::new(vk)))
                }
                Err(why) => {
                    missing(gaps, format!("3D-beeld kan niet, want {why}"));
                    self.work.card = format!("geen ({why})");
                    State::Broken
                }
            };
        }
        let State::Ready(painter) = &mut self.state else { return self.work.lost("geen videokaart") };
        match f(painter, gaps, &mut self.work) {
            Ok(()) => {}
            Err(Stop::Skip(why)) => self.work.lost(why),
            Err(Stop::Gap(what)) => {
                self.work.lost(&what);
                missing(gaps, what);
            }
            Err(Stop::Card(e)) => {
                self.work.lost(&format!("fout van de videokaart: {e}"));
                missing(gaps, format!("de videokaart gaf een fout: {e}"));
                if matches!(e, vk::Result::ERROR_DEVICE_LOST | vk::Result::TIMEOUT) {
                    self.state = State::Broken;
                }
            }
        }
    }

    /// Zorgt dat het geheugen klopt voordat iets anders dan de videokaart het leest.
    pub fn waited(&self) -> Duration {
        if let State::Ready(p) = &self.state { p.vk.waited.take() } else { Duration::ZERO }
    }

    /// Plaatjes uit het geheugen en vertaalde shaders: hoeveel, en hoe lang dat duurde.
    pub fn prepared(&mut self) -> [(u32, Duration); 2] {
        if let State::Ready(p) = &mut self.state { [std::mem::take(&mut p.images.loaded), p.translated.take()] } else { Default::default() }
    }

    /// Hoe vaak een beeld sinds de vorige keer langs het geheugen moest.
    pub fn converted(&mut self) -> u32 {
        if let State::Ready(p) = &mut self.state { std::mem::take(&mut p.images.converted) } else { 0 }
    }

    /// Een regel in de lijst bij de tussenbeelden, als die gemaakt wordt.
    pub fn note(&mut self, line: impl FnOnce() -> String) {
        if let State::Ready(p) = &mut self.state {
            p.trail.note(line);
        }
    }

    /// Zie `Images::overwritten`.
    pub fn overwritten(&mut self, mem: &mut Memory, cpu: u64, len: u64) {
        if let State::Ready(p) = &mut self.state {
            p.images.overwritten(mem, cpu, len);
        }
    }

    pub fn settle(&mut self, mem: &mut Memory, cpu: u64, len: u64) {
        if let State::Ready(p) = &mut self.state {
            let _ = p.images.settle(&mut p.vk, mem, cpu, len);
        }
    }

    pub fn clear(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, engine: &Engine3d, value: u32) {
        self.with(gaps, |p, gaps, work| p.clear(mem, space, gaps, work, engine, value));
    }
    pub fn draw(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, engine: &Engine3d, draw: Draw) {
        self.with(gaps, |p, gaps, work| p.draw(mem, space, gaps, work, engine, draw));
    }
    /// Start een rekenprogramma; `job` is de opdracht zoals die in het geheugen staat.
    pub fn compute(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, regs: &Regs, job: &[u32; 64]) {
        self.with(gaps, |p, gaps, work| p.compute(mem, space, gaps, work, regs, job));
    }
    pub fn blit(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, regs: &Regs) {
        self.with(gaps, |p, _, work| p.blit(mem, space, work, regs));
    }

    pub fn present(&mut self, mem: &mut Memory, cpu: u64) {
        let mut drawn = false;
        if let State::Ready(p) = &mut self.state {
            drawn = p.images.drawn_at(cpu).is_some();
            if let Err(e) = p.present(mem, cpu) {
                self.work.lost(&format!("beeld tonen: {e}"));
            }
        }
        self.work.presented(cpu, drawn);
    }
    /// Of `picture` meteen antwoord geeft, zonder op de videokaart te wachten.
    pub fn finished(&self, cpu: u64) -> bool {
        let State::Ready(p) = &self.state else { return true };
        p.shots.iter().find(|s| s.cpu == cpu).is_none_or(|s| p.vk.passed(s.serial))
    }

    pub fn picture(&mut self, cpu: u64) -> Option<(usize, usize, Vec<u8>)> {
        match &mut self.state {
            State::Ready(p) => p.picture(cpu),
            _ => None,
        }
    }
}

/// Een shader uit het geheugen, één keer bekeken.
struct Program {
    header: [u32; shader::HEADER],
    code: Vec<u8>,
    /// Waar in `code` de eerste instructie staat.
    start: usize,
    info: std::result::Result<shader::Info, String>,
    modules: std::cell::RefCell<HashMap<Options, vk::ShaderModule>>,
}

struct Place {
    program: Rc<Program>,
    stamp: u32,
    seen: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Blend {
    on: bool,
    color: [u32; 3],
    alpha: [u32; 3],
    mask: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PipelineKey {
    shaders: [vk::ShaderModule; 2],
    layout: vk::PipelineLayout,
    /// (ingang, formaat, buffer, plek)
    inputs: Vec<(u32, vk::Format, u32, u32)>,
    /// (buffer, per exemplaar, om de hoeveel)
    bindings: Vec<(u32, bool, u32)>,
    topology: vk::PrimitiveTopology,
    targets: Vec<vk::Format>,
    depth: vk::Format,
    stencil: bool,
    blends: Vec<Blend>,
    logic: Option<u32>,
    fill: u32,
    clamp: bool,
    coverage: bool,
}

/// Na zoveel wijzigingen krijgen gegevens geen eigen buffer meer.
const CHANGES: u32 = 4;

#[derive(Clone, Copy)]
enum Spot {
    /// Eigen buffer, voor wat zelden verandert.
    Own(Buffer),
    /// Kopie die alleen in deze beurt geldt.
    Turn(vk::Buffer, u64, u64),
}

/// Gegevens voor hoekpunten die tussen beelden blijven staan.
struct Stored {
    spot: Spot,
    stamp: u32,
    seen: u64,
    hash: u64,
    used: u64,
    /// Hoe vaak de inhoud anders bleek.
    changes: u32,
    /// Bij indexen: het bereik, en hoeveel er na omzetten zijn.
    range: (u32, u32, u32),
}

struct Targets {
    colors: Vec<Option<(usize, vk::ImageView, Format)>>,
    depth: Option<(usize, vk::ImageView, Format)>,
    extent: (u32, u32),
}

struct Shot {
    cpu: u64,
    buffer: Buffer,
    size: u64,
    extent: (usize, usize),
    format: vk::Format,
    serial: u64,
}

/// Voor een rekenprogramma of niet; dan constanten, beelden, opslagbuffers en beelden om in te schrijven.
type Sockets = (bool, [Vec<u32>; 4]);

struct Painter {
    vk: Vulkan,
    images: Images,
    /// Vertaalde shaders sinds het vorige verslag.
    translated: std::cell::Cell<(u32, Duration)>,
    /// Waar een shader staat, met welke kop (alleen bij rekenprogramma's).
    places: HashMap<(u64, Stage, Option<[u32; shader::HEADER]>), Place>,
    programs: HashMap<u64, Rc<Program>>,
    /// Leeg zolang het programma nog naast het spel gemaakt wordt.
    pipelines: HashMap<PipelineKey, Option<vk::Pipeline>>,
    computers: HashMap<vk::ShaderModule, vk::Pipeline>,
    improver: Improver,
    /// Per gebruikte aansluitingen: constanten, beelden en opslagbuffers.
    layouts: HashMap<Sockets, (vk::DescriptorSetLayout, vk::PipelineLayout)>,
    samplers: HashMap<[u32; 8], vk::Sampler>,
    stored: HashMap<(u64, u64, u32), Stored>,
    pass: Option<(Vec<vk::ImageView>, vk::ImageView)>,
    trail: Trail,
    /// De kleurdoelen van de lopende ronde, als we tussenbeelden vastleggen.
    traced: Vec<(usize, Format)>,
    bound: vk::Pipeline,
    draws: u32,
    shots: VecDeque<Shot>,
    /// Leeg beeld voor texturen die niet kloppen.
    nothing: HashMap<(vk::ImageViewType, Number), vk::ImageView>,
    empties: Vec<(vk::Image, super::vulkan::Piece)>,
}

fn rect(x0: u32, y0: u32, x1: u32, y1: u32) -> vk::Rect2D {
    vk::Rect2D { offset: vk::Offset2D { x: x0 as i32, y: y0 as i32 }, extent: vk::Extent2D { width: x1.saturating_sub(x0), height: y1.saturating_sub(y0) } }
}

/// Deel van het geheugen bij een adres van de chip, als het aaneengesloten is.
fn place(space: &Space, va: u64, len: u64) -> Go<u64> {
    match space.find(va) {
        Some((cpu, left)) if left >= len => Ok(cpu),
        _ => Err(format!("gegevens op {va:#x} buiten het geheugen").into()),
    }
}

impl Painter {
    fn new(vk: Vulkan) -> Self {
        Self {
            improver: Improver::new(vk.device.clone(), vk.pipelines),
            vk,
            images: Images::default(),
            translated: Default::default(),
            places: HashMap::new(),
            programs: HashMap::new(),
            pipelines: HashMap::new(),
            computers: HashMap::new(),
            layouts: HashMap::new(),
            samplers: HashMap::new(),
            stored: HashMap::new(),
            pass: None,
            trail: Trail::new(),
            traced: Vec::new(),
            bound: vk::Pipeline::null(),
            draws: 0,
            shots: VecDeque::new(),
            nothing: HashMap::new(),
            empties: Vec::new(),
        }
    }

    // ---- Doelen ----

    fn target_view(&mut self, id: usize, format: &Format, layer: u32) -> Result<vk::ImageView> {
        let aspect = match format.kind {
            Kind::Plain => vk::ImageAspectFlags::COLOR,
            k if k.has_stencil() => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
            _ => vk::ImageAspectFlags::DEPTH,
        };
        let same = vk::ComponentSwizzle::IDENTITY;
        self.images.view(&self.vk, id, View { kind: vk::ImageViewType::TYPE_2D, format: format.vk, aspect, swizzle: [same; 4], level: 0, levels: 1, layer, layers: 1, target: true, open: false })
    }

    fn targets(&mut self, mem: &mut Memory, space: &Space, regs: &Regs, extra_layer: u32) -> Go<Targets> {
        if regs[0x574] & 0xF != 0 {
            return Err("tekenen met meerdere monsters per punt (MSAA)".into());
        }
        let mut found = Vec::new();
        let control = regs[0x487];
        for i in 0..(control & 15).min(8) {
            let at = 0x200 + (control >> (4 + i * 3) & 7) as usize * 0x10;
            let surface = regs[at + 4];
            if surface == 0 || regs.addr(at) == 0 {
                found.push(None);
                continue;
            }
            let format = formats::target(surface).ok_or_else(|| format!("tekenformaat {surface:#x}"))?;
            let (mode, layers) = (regs[at + 5], regs[at + 6]);
            let linear = mode >> 12 & 1 != 0;
            let first = regs[at + 8] + extra_layer;
            // Bij een 3D-beeld zijn de lagen de plakken in de diepte.
            let solid = !linear && (layers >> 16 & 1 != 0 || mode >> 16 & 1 != 0);
            let count = (layers & 0xFFFF).max(first + 1);
            let layout = Layout {
                width: if linear { regs[at + 2] / format.bytes } else { regs[at + 2] },
                height: regs[at + 3],
                depth: if solid { count } else { 1 },
                layers: if linear || solid { 1 } else { count },
                levels: 1,
                bytes: format.bytes,
                block: (1, 1),
                high: if linear { 0 } else { (mode >> 4 & 15).min(5) },
                deep: if solid { (mode >> 8 & 15).min(5) } else { 0 },
                pitch: if linear { regs[at + 2] } else { 0 },
                stride: if !solid && layers & 0xFFFF > 1 || first > 0 { u64::from(regs[at + 7]) << 2 } else { 0 },
            };
            found.push(Some((regs.addr(at), layout, format, first)));
        }
        let mut depth = None;
        if regs[0x54E] & 1 != 0 && regs.addr(0x3F8) != 0 {
            let surface = regs[0x3FA];
            let format = formats::depth_target(surface).ok_or_else(|| format!("diepteformaat {surface:#x}"))?;
            let layers = regs[0x48C];
            let layout = Layout {
                width: regs[0x48A],
                height: regs[0x48B],
                depth: 1,
                layers: (layers & 0xFFFF).max(extra_layer + 1),
                levels: 1,
                bytes: format.bytes,
                block: (1, 1),
                high: (regs[0x3FB] >> 4 & 15).min(5),
                deep: 0,
                pitch: 0,
                stride: if layers & 0xFFFF > 1 { u64::from(regs[0x3FC]) << 2 } else { 0 },
            };
            depth = Some((regs.addr(0x3F8), layout, format, extra_layer));
        }
        let mut extent = (u32::MAX, u32::MAX);
        let mut open = |t: &mut Self, (va, layout, format, layer): (u64, Layout, Format, u32)| -> Go<(usize, vk::ImageView, Format)> {
            if !(1..=16384).contains(&layout.width) || !(1..=16384).contains(&layout.height) || layout.layers > 2048 || layout.depth > 2048 {
                return Err("tekendoel met een rare maat".into());
            }
            extent = (extent.0.min(layout.width), extent.1.min(layout.height));
            let cpu = place(space, va, layout.size() as u64)?;
            let id = t.images.find(&mut t.vk, mem, cpu, layout, &format, false)?;
            t.images.ready_for(&mut t.vk, mem, id, true)?;
            let view = t.target_view(id, &format, layer)?;
            Ok((id, view, format))
        };
        let colors = found.into_iter().map(|f| f.map(|f| open(self, f)).transpose()).collect::<Go<Vec<_>>>()?;
        let depth = depth.map(|d| open(self, d)).transpose()?;
        if colors.iter().all(Option::is_none) && depth.is_none() {
            return Err(Stop::Skip("geen tekendoel"));
        }
        Ok(Targets { colors, depth, extent })
    }

    /// Begint een tekenronde met deze doelen, of gaat door met de lopende.
    fn begin(&mut self, mem: &mut Memory, targets: &Targets) -> Go<vk::CommandBuffer> {
        let cmd = self.vk.main()?;
        let null = vk::ImageView::null();
        let key = (targets.colors.iter().map(|c| c.map_or(null, |c| c.1)).collect::<Vec<_>>(), targets.depth.map_or(null, |d| d.1));
        if self.vk.drawing && self.pass.as_ref() == Some(&key) {
            return Ok(cmd);
        }
        self.vk.pause();
        self.vk.barrier(cmd);
        self.images.waited();
        if self.pass.as_ref() != Some(&key) {
            self.trace(cmd)?;
            if self.trail.on {
                self.trail.pass();
                self.traced = targets.colors.iter().flatten().map(|c| (c.0, c.2)).collect();
            }
        }
        let attach = |view| {
            vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL)
                .load_op(vk::AttachmentLoadOp::LOAD)
                .store_op(vk::AttachmentStoreOp::STORE)
        };
        let colors: Vec<_> = key.0.iter().map(|v| attach(*v)).collect();
        let depth = attach(key.1);
        let mut info = vk::RenderingInfo::default().render_area(rect(0, 0, targets.extent.0, targets.extent.1)).layer_count(1).color_attachments(&colors);
        if let Some((_, _, format)) = &targets.depth {
            info = info.depth_attachment(&depth);
            if format.kind.has_stencil() {
                info = info.stencil_attachment(&depth);
            }
        }
        // SAFETY: alle beelden zijn deze beurt gecontroleerd en blijven bestaan.
        unsafe { self.vk.device.cmd_begin_rendering(cmd, &info) };
        self.vk.drawing = true;
        for (id, ..) in targets.colors.iter().flatten().chain(&targets.depth) {
            self.images.begin(mem, *id);
        }
        self.pass = Some(key);
        self.bound = vk::Pipeline::null();
        Ok(cmd)
    }

    /// Bewaart de doelen van de vorige ronde, als daarom gevraagd is.
    fn trace(&mut self, cmd: vk::CommandBuffer) -> Result<()> {
        let list = std::mem::take(&mut self.traced);
        for (id, format) in &list {
            let image = self.images.get(*id);
            let layout = image.key.layout;
            self.trail.copy(&mut self.vk, cmd, image.vk, image.key.cpu, (layout.width, layout.height), (format.vk, format.bytes))?;
        }
        if !list.is_empty() {
            self.vk.barrier(cmd);
        }
        Ok(())
    }

    fn scissor(regs: &Regs, extent: (u32, u32), enabled: bool) -> vk::Rect2D {
        let (mut x0, mut y0, mut x1, mut y1) = (0, 0, extent.0, extent.1);
        if enabled {
            let (h, v) = (regs[0x381], regs[0x382]);
            (x0, x1, y0, y1) = (h & 0xFFFF, x1.min(h >> 16), v & 0xFFFF, y1.min(v >> 16));
        }
        rect(x0, y0, x1.max(x0), y1.max(y0))
    }

    fn clear(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, work: &mut Work, engine: &Engine3d, value: u32) -> Go<()> {
        let regs = &engine.regs;
        let targets = self.targets(mem, space, regs, value >> 10 & 0x7FF)?;
        let area = Self::scissor(regs, targets.extent, regs[0x43E] >> 8 & 1 != 0 && regs[0x380] & 1 != 0);
        if area.extent.width == 0 || area.extent.height == 0 {
            return Err(Stop::Skip("gebied van nul beeldpunten"));
        }
        work.did(Did::Clear, self.describe(&targets));
        let mut list = Vec::new();
        let mask = value >> 2 & 15;
        let index = value >> 6 & 15;
        if mask != 0 {
            let control = regs[0x487];
            let at = (0..control & 15).position(|i| control >> (4 + i * 3) & 7 == index);
            if let Some((at, (id, ..))) = at.and_then(|at| Some((at, (*targets.colors.get(at)?)?))) {
                if mask != 15 && mask != 7 {
                    missing(gaps, "een deel van de kleuren wissen");
                }
                let color = vk::ClearColorValue { uint32: std::array::from_fn(|i| regs[0x360 + i]) };
                list.push(vk::ClearAttachment { aspect_mask: vk::ImageAspectFlags::COLOR, color_attachment: at as u32, clear_value: vk::ClearValue { color } });
                self.images.wrote(id);
            }
        }
        if let (Some((id, _, format)), true) = (targets.depth, value & 3 != 0) {
            let mut aspect = vk::ImageAspectFlags::empty();
            if value & 1 != 0 {
                aspect |= vk::ImageAspectFlags::DEPTH;
            }
            if value & 2 != 0 && format.kind.has_stencil() {
                aspect |= vk::ImageAspectFlags::STENCIL;
            }
            if !aspect.is_empty() {
                let depth_stencil = vk::ClearDepthStencilValue { depth: regs.float(0x364).clamp(0.0, 1.0), stencil: regs[0x368] & 0xFF };
                list.push(vk::ClearAttachment { aspect_mask: aspect, color_attachment: 0, clear_value: vk::ClearValue { depth_stencil } });
            }
            self.images.wrote(id);
        }
        if list.is_empty() {
            return Ok(());
        }
        let cmd = self.begin(mem, &targets)?;
        for (id, ..) in targets.colors.iter().flatten().chain(&targets.depth) {
            self.images.wrote(*id);
        }
        let whole = vk::ClearRect { rect: area, base_array_layer: 0, layer_count: 1 };
        // SAFETY: het vlak ligt binnen de tekenronde die net begonnen is.
        unsafe { self.vk.device.cmd_clear_attachments(cmd, &list, &[whole]) };
        Ok(())
    }

    // ---- Shaders ----

    /// `given` is de kop van een rekenprogramma; de andere hebben die voor hun code staan.
    fn program(&mut self, mem: &mut Memory, space: &Space, va: u64, stage: Stage, given: Option<[u32; shader::HEADER]>) -> Go<Rc<Program>> {
        let (cpu, left) = space.find(va).ok_or("shader buiten het geheugen")?;
        let key = (cpu, stage, given);
        let touches = mem.touches();
        if let Some(place) = self.places.get_mut(&key) {
            if place.seen == touches {
                return Ok(place.program.clone());
            }
            let len = place.program.code.len() as u64;
            if !mem.changed_since(cpu, len, place.stamp) || mem.bytes(cpu, len).is_ok_and(|now| now == place.program.code) {
                place.stamp = mem.watch(cpu, len);
                place.seen = mem.touches();
                return Ok(place.program.clone());
            }
        }
        // Lees in stukken: waar de shader ophoudt blijkt pas bij het volgen van de code.
        let head = if given.is_some() { 0 } else { shader::HEADER * 4 };
        let mut raw: Vec<u8> = Vec::new();
        let mut word = |at: usize| -> Option<u64> {
            while raw.len() < at + 8 {
                let more = 4096.min((left as usize).checked_sub(raw.len())?);
                if more == 0 {
                    return None;
                }
                raw.extend(mem.bytes(cpu + raw.len() as u64, more as u64).ok()?);
            }
            Some(u64::from_le_bytes(raw[at..at + 8].try_into().unwrap()))
        };
        word(0).ok_or("shader buiten het geheugen")?;
        let mut header = given.unwrap_or_default();
        for i in 0..head / 8 {
            let v = word(i * 8).unwrap_or(0);
            (header[i * 2], header[i * 2 + 1]) = (v as u32, (v >> 32) as u32);
        }
        let info = shader::translate(stage, &header, |pc| word(head + pc as usize), &Options::default()).map(|s| s.info);
        raw.truncate(head + info.as_ref().map_or(4096, |i| i.size as usize));
        let sizes: Vec<u8> = given.iter().flatten().flat_map(|w| w.to_le_bytes()).collect();
        let id = hash(&raw) ^ hash(&sizes) ^ stage as u64;
        let program = self.programs.entry(id).or_insert_with(|| Rc::new(Program { header, code: raw, start: head, info, modules: Default::default() })).clone();
        let stamp = mem.watch(cpu, program.code.len() as u64);
        self.places.insert(key, Place { program: program.clone(), stamp, seen: mem.touches() });
        Ok(program)
    }

    fn module(&self, program: &Program, stage: Stage, options: Options) -> Go<vk::ShaderModule> {
        if let Some(m) = program.modules.borrow().get(&options) {
            return Ok(*m);
        }
        let code = &program.code[program.start..];
        let fetch = |pc: u32| code.get(pc as usize..pc as usize + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
        let began = Instant::now();
        let made = shader::translate(stage, &program.header, fetch, &options)?;
        // SAFETY: de code komt van onze eigen vertaler.
        let module = unsafe { self.vk.device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&made.code), None)? };
        let (count, time) = self.translated.get();
        self.translated.set((count + 1, time + began.elapsed()));
        program.modules.borrow_mut().insert(options, module);
        Ok(module)
    }

    // ---- Texturen ----

    /// Beeld van niets, zodat een ontbrekende textuur alleen zwart is.
    fn nothing(&mut self, kind: vk::ImageViewType, number: Number) -> Go<vk::ImageView> {
        if let Some(v) = self.nothing.get(&(kind, number)) {
            return Ok(*v);
        }
        let format = match number {
            Number::Int => vk::Format::R8G8B8A8_SINT,
            Number::Uint => vk::Format::R8G8B8A8_UINT,
            _ => vk::Format::R8G8B8A8_UNORM,
        };
        let deep = kind == vk::ImageViewType::TYPE_3D;
        let info = vk::ImageCreateInfo::default()
            .flags(if deep { vk::ImageCreateFlags::empty() } else { vk::ImageCreateFlags::CUBE_COMPATIBLE })
            .image_type(if deep { vk::ImageType::TYPE_3D } else { vk::ImageType::TYPE_2D })
            .format(format)
            .extent(vk::Extent3D { width: 1, height: 1, depth: 1 })
            .mip_levels(1)
            .array_layers(if deep { 1 } else { 6 })
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST);
        let (image, piece) = self.vk.image(&info)?;
        let cmd = self.vk.upload()?;
        let layers = match kind {
            vk::ImageViewType::CUBE | vk::ImageViewType::CUBE_ARRAY => 6,
            _ => 1,
        };
        let start = vk::ImageMemoryBarrier::default().image(image).subresource_range(super::vulkan::COLOR).new_layout(vk::ImageLayout::GENERAL).dst_access_mask(vk::AccessFlags::MEMORY_WRITE);
        let stages = vk::PipelineStageFlags::ALL_COMMANDS;
        let view = vk::ImageViewCreateInfo::default().image(image).view_type(kind).format(format).subresource_range(vk::ImageSubresourceRange { layer_count: layers, ..super::vulkan::COLOR });
        // SAFETY: nieuw beeld van ons.
        let view = unsafe {
            self.vk.device.cmd_pipeline_barrier(cmd, stages, stages, vk::DependencyFlags::empty(), &[], &[], &[start]);
            self.vk.device.cmd_clear_color_image(cmd, image, vk::ImageLayout::GENERAL, &vk::ClearColorValue { uint32: [0; 4] }, &[super::vulkan::COLOR]);
            self.vk.device.create_image_view(&view, None)?
        };
        self.empties.push((image, piece));
        self.nothing.insert((kind, number), view);
        Ok(view)
    }

    /// Zoekt het beeld en de sampler bij een verwijzing uit de shader.
    #[allow(clippy::too_many_arguments)]
    fn texture(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, work: &mut Work, regs: &Regs, consts: &[ConstBuffer], want: &shader::Texture) -> Go<(vk::ImageView, vk::Sampler, Number)> {
        let mut word = |slot: u32, offset: u32| -> Go<u32> {
            let slot = if slot == HANDLES { regs[0x982] & 7 } else { slot };
            let buffer = consts.get(slot as usize).copied().unwrap_or_default();
            if offset + 4 > buffer.size {
                return Ok(0);
            }
            let mut raw = [0; 4];
            space.read(mem, buffer.va + u64::from(offset), &mut raw).map_err(|_| "textuurnummer buiten het geheugen")?;
            Ok(u32::from_le_bytes(raw))
        };
        let mut handle = word(want.slot, want.offset)?;
        if let Some((slot, offset)) = want.sampler {
            handle |= word(slot, offset)?;
        }
        let mut entry = |base: u64, n: u32| -> [u32; 8] {
            let mut raw = [0; 32];
            let _ = space.read(mem, base + u64::from(n) * 32, &mut raw);
            std::array::from_fn(|i| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap()))
        };
        let image = entry(regs.addr(0x55D), handle & 0xF_FFFF);
        let sampler = entry(regs.addr(0x557), handle >> 20);
        let sampler = match self.samplers.get(&sampler) {
            Some(s) => *s,
            None => {
                let s = textures::sampler(&self.vk, &sampler)?;
                self.samplers.insert(sampler, s);
                s
            }
        };
        let kind = match (want.dim, want.array) {
            (shader::Dim::D3, _) => vk::ImageViewType::TYPE_3D,
            (shader::Dim::Cube, false) => vk::ImageViewType::CUBE,
            (shader::Dim::Cube, true) => vk::ImageViewType::CUBE_ARRAY,
            (_, false) => vk::ImageViewType::TYPE_2D,
            (_, true) => vk::ImageViewType::TYPE_2D_ARRAY,
        };
        match self.texture_view(mem, space, &image, want) {
            Ok((view, number)) => Ok((view, sampler, number)),
            Err(Stop::Card(e)) => Err(Stop::Card(e)),
            Err(stop) => {
                match stop {
                    Stop::Gap(what) => {
                        work.lost(&format!("textuur leeg gelaten: {what}"));
                        missing(gaps, what);
                    }
                    _ => work.lost("lege textuur"),
                }
                Ok((self.nothing(kind, Number::Float)?, sampler, Number::Float))
            }
        }
    }

    fn texture_view(&mut self, mem: &mut Memory, space: &Space, words: &[u32; 8], want: &shader::Texture) -> Go<(vk::ImageView, Number)> {
        if words.iter().all(|w| *w == 0) {
            return Err(Stop::Skip("lege textuur"));
        }
        let t = textures::texture(words)?;
        let (kind, layers) = textures::view_kind(&t, want.dim, want.array).ok_or("textuur van een andere soort dan de shader leest")?;
        let can = &self.vk.can;
        let supported = match t.format.vk.as_raw() {
            131..=146 => can.bc,
            147..=156 => can.etc,
            // Kan de kaart dit niet, dan pakken we het zelf uit.
            157..=184 => true,
            _ => t.format.bytes != 12,
        };
        if !supported {
            return Err(format!("textuurformaat {:?} kan deze videokaart niet", t.format.vk).into());
        }
        if kind == vk::ImageViewType::CUBE_ARRAY && !can.cube_arrays || matches!(kind, vk::ImageViewType::CUBE | vk::ImageViewType::CUBE_ARRAY) && t.layout.width != t.layout.height {
            return Err("deze soort kubustextuur".into());
        }
        let cpu = place(space, t.va, t.layout.size() as u64)?;
        let id = self.images.find(&mut self.vk, mem, cpu, t.layout, &t.format, false)?;
        self.images.ready(&mut self.vk, mem, id)?;
        self.trail.note(|| format!("leest {cpu:#x} {}x{}x{} lagen {} niveaus {}, vanaf {} {:?} {:?}", t.layout.width, t.layout.height, t.layout.depth, t.layout.layers, t.layout.levels, t.first_level, t.format.vk, t.swizzle));
        if self.images.must_wait(id) {
            self.vk.pause();
            let cmd = self.vk.main()?;
            self.vk.barrier(cmd);
            self.images.waited();
        }
        let aspect = match (t.format.kind, t.stencil) {
            (Kind::Plain, _) => vk::ImageAspectFlags::COLOR,
            (_, true) => vk::ImageAspectFlags::STENCIL,
            _ => vk::ImageAspectFlags::DEPTH,
        };
        let format = if unpacked(&self.vk, &t.format) {
            if t.format.vk.as_raw() % 2 == 0 { vk::Format::R8G8B8A8_SRGB } else { vk::Format::R8G8B8A8_UNORM }
        } else {
            t.format.vk
        };
        let view = View { kind, format, aspect, swizzle: t.swizzle, level: t.first_level, levels: t.levels, layer: t.first_layer, layers, target: false, open: false };
        let number = if t.stencil { Number::Uint } else { formats::number(t.format.vk) };
        Ok((self.images.view(&self.vk, id, view)?, number))
    }

    // ---- Hoekpunten ----

    /// Zet gegevens klaar. Wat vaak hetzelfde blijft, blijft op de videokaart staan.
    /// `make` maakt van de ruwe bytes wat er echt in de buffer moet.
    fn stored(&mut self, mem: &mut Memory, cpu: u64, len: u64, how: u32, make: &dyn Fn(Vec<u8>) -> (Vec<u8>, Range)) -> Go<(vk::Buffer, u64, Range)> {
        let key = (cpu, len, how);
        let serial = self.vk.serial();
        let (mut changes, mut old) = (0, None);
        if let Some(s) = self.stored.get_mut(&key) {
            let same = s.seen == mem.touches() || !mem.changed_since(cpu, len, s.stamp);
            s.used = serial;
            if same {
                s.seen = mem.touches();
                match s.spot {
                    Spot::Own(buffer) => return Ok((buffer.vk, 0, s.range)),
                    Spot::Turn(buffer, at, turn) if turn == serial => return Ok((buffer, at, s.range)),
                    // Een hele beurt niet veranderd: dan is een eigen buffer weer het proberen waard.
                    Spot::Turn(..) => changes = CHANGES - 2,
                }
            } else {
                changes = s.changes + 1;
            }
            old = Some(s.hash);
        }
        let stamp = mem.watch(cpu, len);
        let raw = mem.bytes(cpu, len).map_err(|_| "hoekpunten buiten het geheugen")?;
        // Verandert het steeds, dan is vergelijken duurder dan het is.
        let print = if changes < CHANGES { hash(&raw) } else { 0 };
        if let (Some(s), true) = (self.stored.get_mut(&key), old == Some(print) && print != 0) {
            if let Spot::Own(buffer) = s.spot {
                (s.stamp, s.seen) = (stamp, mem.touches());
                return Ok((buffer.vk, 0, s.range));
            }
        }
        let (data, range) = make(raw);
        let size = (data.len() as u64).max(16);
        let spot = if changes < CHANGES {
            let buffer = self.vk.buffer(size, false)?;
            // SAFETY: nieuwe buffer van minstens deze grootte, zichtbaar voor de processor.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer.piece.host, data.len()) };
            Spot::Own(buffer)
        } else {
            let (buffer, at, to) = self.vk.ring(size, self.vk.can.storage_align.max(self.vk.can.uniform_align))?;
            to[..data.len()].copy_from_slice(&data);
            // `ring` begint zo nodig zelf een beurt; daarom hier pas het nummer.
            Spot::Turn(buffer, at, self.vk.serial())
        };
        let new = Stored { spot, stamp, seen: mem.touches(), hash: print, used: serial, changes: changes.min(CHANGES), range };
        if let Some(Stored { spot: Spot::Own(buffer), .. }) = self.stored.insert(key, new) {
            self.vk.discard(Garbage::Buffer(buffer));
        }
        Ok(match spot {
            Spot::Own(buffer) => (buffer.vk, 0, range),
            Spot::Turn(buffer, at, _) => (buffer, at, range),
        })
    }

    // ---- Tekenen ----

    fn draw(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, work: &mut Work, engine: &Engine3d, draw: Draw) -> Go<()> {
        let regs = &engine.regs;
        if regs[0xDF] == 0 || draw.count == 0 {
            return Err(Stop::Skip(if draw.count == 0 { "geen hoekpunten" } else { "tekenen staat uit" }));
        }
        let on = |n: usize| regs[0x800 + n * 0x10] & 1 != 0;
        if on(0) || on(2) || on(3) || on(4) {
            return Err(if on(4) { "geometrieshader" } else if on(0) { "dubbele hoekpuntshader" } else { "tessellatie" }.into());
        }
        // Deel 1 is de gewone hoekpuntshader. Die staat op de chip altijd aan, wat het register ook zegt.
        let code = |n: usize| regs.addr(0x582) + u64::from(regs[0x801 + n * 0x10]);
        let vertex = self.program(mem, space, code(1), Stage::Vertex, None)?;
        let fragment = if on(5) { Some(self.program(mem, space, code(5), Stage::Fragment, None)?) } else { None };
        let vertex_info = vertex.info.as_ref().map_err(|e| format!("hoekpuntshader: {e}"))?;
        let fragment_info = fragment.as_ref().map(|f| f.info.as_ref().map_err(|e| format!("pixelshader: {e}"))).transpose()?;

        // Eerst alles wat een tekenronde kan onderbreken: doelen en texturen.
        let targets = self.targets(mem, space, regs, 0)?;
        let scissor = Self::scissor(regs, targets.extent, regs[0x380] & 1 != 0);
        if scissor.extent.width == 0 || scissor.extent.height == 0 {
            return Err(Stop::Skip("gebied van nul beeldpunten"));
        }
        let mut pictures: [Vec<(vk::ImageView, vk::Sampler, Number)>; 2] = Default::default();
        for (stage, (info, out)) in [Some(vertex_info), fragment_info].into_iter().zip(&mut pictures).enumerate() {
            for texture in info.iter().flat_map(|i| &i.textures) {
                out.push(self.texture(mem, space, gaps, work, regs, &engine.consts[[0, 4][stage]], texture)?);
            }
        }

        let (topology, rework) = topology(draw.topology)?;
        let points = topology == vk::PrimitiveTopology::POINT_LIST;
        let (inputs, bindings, options) = inputs(regs, vertex_info.inputs)?;
        let wide_depth = regs[0x35F] & 1 == 0;
        let vertex_options = Options {
            textures: pictures[0].iter().map(|p| p.2).collect(),
            inputs: options,
            wanted: fragment_info.map_or(0, |i| i.inputs),
            wide_depth,
            point_size: points.then(|| regs.float(0x546).clamp(1.0, self.vk.can.large_points).to_bits()),
            ..Options::default()
        };
        let mut shaders = [self.module(&vertex, Stage::Vertex, vertex_options)?, vk::ShaderModule::null()];
        if let Some(fragment) = &fragment {
            let mut outputs = [Number::Float; 8];
            for (out, color) in outputs.iter_mut().zip(&targets.colors) {
                *out = color.map_or(Number::Float, |c| formats::number(c.2.vk));
            }
            let test = (regs[0x4BB] & 1 != 0).then(|| (compare(regs[0x4C5]).as_raw() as u32, regs[0x4C4])).filter(|t| t.0 != 7);
            let options = Options { textures: pictures[1].iter().map(|p| p.2).collect(), outputs, alpha_test: test, ..Options::default() };
            shaders[1] = self.module(fragment, Stage::Fragment, options)?;
        }

        // Aansluitingen
        let used = |info: Option<&shader::Info>, stage: u32| -> (Vec<u32>, Vec<u32>, Vec<u32>) {
            let Some(info) = info else { return Default::default() };
            let first = stage * STAGE_BINDINGS;
            (
                (0..CONST_SLOTS as u32).filter(|s| info.consts[*s as usize] > 0).map(|s| first + s).collect(),
                (0..info.textures.len() as u32).map(|t| first + CONST_SLOTS as u32 + t).collect(),
                (0..info.storages.len() as u32).map(|s| first + STORAGE_FIRST + s).collect(),
            )
        };
        let (mut buffers, mut images, mut storages) = used(Some(vertex_info), 0);
        let more = used(fragment_info, 1);
        buffers.extend(more.0);
        images.extend(more.1);
        storages.extend(more.2);
        let (set_layout, layout) = self.layout(false, [&buffers, &images, &storages, &[]])?;
        let set = if buffers.is_empty() && images.is_empty() && storages.is_empty() { None } else { Some(self.vk.descriptor_set(set_layout)?) };
        let mut spots = Vec::with_capacity(buffers.len());
        for b in &buffers {
            let (stage, slot) = ((b / STAGE_BINDINGS) as usize, (b % STAGE_BINDINGS) as usize);
            let info = if stage == 0 { vertex_info } else { fragment_info.unwrap_or(vertex_info) };
            let source = engine.consts[[0, 4][stage]][slot];
            let len = source.size.min(info.consts[slot]).next_multiple_of(4) as usize;
            // Grote blokken (botten van figuren) worden door veel tekenopdrachten gedeeld.
            if let Some((cpu, _)) = space.find(source.va).filter(|f| len >= 2048 && f.1 >= len as u64) {
                let (buffer, offset, _) = self.stored(mem, cpu, len as u64, 0, &padded)?;
                spots.push(vk::DescriptorBufferInfo { buffer, offset, range: len as u64 });
                continue;
            }
            let (buffer, at, to) = self.vk.ring((len as u64).max(16), self.vk.can.uniform_align)?;
            to.fill(0);
            if len > 0 && space.read(mem, source.va, &mut to[..len]).is_err() {
                missing(gaps, "constanten buiten het geheugen");
            }
            spots.push(vk::DescriptorBufferInfo { buffer, offset: at, range: (len as u64).max(16) });
        }
        for b in &storages {
            let (stage, n) = ((b / STAGE_BINDINGS) as usize, (b % STAGE_BINDINGS - STORAGE_FIRST) as usize);
            let info = if stage == 0 { vertex_info } else { fragment_info.unwrap_or(vertex_info) };
            let (slot, offset) = info.storages[n];
            let mut raw = [0; 12];
            let table = engine.consts[[0, 4][stage]][slot as usize];
            if offset + 12 <= table.size {
                let _ = space.read(mem, table.va + u64::from(offset), &mut raw);
            }
            let (va, size) = (u64::from_le_bytes(raw[..8].try_into().unwrap()), u32::from_le_bytes(raw[8..].try_into().unwrap()));
            let found = space.find(va).filter(|_| size > 0);
            if found.is_none() && size > 0 {
                missing(gaps, "opslagbuffer buiten het geheugen");
            }
            spots.push(match found {
                Some((cpu, left)) => {
                    let len = u64::from(size).min(left).min(128 << 20);
                    let (buffer, offset, _) = self.stored(mem, cpu, len, 0, &padded)?;
                    vk::DescriptorBufferInfo { buffer, offset, range: len.next_multiple_of(4) }
                }
                None => {
                    let (buffer, offset, to) = self.vk.ring(16, self.vk.can.storage_align)?;
                    to.fill(0);
                    vk::DescriptorBufferInfo { buffer, offset, range: 16 }
                }
            });
        }
        if let Some(set) = set {
            let views: Vec<_> = pictures.iter().flatten().map(|(view, sampler, _)| vk::DescriptorImageInfo { sampler: *sampler, image_view: *view, image_layout: vk::ImageLayout::GENERAL }).collect();
            let base = vk::WriteDescriptorSet::default().dst_set(set);
            let kinds = buffers.iter().map(|b| (b, vk::DescriptorType::UNIFORM_BUFFER)).chain(storages.iter().map(|b| (b, vk::DescriptorType::STORAGE_BUFFER)));
            let mut writes: Vec<_> = kinds
                .zip(&spots)
                .map(|((b, kind), s)| base.dst_binding(*b).descriptor_type(kind).buffer_info(std::slice::from_ref(s)))
                .collect();
            writes.extend(images.iter().zip(&views).map(|(b, v)| base.dst_binding(*b).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(std::slice::from_ref(v))));
            // SAFETY: de verzameling is nieuw en alle verwijzingen leven nog.
            unsafe { self.vk.device.update_descriptor_sets(&writes, &[]) };
        }

        // Indexen en hoekpunten
        let restart = (regs[0x591] & 1 != 0).then(|| regs[0x592]);
        let (base_vertex, base_instance) = (regs[0x50D] as i32, regs[0x50E]);
        let (mut index, mut count, mut first) = (None, draw.count, draw.first);
        let (low, high);
        if draw.indexed {
            let size = 1u64 << regs[0x5F6].min(2);
            let (va, len) = (regs.addr(0x5F2) + u64::from(draw.first) * size, u64::from(draw.count) * size);
            let cpu = place(space, va, len)?;
            let how = size as u32 | (rework as u32) << 4 | u32::from(restart.is_some()) << 8;
            let restart = restart.map(|r| r & (u32::MAX >> (32 - size * 8)));
            let (buffer, at, range) = self.stored(mem, cpu, len, how ^ restart.unwrap_or(0) << 9, &|raw| indexes(&raw, size as usize, rework, restart))?;
            index = Some((buffer, at, if size == 4 { vk::IndexType::UINT32 } else { vk::IndexType::UINT16 }));
            if range.1 < range.0 {
                return Err(Stop::Skip("lege lijst hoekpunten"));
            }
            (low, high) = ((i64::from(range.0) + i64::from(base_vertex)).max(0) as u64, (i64::from(range.1) + i64::from(base_vertex)).max(0) as u64);
            (count, first) = (range.2, 0);
        } else {
            (low, high) = (u64::from(first), u64::from(first) + u64::from(count) - 1);
            if rework != Rework::None {
                let list = arrange((0..draw.count).collect(), rework);
                let (buffer, at, to) = self.vk.ring(list.len() as u64 * 4, 4)?;
                to.as_chunks_mut::<4>().0.iter_mut().zip(&list).for_each(|(t, v)| *t = v.to_le_bytes());
                index = Some((buffer, at, vk::IndexType::UINT32));
                (count, first) = (list.len() as u32, 0);
            }
        }
        // Begin bij het eerste hoekpunt dat gebruikt wordt, tenzij de shader de nummers zelf ziet.
        let skip = if vertex_info.vertex_id { 0 } else { low };
        let (mut sources, mut offsets, mut strides) = (Vec::new(), Vec::new(), Vec::new());
        for (b, per_instance, _) in &bindings {
            if *b == FIXED {
                let (buffer, at, to) = self.vk.ring(16, 16)?;
                to.copy_from_slice(&[0, 0, 0, 1f32.to_bits()].map(u32::to_le_bytes).concat());
                sources.push(buffer);
                offsets.push(at);
                strides.push(0);
                continue;
            }
            let at = 0x700 + *b as usize * 4;
            let stride = u64::from(regs[at] & 0xFFF);
            let (start, limit) = (regs.addr(at + 1), regs.addr(0x7C0 + *b as usize * 2));
            let last = if *per_instance { u64::from(base_instance) + u64::from(draw.instances) } else { high + 1 };
            let skip = if *per_instance { 0 } else { skip };
            // Het laatste gegeven kan voorbij de stapgrootte lopen.
            let reach = inputs.iter().filter(|i| i.2 == *b).map(|i| u64::from(i.3) + 16).max().unwrap_or(16);
            let (start, cap) = (start + skip * stride, (limit + 1).saturating_sub(start + skip * stride));
            let (cpu, left) = space.find(start).ok_or("hoekpunten buiten het geheugen")?;
            let want = ((last - skip).saturating_sub(1) * stride + reach).min(cap).min(left).max(1);
            if want > 256 << 20 {
                return Err("onwaarschijnlijk veel hoekpunten".into());
            }
            // Kleine buffers in hun geheel: dan delen tekenopdrachten ze.
            let (cpu, len, into) = if start >= skip * stride && !*per_instance && limit + 1 - (start - skip * stride) <= 256 << 10 {
                let whole = start - skip * stride;
                match space.find(whole) {
                    Some((c, l)) if l >= limit + 1 - whole => (c, limit + 1 - whole, skip * stride),
                    _ => (cpu, want, 0),
                }
            } else {
                (cpu, want, 0)
            };
            let (buffer, at, _) = self.stored(mem, cpu, len, 0, &padded)?;
            sources.push(buffer);
            offsets.push(at + into);
            strides.push(stride);
        }

        let key = PipelineKey {
            shaders,
            layout,
            inputs,
            bindings: bindings.clone(),
            topology,
            targets: targets.colors.iter().map(|c| c.map_or(vk::Format::UNDEFINED, |c| c.2.vk)).collect(),
            depth: targets.depth.map_or(vk::Format::UNDEFINED, |d| d.2.vk),
            stencil: targets.depth.is_some_and(|d| d.2.kind.has_stencil()),
            blends: (0..targets.colors.len()).map(|i| blend(regs, (regs[0x487] >> (4 + i * 3) & 7) as usize)).collect(),
            logic: (regs[0x671] & 1 != 0 && self.vk.can.logic).then(|| regs[0x672] & 15),
            fill: if self.vk.can.wireframe { regs[0x36B] & 3 } else { 2 },
            clamp: self.vk.can.depth_clamp && regs[0x64F] >> 3 & 3 != 0,
            coverage: regs[0x54F] & 1 != 0,
        };
        // Een los voorwerp in een grote scène komt het volgende beeld weer langs. Alles over het hele
        // beeld, en wat maar één keer getekend wordt (schaduwkaarten, spiegelingen), moet er wel meteen zijn.
        let scene = targets.depth.is_some() && regs[0x4B3] & 1 != 0 && targets.colors.iter().any(Option::is_some) && targets.extent.0 >= 640;
        let Some(pipeline) = self.pipeline(key, work.hasty && scene && draw.count > 6, work)? else {
            work.skipped += 1;
            return Ok(());
        };
        let cmd = self.begin(mem, &targets)?;
        let color = targets.colors.iter().enumerate().filter_map(|(i, c)| c.map(|c| (i, c.0)));
        for (i, id) in color {
            if blend(regs, (regs[0x487] >> (4 + i * 3) & 7) as usize).mask != 0 {
                self.images.wrote(id);
            }
        }
        if let Some((id, ..)) = targets.depth {
            if regs[0x4BA] & 1 != 0 && regs[0x4B3] & 1 != 0 || regs[0x4E0] & 1 != 0 {
                self.images.wrote(id);
            }
        }
        // SAFETY: alles wat hier gebonden wordt leeft tot deze beurt klaar is.
        unsafe {
            let d = &self.vk.device;
            if self.bound != pipeline {
                d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
                self.bound = pipeline;
            }
            if let Some(set) = set {
                d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::GRAPHICS, layout, 0, &[set], &[]);
            }
            if !sources.is_empty() {
                d.cmd_bind_vertex_buffers2(cmd, 0, &sources, &offsets, None, Some(&strides));
            }
            dynamic(d, cmd, regs, &targets, scissor, wide_depth, restart.is_some() && strips(topology));
            let move_by = -(skip as i64);
            if let Some((buffer, at, kind)) = index {
                d.cmd_bind_index_buffer(cmd, buffer, at, kind);
                let base = if draw.indexed { i64::from(base_vertex) } else { i64::from(draw.first) };
                d.cmd_draw_indexed(cmd, count, draw.instances, first, (base + move_by) as i32, base_instance);
            } else {
                d.cmd_draw(cmd, count, draw.instances, (i64::from(first) + move_by) as u32, base_instance);
            }
        }
        work.did(Did::Draw, self.describe(&targets));
        self.trail.images(&mut self.images);
        if self.trail.on && targets.extent.0 <= 400 && targets.depth.is_none() {
            self.explain(mem, space, engine, &targets, fragment_info, scissor);
        }
        self.trail.note(|| format!("tekent met {:x}/{:x}", hash(&vertex.code), fragment.as_ref().map_or(0, |f| hash(&f.code))));
        self.draws += 1;
        if self.draws >= 500 || self.vk.ring_used() > 64 << 20 {
            // Geef de videokaart vast werk in plaats van alles op te sparen.
            self.send()?;
        }
        Ok(())
    }

    /// Alles wat de uitkomst van een eenvoudige tekenopdracht bepaalt, voor de lijst bij de tussenbeelden.
    fn explain(&mut self, mem: &mut Memory, space: &Space, engine: &Engine3d, targets: &Targets, info: Option<&shader::Info>, scissor: vk::Rect2D) {
        let regs = &engine.regs;
        let view: [f32; 6] = std::array::from_fn(|i| regs.float(0x280 + i));
        let constant: [f32; 4] = std::array::from_fn(|i| regs.float(0x4C7 + i));
        self.trail.note(|| format!("beeldvak {view:?} uitsnede {scissor:?}"));
        for i in 0..targets.colors.len() {
            self.trail.note(|| format!("doel {i}: {:x?} vast {constant:?}", blend(regs, (regs[0x487] >> (4 + i * 3) & 7) as usize)));
        }
        for (slot, size) in info.iter().flat_map(|i| i.consts.iter().enumerate()).filter(|(_, size)| **size > 0) {
            let source = engine.consts[4][slot];
            let mut raw = vec![0; source.size.min(*size).min(512) as usize & !3];
            if space.read(mem, source.va, &mut raw).is_ok() {
                let list: Vec<f32> = raw.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
                self.trail.note(|| format!("constanten {slot}: {list:?}"));
            }
        }
    }

    fn send(&mut self) -> Result<u64> {
        self.draws = 0;
        self.images.waited();
        let serial = self.vk.submit()?;
        self.collect();
        let old: Vec<_> = self.stored.iter().filter(|(_, s)| s.used + 60 < serial).map(|(k, _)| *k).collect();
        for key in old {
            if let Some(Stored { spot: Spot::Own(buffer), .. }) = self.stored.remove(&key) {
                self.vk.discard(Garbage::Buffer(buffer));
            }
        }
        Ok(serial)
    }

    /// Aansluitingen: constanten, beelden, opslagbuffers en beelden om in te schrijven.
    fn layout(&mut self, compute: bool, parts: [&[u32]; 4]) -> Result<(vk::DescriptorSetLayout, vk::PipelineLayout)> {
        let key = (compute, parts.map(<[u32]>::to_vec));
        if let Some(l) = self.layouts.get(&key) {
            return Ok(*l);
        }
        let one = |b: &u32, kind| {
            let stage = if compute {
                vk::ShaderStageFlags::COMPUTE
            } else if *b < STAGE_BINDINGS { vk::ShaderStageFlags::VERTEX } else { vk::ShaderStageFlags::FRAGMENT };
            vk::DescriptorSetLayoutBinding::default().binding(*b).descriptor_type(kind).descriptor_count(1).stage_flags(stage)
        };
        let kinds = [vk::DescriptorType::UNIFORM_BUFFER, vk::DescriptorType::COMBINED_IMAGE_SAMPLER, vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::STORAGE_IMAGE];
        let all: Vec<_> = parts.iter().zip(kinds).flat_map(|(list, kind)| list.iter().map(move |b| one(b, kind))).collect();
        // SAFETY: gewone aanmaak.
        let made = unsafe {
            let set = self.vk.device.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&all), None)?;
            (set, self.vk.device.create_pipeline_layout(&vk::PipelineLayoutCreateInfo::default().set_layouts(&[set]), None)?)
        };
        self.layouts.insert(key, made);
        Ok(made)
    }

    /// Haalt op wat er naast het spel gemaakt is.
    fn collect(&mut self) {
        while let Some((key, better)) = self.improver.ready() {
            if let Some(Some(old)) = self.pipelines.insert(key, Some(better)) {
                self.vk.discard(Garbage::Pipeline(old));
            }
        }
    }

    /// Het tekenprogramma; niets als dit voorwerp mag wachten (`later`) en het nog niet klaar is.
    fn pipeline(&mut self, key: PipelineKey, later: bool, work: &mut Work) -> Go<Option<vk::Pipeline>> {
        use vk::PipelineCreateFlags as F;
        match self.pipelines.get(&key) {
            Some(Some(p)) => return Ok(Some(*p)),
            Some(None) => {
                self.collect();
                if let Some(Some(p)) = self.pipelines.get(&key) {
                    return Ok(Some(*p));
                }
                if later {
                    return Ok(None);
                }
            }
            None => {}
        }
        if key.bindings.iter().any(|b| b.1 && b.2 != 1) && !self.vk.can.divisor {
            return Err("gegevens om de zoveel exemplaren".into());
        }
        let began = Instant::now();
        let pipeline = match self.vk.can.only_known.then(|| self.improver.known(&key)).flatten() {
            Some(p) => p,
            None if later && self.improver.start(key.clone()) => {
                self.pipelines.insert(key, None);
                return Ok(None);
            }
            // Eerst vlot, de goede versie volgt vanzelf.
            None if self.improver.improve(key.clone()) => self.improver.build(&key, F::DISABLE_OPTIMIZATION)?,
            None => self.improver.build(&key, F::empty())?,
        };
        work.built(began.elapsed());
        self.pipelines.insert(key, Some(pipeline));
        Ok(Some(pipeline))
    }

    // ---- Rekenen ----

    fn compute(&mut self, mem: &mut Memory, space: &Space, gaps: &mut Gaps, work: &mut Work, regs: &Regs, job: &[u32; 64]) -> Go<()> {
        let groups = [job[12], job[13] & 0xFFFF, job[13] >> 16];
        if groups.contains(&0) {
            return Err(Stop::Skip("rekenprogramma zonder groepen"));
        }
        let mut header = [0; shader::HEADER];
        header[1..7].copy_from_slice(&[job[45] & 0xFF_FFFF, job[46] & 0xFF_FFFF, job[17] & 0x3_FFFF, job[18] >> 16, job[19] & 0xFFFF, job[19] >> 16]);
        let mut consts = [ConstBuffer::default(); CONST_SLOTS];
        for (i, slot) in consts.iter_mut().take(8).enumerate().filter(|(i, _)| job[20] >> i & 1 != 0) {
            let high = job[30 + i * 2];
            *slot = ConstBuffer { va: u64::from(job[29 + i * 2]) | u64::from(high & 0xFF) << 32, size: high >> 15 };
        }
        let program = self.program(mem, space, regs.addr(0x582) + u64::from(job[8]), Stage::Compute, Some(header))?;
        let info = program.info.as_ref().map_err(|e| format!("rekenprogramma: {e}"))?;

        // Beelden om te lezen en om te schrijven
        let mut pictures = Vec::new();
        for texture in &info.textures {
            pictures.push(self.texture(mem, space, gaps, work, regs, &consts, texture)?);
        }
        let mut surfaces = Vec::new();
        for (surface, _) in &info.surfaces {
            surfaces.push(self.surface(mem, space, regs, &consts, surface)?);
        }
        let options = Options { textures: pictures.iter().map(|p| p.2).collect(), surfaces: surfaces.iter().map(|s| s.2).collect(), ..Options::default() };
        let module = self.module(&program, Stage::Compute, options)?;

        let buffers: Vec<u32> = (0..CONST_SLOTS as u32).filter(|s| info.consts[*s as usize] > 0).collect();
        let images: Vec<u32> = (0..pictures.len() as u32).map(|t| CONST_SLOTS as u32 + t).collect();
        let storages: Vec<u32> = (0..info.storages.len() as u32).map(|s| STORAGE_FIRST + s).collect();
        let open: Vec<u32> = (0..surfaces.len() as u32).map(|s| shader::SURFACE_FIRST + s).collect();
        let (set_layout, layout) = self.layout(true, [&buffers, &images, &storages, &open])?;
        let set = self.vk.descriptor_set(set_layout)?;
        let mut spots = Vec::new();
        for slot in &buffers {
            let source = consts[*slot as usize];
            let len = source.size.min(info.consts[*slot as usize]).next_multiple_of(4) as usize;
            let (buffer, offset, to) = self.vk.ring((len as u64).max(16), self.vk.can.uniform_align)?;
            to.fill(0);
            if len > 0 && space.read(mem, source.va, &mut to[..len]).is_err() {
                missing(gaps, "constanten buiten het geheugen");
            }
            spots.push(vk::DescriptorBufferInfo { buffer, offset, range: (len as u64).max(16) });
        }
        // Buffers waar het programma in schrijft: die uitkomst moet terug naar het geheugen.
        let mut results = Vec::new();
        for (n, (slot, offset)) in info.storages.iter().enumerate() {
            let mut raw = [0; 12];
            let table = consts[*slot as usize];
            if offset + 12 <= table.size {
                let _ = space.read(mem, table.va + u64::from(*offset), &mut raw);
            }
            let (va, size) = (u64::from_le_bytes(raw[..8].try_into().unwrap()), u32::from_le_bytes(raw[8..].try_into().unwrap()));
            let Some((cpu, left)) = space.find(va).filter(|_| size > 0) else {
                if size > 0 {
                    missing(gaps, "opslagbuffer buiten het geheugen");
                }
                let (buffer, offset, to) = self.vk.ring(16, self.vk.can.storage_align)?;
                to.fill(0);
                spots.push(vk::DescriptorBufferInfo { buffer, offset, range: 16 });
                continue;
            };
            let len = u64::from(size).min(left).min(128 << 20);
            self.images.settle(&mut self.vk, mem, cpu, len)?;
            if info.written >> n & 1 == 0 {
                let (buffer, offset, _) = self.stored(mem, cpu, len, 0, &padded)?;
                spots.push(vk::DescriptorBufferInfo { buffer, offset, range: len.next_multiple_of(4) });
                continue;
            }
            let data = mem.bytes(cpu, len).map_err(|_| "opslagbuffer buiten het geheugen")?;
            let buffer = self.vk.buffer(len.next_multiple_of(4), true)?;
            // SAFETY: nieuwe buffer van minstens deze grootte, zichtbaar voor de processor.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buffer.piece.host, data.len()) };
            spots.push(vk::DescriptorBufferInfo { buffer: buffer.vk, offset: 0, range: len.next_multiple_of(4) });
            results.push((cpu, data, buffer));
        }
        let general = vk::ImageLayout::GENERAL;
        let views: Vec<_> = pictures.iter().map(|(view, sampler, _)| vk::DescriptorImageInfo { sampler: *sampler, image_view: *view, image_layout: general }).collect();
        let targets: Vec<_> = surfaces.iter().map(|(_, view, _)| vk::DescriptorImageInfo { sampler: vk::Sampler::null(), image_view: *view, image_layout: general }).collect();
        let base = vk::WriteDescriptorSet::default().dst_set(set);
        let kinds = buffers.iter().map(|b| (b, vk::DescriptorType::UNIFORM_BUFFER)).chain(storages.iter().map(|b| (b, vk::DescriptorType::STORAGE_BUFFER)));
        let mut writes: Vec<_> = kinds.zip(&spots).map(|((b, kind), s)| base.dst_binding(*b).descriptor_type(kind).buffer_info(std::slice::from_ref(s))).collect();
        writes.extend(images.iter().zip(&views).map(|(b, v)| base.dst_binding(*b).descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER).image_info(std::slice::from_ref(v))));
        writes.extend(open.iter().zip(&targets).map(|(b, v)| base.dst_binding(*b).descriptor_type(vk::DescriptorType::STORAGE_IMAGE).image_info(std::slice::from_ref(v))));

        let pipeline = match self.computers.get(&module) {
            Some(p) => *p,
            None => {
                let began = Instant::now();
                let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
                let info = vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout);
                // SAFETY: programma en aansluitingen horen bij elkaar.
                let made = unsafe { self.vk.device.create_compute_pipelines(self.vk.pipelines, &[info], None) };
                let pipeline = made.map_err(|(_, e)| e)?[0];
                work.built(began.elapsed());
                self.computers.insert(module, pipeline);
                self.improver.changed();
                pipeline
            }
        };
        self.vk.pause();
        let cmd = self.vk.main()?;
        self.vk.barrier(cmd);
        self.images.waited();
        for ((id, ..), (_, written)) in surfaces.iter().zip(&info.surfaces) {
            if *written {
                self.images.begin(mem, *id);
            }
        }
        // SAFETY: alles wat hier gebonden wordt leeft tot deze beurt klaar is.
        unsafe {
            let d = &self.vk.device;
            d.update_descriptor_sets(&writes, &[]);
            d.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
            d.cmd_bind_descriptor_sets(cmd, vk::PipelineBindPoint::COMPUTE, layout, 0, &[set], &[]);
            d.cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
        }
        self.vk.barrier(cmd);
        work.computed += 1;
        self.trail.note(|| format!("rekent met {:x}", hash(&program.code)));
        if results.is_empty() {
            return Ok(());
        }
        // Het programma of een volgende opdracht kan de uitkomst meteen nodig hebben.
        let serial = self.send()?;
        self.vk.wait(serial)?;
        for (cpu, old, buffer) in results {
            // SAFETY: de videokaart is klaar met deze buffer en hij is minstens zo lang.
            let new = unsafe { std::slice::from_raw_parts(buffer.piece.host, old.len()) };
            // Alleen wat veranderde: twee buffers kunnen over elkaar heen liggen.
            for (i, (a, b)) in old.chunks(64).zip(new.chunks(64)).enumerate() {
                if a != b {
                    let _ = mem.write(cpu + i as u64 * 64, b);
                }
            }
            self.vk.discard(Garbage::Buffer(buffer));
        }
        Ok(())
    }

    /// Zoekt het beeld waar een rekenprogramma rechtstreeks in leest of schrijft.
    fn surface(&mut self, mem: &mut Memory, space: &Space, regs: &Regs, consts: &[ConstBuffer], want: &shader::Surface) -> Go<(usize, vk::ImageView, Number)> {
        let slot = if want.slot == HANDLES { regs[0x982] & 7 } else { want.slot };
        let table = consts.get(slot as usize).copied().unwrap_or_default();
        let mut raw = [0; 4];
        if want.offset + 4 <= table.size {
            let _ = space.read(mem, table.va + u64::from(want.offset), &mut raw);
        }
        let mut entry = [0; 32];
        let _ = space.read(mem, regs.addr(0x55D) + u64::from(u32::from_le_bytes(raw) & 0xF_FFFF) * 32, &mut entry);
        let words: [u32; 8] = std::array::from_fn(|i| u32::from_le_bytes(entry[i * 4..i * 4 + 4].try_into().unwrap()));
        if words.iter().all(|w| *w == 0) {
            return Err(Stop::Skip("leeg beeld om in te schrijven"));
        }
        let t = textures::texture(&words)?;
        let (kind, layers) = textures::view_kind(&t, want.dim, want.array).ok_or("beeld van een andere soort dan het rekenprogramma wil")?;
        if t.layout.block != (1, 1) || t.format.kind != Kind::Plain {
            return Err(format!("schrijven in een beeld met formaat {:?}", t.format.vk).into());
        }
        let format = if want.raw {
            match t.format.bytes {
                1 => vk::Format::R8_UINT,
                2 => vk::Format::R16_UINT,
                4 => vk::Format::R32_UINT,
                8 => vk::Format::R32G32_UINT,
                _ => vk::Format::R32G32B32A32_UINT,
            }
        } else {
            t.format.vk
        };
        if !self.vk.can_store(format) {
            return Err(format!("schrijven in een beeld met formaat {format:?} kan deze videokaart niet").into());
        }
        let cpu = place(space, t.va, t.layout.size() as u64)?;
        let id = self.images.find(&mut self.vk, mem, cpu, t.layout, &t.format, true)?;
        self.images.ready(&mut self.vk, mem, id)?;
        let same = vk::ComponentSwizzle::IDENTITY;
        let view = View { kind, format, aspect: vk::ImageAspectFlags::COLOR, swizzle: [same; 4], level: t.first_level, levels: 1, layer: t.first_layer, layers, target: false, open: true };
        let number = if want.raw { Number::Uint } else { formats::number(format) };
        Ok((id, self.images.view(&self.vk, id, view)?, number))
    }

    // ---- Kopiëren en tonen ----

    /// Opdracht van de 2D-chip: een rechthoek kopiëren, zo nodig vergroot of verkleind.
    fn blit(&mut self, mem: &mut Memory, space: &Space, work: &mut Work, regs: &Regs) -> Go<()> {
        if !matches!(regs[0xAB], 3 | 5) {
            return Err(format!("2D-bewerking {}", regs[0xAB]).into());
        }
        let side = |at: usize| -> Go<(u64, Layout, Format)> {
            let format = formats::target(regs[at]).ok_or_else(|| format!("2D-formaat {:#x}", regs[at]))?;
            let linear = regs[at + 1] & 1 != 0;
            let layout = Layout {
                width: regs[at + 6],
                height: regs[at + 7],
                depth: 1,
                layers: 1,
                levels: 1,
                bytes: format.bytes,
                block: (1, 1),
                high: if linear { 0 } else { (regs[at + 2] >> 4 & 7).min(5) },
                deep: 0,
                pitch: if linear { regs[at + 5] } else { 0 },
                stride: 0,
            };
            if !(1..=16384).contains(&layout.width) || !(1..=16384).contains(&layout.height) || linear && layout.pitch < layout.width * format.bytes {
                return Err("2D-kopie met een rare maat".into());
            }
            Ok((place(space, regs.addr(at + 8), layout.size() as u64)?, layout, format))
        };
        let (to, from) = (side(0x80)?, side(0x8C)?);
        let fixed = |at: usize| f64::from(regs[at + 1] as i32) + f64::from(regs[at]) / 4_294_967_296.0;
        let (x, y, w, h) = (regs[0x22C] as i32, regs[0x22D] as i32, regs[0x22E] as i32, regs[0x22F] as i32);
        let (du, dv) = (fixed(0x230), fixed(0x232));
        // Bij "midden" wijst het beginpunt een halve stap verder dan de hoek.
        let half = if regs[0x223] & 1 == 0 { 0.5 } else { 0.0 };
        let (sx, sy) = (fixed(0x234) - du * half, fixed(0x236) - dv * half);
        let mut ids = [0; 2];
        for (id, (cpu, layout, format)) in ids.iter_mut().zip([&from, &to]) {
            *id = self.images.find(&mut self.vk, mem, *cpu, *layout, format, false)?;
            self.images.ready(&mut self.vk, mem, *id)?;
        }
        let corner = |x: f64, y: f64, l: &Layout| vk::Offset3D { x: (x.round() as i32).clamp(0, l.width as i32), y: (y.round() as i32).clamp(0, l.height as i32), z: 0 };
        let end = |p: vk::Offset3D| vk::Offset3D { z: 1, ..p };
        let part = vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 };
        let region = vk::ImageBlit::default()
            .src_subresource(part)
            .dst_subresource(part)
            .src_offsets([corner(sx, sy, &from.1), end(corner(sx + du * f64::from(w), sy + dv * f64::from(h), &from.1))])
            .dst_offsets([corner(x.into(), y.into(), &to.1), end(corner((x + w).into(), (y + h).into(), &to.1))]);
        let filter = if regs[0x223] >> 4 & 1 != 0 { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
        self.vk.pause();
        let cmd = self.vk.main()?;
        self.vk.barrier(cmd);
        self.images.waited();
        self.images.begin(mem, ids[1]);
        let general = vk::ImageLayout::GENERAL;
        // SAFETY: beide hoeken liggen binnen de beelden.
        unsafe { self.vk.device.cmd_blit_image(cmd, self.images.get(ids[0]).vk, general, self.images.get(ids[1]).vk, general, &[region], filter) };
        self.vk.barrier(cmd);
        let key = self.images.get(ids[1]).key;
        work.did(Did::Blit, (key.cpu, key.layout.width, key.layout.height, key.vk));
        Ok(())
    }

    /// Het eerste doel, voor het verslag.
    fn describe(&self, targets: &Targets) -> (u64, u32, u32, vk::Format) {
        let id = targets.colors.iter().flatten().next().or(targets.depth.as_ref()).map_or(0, |t| t.0);
        let key = self.images.get(id).key;
        (key.cpu, key.layout.width, key.layout.height, key.vk)
    }

    fn present(&mut self, mem: &mut Memory, cpu: u64) -> Result<()> {
        let Some(id) = self.images.drawn_at(cpu) else { return Ok(()) };
        self.images.ready(&mut self.vk, mem, id)?;
        // `ready` kan ontdekken dat het programma er zelf overheen geschreven heeft.
        if !self.images.get(id).modified {
            return Ok(());
        }
        let key = self.images.get(id).key;
        let extent = (key.layout.width as usize, key.layout.height as usize);
        let size = extent.0 as u64 * extent.1 as u64 * u64::from(key.layout.bytes);
        // Buffers van eerdere beelden hergebruiken; er zijn er nooit meer dan een paar nodig.
        let buffer = match self.shots.iter().position(|s| s.cpu == cpu || self.shots.len() >= 4) {
            Some(i) => {
                let old = self.shots.remove(i).expect("net gevonden");
                self.vk.wait(old.serial)?;
                if old.size == size {
                    old.buffer
                } else {
                    self.vk.discard(Garbage::Buffer(old.buffer));
                    self.vk.buffer(size, true)?
                }
            }
            None => self.vk.buffer(size, true)?,
        };
        self.vk.pause();
        let cmd = self.vk.main()?;
        self.vk.barrier(cmd);
        self.trace(cmd)?;
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 })
            .image_extent(vk::Extent3D { width: key.layout.width, height: key.layout.height, depth: 1 });
        // SAFETY: de buffer past precies om het beeld.
        unsafe { self.vk.device.cmd_copy_image_to_buffer(cmd, self.images.get(id).vk, vk::ImageLayout::GENERAL, buffer.vk, &[region]) };
        self.images.trim(&mut self.vk, mem, 2 << 30)?;
        let serial = self.send()?;
        if self.trail.on {
            self.vk.wait(serial)?;
        }
        self.trail.images(&mut self.images);
        self.trail.finish(&mut self.vk);
        self.images.log = self.trail.on.then(Vec::new);
        self.shots.push_back(Shot { cpu, buffer, size, extent, format: key.vk, serial });
        Ok(())
    }

    /// Ruwe beeldpunten van het laatst aangeboden beeld op dit adres, in de volgorde van het geheugen.
    fn picture(&mut self, cpu: u64) -> Option<(usize, usize, Vec<u8>)> {
        let shot = self.shots.iter().find(|s| s.cpu == cpu)?;
        self.vk.wait(shot.serial).ok()?;
        if shot.format == vk::Format::UNDEFINED {
            return None;
        }
        // SAFETY: de videokaart is klaar met schrijven.
        let data = unsafe { std::slice::from_raw_parts(shot.buffer.piece.host, shot.size as usize) }.to_vec();
        Some((shot.extent.0, shot.extent.1, data))
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        // SAFETY: eerst wachten tot alles klaar is; daarna gebruikt niemand deze spullen nog.
        unsafe {
            for p in self.improver.stop() {
                self.vk.device.destroy_pipeline(p, None);
            }
            let _ = self.vk.device.device_wait_idle();
            self.images.clear(&mut self.vk);
            for (_, s) in self.stored.drain() {
                if let Spot::Own(buffer) = s.spot {
                    self.vk.discard(Garbage::Buffer(buffer));
                }
            }
            for s in self.shots.drain(..) {
                self.vk.discard(Garbage::Buffer(s.buffer));
            }
            let mut views: Vec<_> = self.nothing.drain().map(|(_, v)| v).collect();
            for (image, piece) in self.empties.drain(..) {
                self.vk.discard(Garbage::Image(image, piece, std::mem::take(&mut views)));
            }
            let d = &self.vk.device;
            self.computers.values().for_each(|p| d.destroy_pipeline(*p, None));
            self.pipelines.values().flatten().for_each(|p| d.destroy_pipeline(*p, None));
            for (set, layout) in self.layouts.values() {
                d.destroy_pipeline_layout(*layout, None);
                d.destroy_descriptor_set_layout(*set, None);
            }
            self.samplers.values().for_each(|s| d.destroy_sampler(*s, None));
            self.programs.values().for_each(|p| p.modules.borrow().values().for_each(|m| d.destroy_shader_module(*m, None)));
        }
    }
}

/// Maakt een tekenprogramma. Kan op elke thread.
pub fn build(device: &ash::Device, cache: vk::PipelineCache, key: &PipelineKey, flags: vk::PipelineCreateFlags) -> Result<vk::Pipeline> {
    let mut stages = vec![vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::VERTEX).module(key.shaders[0]).name(c"main")];
    if key.shaders[1] != vk::ShaderModule::null() {
        stages.push(vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::FRAGMENT).module(key.shaders[1]).name(c"main"));
    }
    let slot = |b: u32| key.bindings.iter().position(|x| x.0 == b).unwrap_or(0) as u32;
    let attributes: Vec<_> = key.inputs.iter().map(|(location, format, b, offset)| vk::VertexInputAttributeDescription { location: *location, binding: slot(*b), format: *format, offset: *offset }).collect();
    let bindings: Vec<_> = key
        .bindings
        .iter()
        .enumerate()
        .map(|(i, (_, per, _))| vk::VertexInputBindingDescription { binding: i as u32, stride: 0, input_rate: if *per { vk::VertexInputRate::INSTANCE } else { vk::VertexInputRate::VERTEX } })
        .collect();
    let divisors: Vec<_> = key
        .bindings
        .iter()
        .enumerate()
        .filter(|(_, b)| b.1 && b.2 != 1)
        .map(|(i, b)| vk::VertexInputBindingDivisorDescriptionEXT { binding: i as u32, divisor: b.2 })
        .collect();
    let mut by = vk::PipelineVertexInputDivisorStateCreateInfoEXT::default().vertex_binding_divisors(&divisors);
    let mut input = vk::PipelineVertexInputStateCreateInfo::default().vertex_attribute_descriptions(&attributes).vertex_binding_descriptions(&bindings);
    if !divisors.is_empty() {
        input = input.push_next(&mut by);
    }
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default().topology(key.topology);
    let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .depth_clamp_enable(key.clamp)
        .polygon_mode([vk::PolygonMode::POINT, vk::PolygonMode::LINE, vk::PolygonMode::FILL, vk::PolygonMode::FILL][key.fill as usize & 3])
        .line_width(1.0);
    let samples = vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1).alpha_to_coverage_enable(key.coverage);
    let depth = vk::PipelineDepthStencilStateCreateInfo::default().max_depth_bounds(1.0);
    let blends: Vec<_> = key
        .blends
        .iter()
        .zip(&key.targets)
        .map(|(b, format)| {
            let whole = matches!(formats::number(*format), Number::Int | Number::Uint);
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(b.on && !whole)
                .color_blend_op(equation(b.color[0]))
                .src_color_blend_factor(factor(b.color[1]))
                .dst_color_blend_factor(factor(b.color[2]))
                .alpha_blend_op(equation(b.alpha[0]))
                .src_alpha_blend_factor(factor(b.alpha[1]))
                .dst_alpha_blend_factor(factor(b.alpha[2]))
                .color_write_mask(vk::ColorComponentFlags::from_raw((0..4).map(|c| (b.mask >> (c * 4) & 1) << c).sum()))
        })
        .collect();
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blends).logic_op_enable(key.logic.is_some()).logic_op(vk::LogicOp::from_raw(key.logic.unwrap_or(3) as i32));
    use vk::DynamicState as D;
    let mut changing = vec![
        D::VIEWPORT,
        D::SCISSOR,
        D::BLEND_CONSTANTS,
        D::DEPTH_BIAS,
        D::DEPTH_BIAS_ENABLE,
        D::STENCIL_COMPARE_MASK,
        D::STENCIL_WRITE_MASK,
        D::STENCIL_REFERENCE,
        D::STENCIL_TEST_ENABLE,
        D::STENCIL_OP,
        D::CULL_MODE,
        D::FRONT_FACE,
        D::DEPTH_TEST_ENABLE,
        D::DEPTH_WRITE_ENABLE,
        D::DEPTH_COMPARE_OP,
        D::PRIMITIVE_RESTART_ENABLE,
    ];
    if !key.bindings.is_empty() {
        changing.push(D::VERTEX_INPUT_BINDING_STRIDE);
    }
    let changing = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&changing);
    let mut rendering = vk::PipelineRenderingCreateInfo::default()
        .color_attachment_formats(&key.targets)
        .depth_attachment_format(key.depth)
        .stencil_attachment_format(if key.stencil { key.depth } else { vk::Format::UNDEFINED });
    let info = vk::GraphicsPipelineCreateInfo::default()
        .flags(flags)
        .stages(&stages)
        .vertex_input_state(&input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&samples)
        .depth_stencil_state(&depth)
        .color_blend_state(&blend)
        .dynamic_state(&changing)
        .layout(key.layout)
        .push_next(&mut rendering);
    // SAFETY: alle onderdelen zijn hierboven compleet ingevuld.
    let made = unsafe { device.create_graphics_pipelines(cache, &[info], None) };
    made.map(|p| p[0]).map_err(|(_, e)| e)
}

/// Ingang zonder buffer: altijd (0, 0, 0, 1).
const FIXED: u32 = 16;

type Inputs = (Vec<(u32, vk::Format, u32, u32)>, Vec<(u32, bool, u32)>, Vec<(Number, bool)>);

/// Hoe de gegevens van hoekpunten in het geheugen liggen, voor wat de shader gebruikt.
fn inputs(regs: &Regs, used: u32) -> Go<Inputs> {
    let (mut inputs, mut bindings, mut options) = (Vec::new(), Vec::<(u32, bool, u32)>::new(), Vec::new());
    for n in 0..32 - used.leading_zeros() {
        options.push((Number::Float, false));
        if used >> n & 1 == 0 {
            continue;
        }
        let v = regs[0x458 + n as usize];
        let b = v & 31;
        let config = 0x700 + (b as usize & 15) * 4;
        let mut input = (n, vk::Format::R32G32B32A32_SFLOAT, FIXED, 0);
        if v >> 6 & 1 == 0 && b < 16 && regs[config] >> 12 & 1 != 0 && v >> 21 & 63 != 0 {
            let (size, kind) = (v >> 21 & 63, v >> 27 & 7);
            let format = formats::vertex(size, kind, v >> 31 != 0).ok_or_else(|| format!("hoekpuntformaat {size:#x} soort {kind}"))?;
            options[n as usize] = (format.number, format.three);
            input = (n, format.vk, b, v >> 7 & 0x3FFF);
        }
        if input.3 > 2047 {
            return Err("hoekpunt met gegevens ver uit elkaar".into());
        }
        if !bindings.iter().any(|x| x.0 == input.2) {
            let per = input.2 != FIXED && regs[0x620 + input.2 as usize] & 1 != 0;
            bindings.push((input.2, per, if per { regs[config + 3] } else { 1 }));
        }
        inputs.push(input);
    }
    Ok((inputs, bindings, options))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rework {
    None,
    Quads,
    QuadStrip,
    Loop,
}

/// Ruimte erachter, zodat het laatste gegeven erbuiten mag lopen.
fn padded(mut raw: Vec<u8>) -> (Vec<u8>, Range) {
    raw.resize(raw.len() + 16, 0);
    (raw, (0, 0, 0))
}

fn topology(v: u32) -> Go<(vk::PrimitiveTopology, Rework)> {
    use vk::PrimitiveTopology as T;
    Ok(match v {
        0 => (T::POINT_LIST, Rework::None),
        1 => (T::LINE_LIST, Rework::None),
        2 => (T::LINE_STRIP, Rework::Loop),
        3 => (T::LINE_STRIP, Rework::None),
        4 => (T::TRIANGLE_LIST, Rework::None),
        5 => (T::TRIANGLE_STRIP, Rework::None),
        6 | 9 => (T::TRIANGLE_FAN, Rework::None),
        7 => (T::TRIANGLE_LIST, Rework::Quads),
        8 => (T::TRIANGLE_LIST, Rework::QuadStrip),
        _ => return Err(format!("vorm {v}").into()),
    })
}

fn strips(t: vk::PrimitiveTopology) -> bool {
    matches!(t, vk::PrimitiveTopology::LINE_STRIP | vk::PrimitiveTopology::TRIANGLE_STRIP | vk::PrimitiveTopology::TRIANGLE_FAN)
}

/// Vormen die Vulkan niet kent, als driehoeken of lijnen.
fn arrange(list: Vec<u32>, how: Rework) -> Vec<u32> {
    match how {
        Rework::None => list,
        Rework::Quads => list.as_chunks::<4>().0.iter().flat_map(|[a, b, c, d]| [*a, *b, *c, *a, *c, *d]).collect(),
        Rework::QuadStrip => list.windows(4).step_by(2).flat_map(|w| [w[0], w[1], w[3], w[0], w[3], w[2]]).collect(),
        Rework::Loop => {
            let first = list.first().copied();
            list.into_iter().chain(first).collect()
        }
    }
}

/// Maakt indexen klaar en geeft (laagste, hoogste, aantal).
fn indexes(raw: &[u8], size: usize, how: Rework, restart: Option<u32>) -> (Vec<u8>, (u32, u32, u32)) {
    let out = if size == 4 { u32::MAX } else { 0xFFFF };
    let list: Vec<u32> = match size {
        1 => raw.iter().map(|b| u32::from(*b)).collect(),
        2 => raw.as_chunks::<2>().0.iter().map(|b| u32::from(u16::from_le_bytes(*b))).collect(),
        _ => raw.as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b)).collect(),
    };
    let (mut low, mut high) = (u32::MAX, 0);
    let mut list: Vec<u32> = list
        .into_iter()
        .map(|v| {
            if Some(v) == restart {
                return out;
            }
            (low, high) = (low.min(v), high.max(v));
            v
        })
        .collect();
    if how != Rework::None {
        list = arrange(list, how);
    }
    let count = list.len() as u32;
    let data = if size == 4 { list.iter().flat_map(|v| v.to_le_bytes()).collect() } else { list.iter().flat_map(|v| (*v as u16).to_le_bytes()).collect() };
    (data, (low, high, count))
}

fn blend(regs: &Regs, target: usize) -> Blend {
    // Eén masker voor alle doelen, of voor elk een eigen.
    let mask = regs[0x680 + if regs[0x3E4] & 1 != 0 { 0 } else { target }];
    let on = regs[0x4D8 + target] & 1 != 0;
    if !on {
        return Blend { mask, ..Blend::default() };
    }
    let (at, alpha) = if regs[0x4B9] & 1 != 0 { (0x781 + target * 8, [3, 4, 5]) } else { (0x4D0, [3, 4, 6]) };
    Blend { on, color: [regs[at], regs[at + 1], regs[at + 2]], alpha: alpha.map(|i| regs[at + i]), mask }
}

fn equation(v: u32) -> vk::BlendOp {
    match v {
        2 | 0x800A => vk::BlendOp::SUBTRACT,
        3 | 0x800B => vk::BlendOp::REVERSE_SUBTRACT,
        4 | 0x8007 => vk::BlendOp::MIN,
        5 | 0x8008 => vk::BlendOp::MAX,
        _ => vk::BlendOp::ADD,
    }
}

fn factor(v: u32) -> vk::BlendFactor {
    use vk::BlendFactor as F;
    match v {
        1 | 0x4000 => F::ZERO,
        3 | 0x4300 => F::SRC_COLOR,
        4 | 0x4301 => F::ONE_MINUS_SRC_COLOR,
        5 | 0x4302 => F::SRC_ALPHA,
        6 | 0x4303 => F::ONE_MINUS_SRC_ALPHA,
        7 | 0x4304 => F::DST_ALPHA,
        8 | 0x4305 => F::ONE_MINUS_DST_ALPHA,
        9 | 0x4306 => F::DST_COLOR,
        10 | 0x4307 => F::ONE_MINUS_DST_COLOR,
        11 | 0x4308 => F::SRC_ALPHA_SATURATE,
        16 | 0xC900 => F::SRC1_COLOR,
        17 | 0xC901 => F::ONE_MINUS_SRC1_COLOR,
        18 | 0xC902 => F::SRC1_ALPHA,
        19 | 0xC903 => F::ONE_MINUS_SRC1_ALPHA,
        0x21 | 0x61 | 0xC001 => F::CONSTANT_COLOR,
        0x22 | 0x62 | 0xC002 => F::ONE_MINUS_CONSTANT_COLOR,
        0x23 | 0x63 | 0xC003 => F::CONSTANT_ALPHA,
        0x24 | 0x64 | 0xC004 => F::ONE_MINUS_CONSTANT_ALPHA,
        _ => F::ONE,
    }
}

fn stencil_op(v: u32) -> vk::StencilOp {
    use vk::StencilOp as S;
    match v {
        2 | 0 => S::ZERO,
        3 | 0x1E01 => S::REPLACE,
        4 | 0x1E02 => S::INCREMENT_AND_CLAMP,
        5 | 0x1E03 => S::DECREMENT_AND_CLAMP,
        6 | 0x150A => S::INVERT,
        7 | 0x8507 => S::INCREMENT_AND_WRAP,
        8 | 0x8508 => S::DECREMENT_AND_WRAP,
        _ => S::KEEP,
    }
}

/// Alles wat per tekenopdracht mag verschillen zonder nieuwe pijplijn.
unsafe fn dynamic(d: &ash::Device, cmd: vk::CommandBuffer, regs: &Regs, targets: &Targets, scissor: vk::Rect2D, wide_depth: bool, restart: bool) {
    let v = |i: usize| regs.float(0x280 + i);
    let (sx, sy, sz, tx, ty, tz) = (v(0).abs(), v(1), v(2), v(3), v(4), v(5));
    let viewport = if regs[0x64B] & 1 != 0 && sx > 0.0 && sy != 0.0 {
        let near = if wide_depth { tz - sz } else { tz };
        vk::Viewport { x: tx - sx, y: ty - sy, width: sx * 2.0, height: sy * 2.0, min_depth: near.clamp(0.0, 1.0), max_depth: (tz + sz).clamp(0.0, 1.0) }
    } else {
        vk::Viewport { x: 0.0, y: 0.0, width: targets.extent.0 as f32, height: targets.extent.1 as f32, min_depth: 0.0, max_depth: 1.0 }
    };
    d.cmd_set_viewport(cmd, 0, &[viewport]);
    d.cmd_set_scissor(cmd, 0, &[scissor]);
    d.cmd_set_blend_constants(cmd, &std::array::from_fn(|i| regs.float(0x4C7 + i)));
    d.cmd_set_primitive_restart_enable(cmd, restart);
    // De chip telt de verschuiving dubbel.
    let bias = regs[0x372] & 1 != 0;
    d.cmd_set_depth_bias_enable(cmd, bias);
    d.cmd_set_depth_bias(cmd, regs.float(0x56F) / 2.0, 0.0, regs.float(0x55B));
    let cull = if regs[0x646] & 1 == 0 {
        vk::CullModeFlags::NONE
    } else {
        match regs[0x648] {
            0x404 => vk::CullModeFlags::FRONT,
            0x408 => vk::CullModeFlags::FRONT_AND_BACK,
            _ => vk::CullModeFlags::BACK,
        }
    };
    d.cmd_set_cull_mode(cmd, cull);
    let ccw = (regs[0x647] == 0x901) != (regs[0x4EB] >> 4 & 1 != 0);
    d.cmd_set_front_face(cmd, if ccw { vk::FrontFace::COUNTER_CLOCKWISE } else { vk::FrontFace::CLOCKWISE });
    let test = regs[0x4B3] & 1 != 0 && targets.depth.is_some();
    d.cmd_set_depth_test_enable(cmd, test);
    d.cmd_set_depth_write_enable(cmd, test && regs[0x4BA] & 1 != 0);
    d.cmd_set_depth_compare_op(cmd, compare(regs[0x4C3]));
    let stencil = regs[0x4E0] & 1 != 0 && targets.depth.is_some_and(|t| t.2.kind.has_stencil());
    d.cmd_set_stencil_test_enable(cmd, stencil);
    // (mislukt, diepte mislukt, gelukt, vergelijking, waarde, vergelijkmasker, schrijfmasker)
    let front = [0x4E1, 0x4E2, 0x4E3, 0x4E4, 0x4E5, 0x4E6, 0x4E7];
    let back = if regs[0x565] & 1 != 0 { [0x566, 0x567, 0x568, 0x569, 0x3D5, 0x3D7, 0x3D6] } else { front };
    for (face, r) in [(vk::StencilFaceFlags::FRONT, front), (vk::StencilFaceFlags::BACK, back)] {
        let r = r.map(|i| regs[i]);
        d.cmd_set_stencil_op(cmd, face, stencil_op(r[0]), stencil_op(r[2]), stencil_op(r[1]), compare(r[3]));
        d.cmd_set_stencil_reference(cmd, face, r[4] & 0xFF);
        d.cmd_set_stencil_compare_mask(cmd, face, r[5] & 0xFF);
        d.cmd_set_stencil_write_mask(cmd, face, r[6] & 0xFF);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quads_become_triangles() {
        assert_eq!(arrange((0..8).collect(), Rework::Quads), [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7]);
        assert_eq!(arrange((0..6).collect(), Rework::QuadStrip), [0, 1, 3, 0, 3, 2, 2, 3, 5, 2, 5, 4]);
        assert_eq!(arrange(vec![4, 5, 6], Rework::Loop), [4, 5, 6, 4]);
    }

    #[test]
    fn indexes_know_their_range_and_restart() {
        let (data, range) = indexes(&[3, 9, 255, 4], 1, Rework::None, Some(255));
        assert_eq!(data, [3, 0, 9, 0, 255, 255, 4, 0]);
        assert_eq!(range, (3, 9, 4));
    }
}
