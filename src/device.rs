//! Wat voor apparaat is dit, hoe snel is het, en welke consoles kan het dus aan?
//!
//! We meten de processor en de videochip zelf; een lijst met namen loopt altijd achter. De Lenovo
//! Legion Go is de maatstaf: 100% betekent even snel als die.

use crate::systems::{System, SYSTEMS};
use eframe::glow::{self, HasContext};
use serde::{Deserialize, Serialize};
use std::hint::black_box;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Handheld,
    Laptop,
    Desktop,
}

/// Wat het systeem over zichzelf vertelt.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub kind: Kind,
    /// Merk en type van een handheld, anders "Laptop" of "Desktop".
    pub name: String,
    pub cpu: String,
    pub threads: usize,
    pub memory_mb: u64,
    /// Of de processor alles kent wat onze eigen kern nodig heeft om snel te zijn.
    pub modern_cpu: bool,
}

/// Uitkomst van de meting; bewaard in de instellingen, zodat het maar één keer hoeft.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Measured {
    /// Voor welk apparaat dit geldt. Andere hardware: opnieuw meten.
    pub key: String,
    pub gpu: String,
    /// OpenGL-versie maal tien: 46 is 4.6.
    pub gl: u32,
    /// Miljoenen rondjes per seconde op één processorkern.
    pub cpu: u32,
    /// Miljarden berekeningen per seconde van de videochip; 0 als die er niet is.
    pub gflops: u32,
}

/// Wat `cpu_speed` op een Legion Go geeft. Geschat: gemeten op een Xeon van 2,6 GHz en omgerekend met
/// bekende Geekbench-cijfers. Vervangen zodra er een meting van een echte Legion Go is.
const LEGION_GO: u32 = 155;

/// Wat een console vraagt: eerst wat minimaal nodig is, dan wat prettig is.
struct Need {
    /// Procent van een Legion Go.
    cpu: [u32; 2],
    gflops: [u32; 2],
    memory_mb: [u64; 2],
    threads: [usize; 2],
    gl: u32,
}

/// Ruwe grenzen; de ene game is zwaarder dan de andere.
fn need(system: &System) -> Need {
    let n = |cpu, gflops, memory_mb, threads, gl| Need { cpu, gflops, memory_mb, threads, gl };
    match system.id {
        "switch" => n([45, 65], [300, 800], [6000, 10000], [4, 8], 43),
        "wiiu" => n([30, 45], [200, 600], [3500, 7000], [4, 4], 45),
        "xbox" => n([45, 65], [150, 400], [3500, 6000], [4, 4], 40),
        "ps2" => n([30, 45], [100, 300], [3500, 6000], [2, 4], 33),
        "gamecube" | "wii" => n([30, 45], [80, 250], [1900, 3500], [2, 4], 33),
        "n64" | "ps1" | "dreamcast" | "psp" | "nds" => n([18, 30], [30, 100], [1500, 3000], [2, 2], 33),
        _ => n([8, 15], [0, 0], [900, 1900], [1, 2], 0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub enum Level {
    Good,
    Tight,
    Impossible,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub level: Level,
    /// Waarom niet (of maar net), in gewone taal.
    pub reasons: Vec<String>,
}

impl Verdict {
    pub fn text(&self) -> String {
        let word = match self.level {
            Level::Good => "goed te spelen",
            Level::Tight => "lichte games",
            Level::Impossible => "niet haalbaar",
        };
        if self.reasons.is_empty() { word.into() } else { format!("{word}: {}", self.reasons.join(", ")) }
    }
}

impl Measured {
    /// Snelheid van de processor in procenten van een Legion Go.
    pub fn percent(&self) -> u32 {
        (self.cpu as u64 * 100 / LEGION_GO as u64) as u32
    }
}

pub fn judge(device: &Device, measured: &Measured, system: &System) -> Verdict {
    let need = need(system);
    let mut found: Vec<(Level, String)> = Vec::new();
    let mut check = |have: u64, [low, good]: [u64; 2], text: &dyn Fn(u64) -> String| {
        if have < low {
            found.push((Level::Impossible, text(low)));
        } else if have < good {
            found.push((Level::Tight, text(good)));
        }
    };
    let percent = measured.percent() as u64;
    check(percent, need.cpu.map(u64::from), &|n| format!("processor haalt {percent}% van een Legion Go, nodig is {n}%"));
    check(measured.gflops as u64, need.gflops.map(u64::from), &|n| match measured.gflops {
        0 => "geen videochip met 3D gevonden (of de driver ontbreekt)".into(),
        g => format!("videochip haalt {g} GFLOPS, nodig is {n}"),
    });
    let gb = |mb: u64| format!("{:.0} GB", mb as f64 / 1000.0);
    check(device.memory_mb, need.memory_mb, &|n| format!("{} vrij te gebruiken geheugen, nodig is {}", gb(device.memory_mb), gb(n)));
    check(device.threads as u64, need.threads.map(|t| t as u64), &|n| format!("processor doet {} dingen tegelijk, nodig is {n}", device.threads));
    if measured.gflops > 0 && measured.gl < need.gl {
        let version = |v: u32| format!("{}.{}", v / 10, v % 10);
        found.push((Level::Tight, format!("videochip kent OpenGL {}, liefst {}", version(measured.gl), version(need.gl))));
    }
    if system.id == "switch" && !device.modern_cpu {
        found.push((Level::Impossible, "processor is te oud (kent geen AVX, FMA en BMI2)".into()));
    }
    // Alleen noemen wat de doorslag geeft.
    let level = found.iter().map(|f| f.0).fold(Level::Good, |a, b| if b > a { b } else { a });
    Verdict { level, reasons: found.into_iter().filter(|f| f.0 == level).map(|f| f.1).collect() }
}

/// Alle consoles met hun oordeel, wat kan eerst.
pub fn overview(device: &Device, measured: &Measured) -> Vec<(&'static System, Verdict)> {
    let mut all: Vec<_> = SYSTEMS.iter().map(|s| (s, judge(device, measured, s))).collect();
    all.sort_by_key(|(_, v)| v.level as u8);
    all
}

// ---- herkennen ----

/// Namen uit de firmware van het apparaat.
#[derive(Default)]
struct Board {
    vendor: String,
    product: String,
    version: String,
    family: String,
}

/// Apparaten die alleen een code als naam hebben.
const CODES: &[(&str, &str)] = &[
    ("83E1", "Lenovo Legion Go"),
    ("83L3", "Lenovo Legion Go S"),
    ("83N6", "Lenovo Legion Go S"),
    ("83Q2", "Lenovo Legion Go S"),
    ("83Q3", "Lenovo Legion Go S"),
    ("83N0", "Lenovo Legion Go 2"),
    ("83N1", "Lenovo Legion Go 2"),
    ("Jupiter", "Valve Steam Deck"),
    ("Galileo", "Valve Steam Deck OLED"),
    ("G1617-01", "GPD Win Mini"),
    ("G1617-02", "GPD Win Mini"),
    ("G1618-03", "GPD Win 3"),
    ("G1618-04", "GPD Win 4"),
    ("G1618-05", "GPD Win 5"),
    ("G1619-04", "GPD Win Max 2"),
    ("G1619-05", "GPD Win Max 2"),
    ("G0A1W", "Zotac Gaming Zone"),
    ("G1A1W", "Zotac Gaming Zone"),
    ("NEO-01", "Orange Pi Neo"),
];

fn handheld(board: &Board) -> Option<String> {
    if let Some((_, name)) = CODES.iter().find(|(code, _)| board.product == *code) {
        return Some((*name).into());
    }
    let fields = [&board.product, &board.version, &board.family];
    // (deel van de naam, merk om ervoor te zetten)
    const NAMES: [(&str, &str); 11] = [
        ("legion go", "Lenovo"),
        ("rog ally", "ASUS"),
        ("rog xbox ally", "ASUS"),
        ("claw", "MSI"),
        ("ayaneo", ""),
        ("onexplayer", ""),
        ("onexfly", ""),
        ("one xplayer", ""),
        ("aokzoe", ""),
        ("loki", "AYN"),
        ("nitro blaze", "Acer"),
    ];
    for field in fields {
        let lower = field.to_lowercase();
        if let Some((_, brand)) = NAMES.iter().find(|(part, _)| lower.contains(part)) {
            let model = without_code(field);
            return Some(if brand.is_empty() || lower.starts_with(&brand.to_lowercase()) { model } else { format!("{brand} {model}") });
        }
    }
    // AYANEO maakt ook kleine desktops; die heten AM01, AM02 of "Mini PC".
    let desktop = board.product.starts_with("AM0") || board.product.to_lowercase().contains("mini pc");
    (board.vendor.eq_ignore_ascii_case("ayaneo") && !desktop).then(|| format!("AYANEO {}", board.product))
}

/// "ROG Ally RC71L_RC71L" wordt "ROG Ally": typecodes achteraan zeggen de gebruiker niets.
fn without_code(name: &str) -> String {
    let code = |w: &str| w.len() >= 4 && w.chars().any(|c| c.is_ascii_digit()) && w.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    let words: Vec<&str> = name.split_whitespace().collect();
    let end = words.iter().rposition(|w| !code(w)).map_or(words.len(), |i| i + 1);
    words[..end].join(" ")
}

/// Bepaalt soort en naam; `portable` zegt of het systeem zichzelf een draagbaar apparaat noemt.
fn classify(board: &Board, portable: Kind) -> (Kind, String) {
    match (handheld(board), portable) {
        (Some(name), _) => (Kind::Handheld, name),
        (None, Kind::Handheld) => {
            let name = if board.product.starts_with(&board.vendor) { board.product.clone() } else { format!("{} {}", board.vendor, board.product) };
            (Kind::Handheld, if name.trim().is_empty() { "Handheld".into() } else { name.trim().into() })
        }
        (None, Kind::Laptop) => (Kind::Laptop, "Laptop".into()),
        (None, Kind::Desktop) => (Kind::Desktop, "Desktop".into()),
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::{Board, Kind};
    use std::fs::read_to_string;

    pub fn board() -> Board {
        let get = |name: &str| read_to_string(format!("/sys/class/dmi/id/{name}")).unwrap_or_default().trim().to_string();
        Board { vendor: get("sys_vendor"), product: get("product_name"), version: get("product_version"), family: get("product_family") }
    }

    pub fn portable() -> Kind {
        // Nummers uit de SMBIOS-beschrijving van de behuizing.
        match read_to_string("/sys/class/dmi/id/chassis_type").unwrap_or_default().trim() {
            "11" => Kind::Handheld,
            "8" | "9" | "10" | "14" | "30" | "31" | "32" => Kind::Laptop,
            _ => Kind::Desktop,
        }
    }

    pub fn memory_mb() -> u64 {
        let text = read_to_string("/proc/meminfo").unwrap_or_default();
        let kb = text.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok());
        kb.unwrap_or(0) * 1024 / 1_000_000
    }
}

#[cfg(windows)]
mod os {
    use super::{Board, Kind};
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Default)]
    struct MemoryStatus {
        length: u32,
        load: u32,
        total: u64,
        rest: [u64; 6],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegGetValueW(key: isize, sub: *const u16, value: *const u16, flags: u32, kind: *mut u32, data: *mut c_void, size: *mut u32) -> i32;
    }
    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn PowerDeterminePlatformRoleEx(version: u32) -> i32;
    }

    fn bios(name: &str) -> String {
        const LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
        const STRING: u32 = 2;
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, name) = (wide(r"HARDWARE\DESCRIPTION\System\BIOS"), wide(name));
        let mut text = [0u16; 256];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: beide namen eindigen op nul en `size` is de grootte van `text` in bytes.
        let result = unsafe { RegGetValueW(LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), STRING, std::ptr::null_mut(), text.as_mut_ptr().cast(), &mut size) };
        if result != 0 {
            return String::new();
        }
        let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
        String::from_utf16_lossy(&text[..end]).trim().to_string()
    }

    pub fn board() -> Board {
        Board { vendor: bios("SystemManufacturer"), product: bios("SystemProductName"), version: bios("SystemVersion"), family: bios("SystemFamily") }
    }

    pub fn portable() -> Kind {
        // SAFETY: geen voorwaarden. 2 = draagbaar, 8 = tablet.
        match unsafe { PowerDeterminePlatformRoleEx(2) } {
            2 | 8 => Kind::Laptop,
            _ => Kind::Desktop,
        }
    }

    pub fn memory_mb() -> u64 {
        let mut status = MemoryStatus { length: size_of::<MemoryStatus>() as u32, ..Default::default() };
        // SAFETY: `length` klopt met de grootte van de structuur.
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 { 0 } else { status.total / 1_000_000 }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod os {
    use super::{Board, Kind};

    pub fn board() -> Board {
        Board::default()
    }
    pub fn portable() -> Kind {
        Kind::Desktop
    }
    pub fn memory_mb() -> u64 {
        0
    }
}

#[cfg(target_arch = "x86_64")]
fn cpu_name() -> String {
    use std::arch::x86_64::__cpuid;
    if __cpuid(0x8000_0000).eax < 0x8000_0004 {
        return "onbekende processor".into();
    }
    let bytes: Vec<u8> = (2..=4)
        .flat_map(|n| {
            let r = __cpuid(0x8000_0000 + n);
            [r.eax, r.ebx, r.ecx, r.edx]
        })
        .flat_map(u32::to_le_bytes)
        .take_while(|b| *b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).split_whitespace().collect::<Vec<_>>().join(" ")
}
#[cfg(not(target_arch = "x86_64"))]
fn cpu_name() -> String {
    std::env::consts::ARCH.into()
}

/// Snel genoeg om bij elke start te doen.
pub fn detect() -> Device {
    let (kind, name) = classify(&os::board(), os::portable());
    Device {
        kind,
        name,
        cpu: cpu_name(),
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        memory_mb: os::memory_mb(),
        modern_cpu: crate::nx::fast_cpu(),
    }
}

// ---- meten ----

/// Eén rondje lijkt op wat een emulator doet: rekenen, kiezen, opzoeken in een tabel, breuken.
fn work(table: &[u32; 1 << 16], rounds: u32, seed: u32) -> u64 {
    let (mut x, mut sum, mut f) = (seed | 1, 0u64, 1.0f64);
    for _ in 0..rounds {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let v = table[(x >> 8) as usize & 0xFFFF];
        if v & 3 == 0 {
            sum = sum.rotate_left(7).wrapping_add(v as u64);
        } else {
            sum ^= (v as u64).wrapping_mul(x as u64);
        }
        f = f * 0.999 + (v & 0xFF) as f64;
        x = x.wrapping_add(sum as u32 & 0xFF);
    }
    sum ^ f.to_bits()
}

/// Miljoenen rondjes per seconde op één kern: het beste van een reeks korte metingen, want
/// zuinige processors gaan pas na even op volle snelheid draaien.
pub fn cpu_speed() -> u32 {
    let table: Box<[u32; 1 << 16]> =
        (0..1u32 << 16).map(|i| i.wrapping_mul(0x9E37_79B9).rotate_left(11)).collect::<Vec<_>>().try_into().expect("precies 65536");
    const ROUNDS: u32 = 1 << 20;
    let (start, mut best) = (Instant::now(), 0.0f64);
    while start.elapsed() < Duration::from_millis(700) {
        let turn = Instant::now();
        black_box(work(&table, black_box(ROUNDS), black_box(turn.elapsed().subsec_nanos())));
        best = best.max(ROUNDS as f64 / turn.elapsed().as_secs_f64());
    }
    (best / 1e6) as u32
}

pub fn gpu_name(gl: &glow::Context) -> String {
    // SAFETY: gewone OpenGL-aanroep op de actieve context.
    unsafe { gl.get_parameter_string(glow::RENDERER) }
}

/// Naam, OpenGL-versie en rekenkracht van de videochip. De context moet actief zijn.
pub fn gpu_speed(gl: &glow::Context) -> (String, u32, u32) {
    // SAFETY: gewone OpenGL-aanroepen op de actieve context.
    let (name, text) = unsafe { (gl.get_parameter_string(glow::RENDERER), gl.get_parameter_string(glow::VERSION)) };
    let es = text.contains("OpenGL ES");
    let digits: Vec<u32> = text.chars().filter(char::is_ascii_digit).take(2).filter_map(|c| c.to_digit(10)).collect();
    let version = match digits[..] {
        [a, b] => a * 10 + b,
        _ => 0,
    };
    let lower = name.to_lowercase();
    // Dan rekent de processor het beeld uit: er is geen videochip of geen driver.
    let software = ["llvmpipe", "softpipe", "swiftshader", "software", "gdi generic", "basic render"].iter().any(|s| lower.contains(s));
    if software {
        return (name, version, 0);
    }
    (name, version, measure_gpu(gl, es).unwrap_or(0))
}

fn measure_gpu(gl: &glow::Context, es: bool) -> Result<u32, String> {
    const SIZE: i32 = 1024;
    const LOOPS: u32 = 64;
    // Per rondje vier keer "maal en plus" op vier getallen.
    const FLOPS: f64 = (SIZE * SIZE) as f64 * LOOPS as f64 * 4.0 * 4.0 * 2.0;
    let head = if es { "#version 300 es\nprecision highp float;\n" } else { "#version 330 core\n" };
    let vertex = "void main() { gl_Position = vec4(float(gl_VertexID & 1) * 4.0 - 1.0, float(gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0); }";
    let fragment = format!(
        "uniform vec4 k; out vec4 color; void main() {{ vec4 a = gl_FragCoord.xyxy * k.x, b = a.yxwz + k, c = a + k.y, d = b - k.z;
         for (int i = 0; i < {LOOPS}; i++) {{ a = a * b + c; b = b * c + d; c = c * d + a; d = d * a + b; }} color = fract(a + b + c + d); }}"
    );
    // SAFETY: alles wat we maken ruimen we op, en de oude instellingen zetten we terug.
    unsafe {
        let program = gl.create_program()?;
        let mut shaders = Vec::new();
        for (kind, source) in [(glow::VERTEX_SHADER, vertex), (glow::FRAGMENT_SHADER, &fragment)] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{head}{source}"));
            gl.compile_shader(shader);
            gl.attach_shader(program, shader);
            shaders.push(shader);
        }
        gl.link_program(program);
        let linked = gl.get_program_link_status(program);
        let log = gl.get_program_info_log(program);
        shaders.into_iter().for_each(|s| gl.delete_shader(s));
        if !linked {
            gl.delete_program(program);
            return Err(log);
        }
        let (array, target, buffer) = (gl.create_vertex_array()?, gl.create_framebuffer()?, gl.create_renderbuffer()?);
        let old_target = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
        let mut view = [0; 4];
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut view);
        let (scissor, blend) = (gl.is_enabled(glow::SCISSOR_TEST), gl.is_enabled(glow::BLEND));
        gl.disable(glow::SCISSOR_TEST);
        gl.disable(glow::BLEND);
        gl.bind_renderbuffer(glow::RENDERBUFFER, Some(buffer));
        gl.renderbuffer_storage(glow::RENDERBUFFER, glow::RGBA8, SIZE, SIZE);
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target));
        gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(buffer));
        gl.viewport(0, 0, SIZE, SIZE);
        gl.bind_vertex_array(Some(array));
        gl.use_program(Some(program));
        let place = gl.get_uniform_location(program, "k");
        let (start, mut best, mut draws) = (Instant::now(), 0.0f64, 1);
        let mut step = 0;
        while start.elapsed() < Duration::from_millis(500) || step < 2 {
            step += 1;
            let turn = Instant::now();
            gl.uniform_4_f32(place.as_ref(), 0.0007, 0.001 * step as f32, 0.0003, 0.0001);
            (0..draws).for_each(|_| gl.draw_arrays(glow::TRIANGLES, 0, 3));
            // Pas als we een beeldpunt teruglezen weten we zeker dat hij klaar is.
            let mut pixel = [0; 4];
            gl.read_pixels(0, 0, 1, 1, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut pixel)));
            let took = turn.elapsed().as_secs_f64();
            // De eerste keer telt niet mee: dan wordt de shader nog omgezet.
            if step > 1 {
                best = best.max(FLOPS * draws as f64 / took);
            }
            if took < 0.02 && draws < 4096 {
                draws *= 2;
            }
        }
        gl.use_program(None);
        gl.bind_vertex_array(None);
        gl.bind_framebuffer(glow::FRAMEBUFFER, old_target);
        gl.bind_renderbuffer(glow::RENDERBUFFER, None);
        gl.viewport(view[0], view[1], view[2], view[3]);
        if scissor {
            gl.enable(glow::SCISSOR_TEST);
        }
        if blend {
            gl.enable(glow::BLEND);
        }
        gl.delete_renderbuffer(buffer);
        gl.delete_framebuffer(target);
        gl.delete_vertex_array(array);
        gl.delete_program(program);
        Ok((best / 1e9).clamp(1.0, 1e6) as u32)
    }
}

impl Device {
    /// Verandert als er andere hardware in zit.
    pub fn key(&self, gpu: &str) -> String {
        format!("{} | {} | {} | {gpu}", self.name, self.cpu, self.memory_mb / 1000)
    }

    pub fn summary(&self, measured: Option<&Measured>) -> String {
        let mut text = format!("{} · {} threads · {:.0} GB geheugen", self.cpu, self.threads, self.memory_mb as f64 / 1000.0);
        if let Some(m) = measured {
            text += &format!("\n{}\nProcessor: {}% van een Lenovo Legion Go (schatting)", m.gpu, m.percent());
            text += &if m.gflops > 0 { format!(" · videochip: {} GFLOPS", m.gflops) } else { " · geen videochip met 3D".into() };
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(vendor: &str, product: &str, version: &str) -> Board {
        Board { vendor: vendor.into(), product: product.into(), version: version.into(), family: String::new() }
    }

    #[test]
    fn known_handhelds_get_their_name() {
        for (vendor, product, version, name) in [
            ("LENOVO", "83E1", "Legion Go 8APU1", "Lenovo Legion Go"),
            ("LENOVO", "onbekend", "Legion Go S 8ARP1", "Lenovo Legion Go S"),
            ("LENOVO", "onbekend", "Legion Go 8APU1", "Lenovo Legion Go"),
            ("ASUSTeK COMPUTER INC.", "ROG Ally RC71L_RC71L", "1.0", "ASUS ROG Ally"),
            ("ASUSTeK COMPUTER INC.", "ROG Ally X RC72LA_RC72LA", "1.0", "ASUS ROG Ally X"),
            ("ASUSTeK COMPUTER INC.", "ROG Xbox Ally X RC73XA_RC73XA", "1.0", "ASUS ROG Xbox Ally X"),
            ("Valve", "Jupiter", "1", "Valve Steam Deck"),
            ("Valve", "Galileo", "1", "Valve Steam Deck OLED"),
            ("Micro-Star International Co., Ltd.", "Claw 8 AI+ A2VM", "REV:1.0", "MSI Claw 8 AI+"),
            ("AYANEO", "AYANEO 2S", "", "AYANEO 2S"),
            ("AYANEO", "FLIP DS", "", "AYANEO FLIP DS"),
            ("GPD", "G1618-04", "", "GPD Win 4"),
            ("ONE-NETBOOK", "ONEXPLAYER X1", "", "ONEXPLAYER X1"),
        ] {
            assert_eq!(classify(&board(vendor, product, version), Kind::Laptop), (Kind::Handheld, name.to_string()));
        }
    }

    #[test]
    fn other_computers_are_laptop_or_desktop() {
        let thinkpad = board("LENOVO", "21CB", "ThinkPad X1 Carbon Gen 10");
        assert_eq!(classify(&thinkpad, Kind::Laptop), (Kind::Laptop, "Laptop".into()));
        let pc = board("To Be Filled By O.E.M.", "To Be Filled By O.E.M.", "");
        assert_eq!(classify(&pc, Kind::Desktop), (Kind::Desktop, "Desktop".into()));
        assert_eq!(classify(&board("AYANEO", "AM01", ""), Kind::Desktop).0, Kind::Desktop);
        assert_eq!(classify(&board("Nieuw", "Speler 1", ""), Kind::Handheld), (Kind::Handheld, "Nieuw Speler 1".into()));
    }

    fn example(percent: u32, gflops: u32, memory_mb: u64, threads: usize) -> (Device, Measured) {
        let device = Device { kind: Kind::Laptop, name: "Laptop".into(), cpu: String::new(), threads, memory_mb, modern_cpu: true };
        (device, Measured { cpu: LEGION_GO * percent / 100 + 1, gflops, gl: 46, ..Default::default() })
    }

    #[test]
    fn verdicts_follow_the_hardware() {
        let levels = |(d, m): (Device, Measured)| SYSTEMS.iter().map(|s| (s.id, judge(&d, &m, s).level)).collect::<Vec<_>>();
        // Legion Go: 16 GB, waarvan een deel voor de videochip is.
        assert!(levels(example(100, 2500, 12_500, 16)).iter().all(|(_, l)| *l == Level::Good));
        // Zwakke laptop van tien jaar oud
        let old = levels(example(25, 150, 4_000, 4));
        for (id, wanted) in [("switch", Level::Impossible), ("ps2", Level::Impossible), ("ps1", Level::Tight), ("snes", Level::Good)] {
            assert!(old.contains(&(id, wanted)), "{id}: {old:?}");
        }
        let (mut device, measured) = example(100, 0, 16_000, 16);
        device.modern_cpu = false;
        let verdict = judge(&device, &measured, crate::systems::get("switch").unwrap());
        assert_eq!((verdict.level, verdict.reasons.len()), (Level::Impossible, 2), "{verdict:?}");
        assert_eq!(overview(&device, &measured)[0].1.level, Level::Tight);
    }

    #[test]
    fn this_computer_is_recognised() {
        let device = detect();
        println!("{device:?}");
        assert!(device.memory_mb > 500 && device.threads > 0 && !device.cpu.is_empty() && !device.name.is_empty());
        let speed = cpu_speed();
        println!("{speed} miljoen rondjes per seconde");
        assert!(speed > 1);
    }
}
