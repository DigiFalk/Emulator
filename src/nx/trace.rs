//! Verslag van wat een programma doet en waar het op wacht, om te zien wat er nog ontbreekt.
//! Er komen geen bestanden van het spel of van de gebruiker in: alleen namen, nummers, adressen en
//! de logregels die het spel zelf schrijft.

use super::kernel::{Machine, Object, Pulse, State, Wait};
use std::collections::{HashMap, VecDeque};
use std::fmt::Write;

/// Zoveel verschillende aanroepen tonen we, de laatste onderaan.
const SHOWN: usize = 100;
/// Zoveel tekst van het spel zelf bewaren we, de laatste.
const SAID: usize = 4000;
const DEPTH: usize = 10;
/// Zoveel regels van het verloop bewaren we: een kwartier.
const HISTORY: usize = 300;

#[derive(Default)]
pub struct Calls {
    /// Per soort aanroep: hoe vaak, en wanneer voor het laatst.
    seen: HashMap<(String, u32), (u64, u64)>,
    turn: u64,
    said: String,
    /// Het verloop: een regel per verslag.
    history: VecDeque<String>,
    compiled: u64,
}

impl Calls {
    pub fn add(&mut self, what: String, result: u32) {
        self.turn += 1;
        if self.seen.len() < 2000 || self.seen.contains_key(&(what.clone(), result)) {
            let entry = self.seen.entry((what, result)).or_default();
            *entry = (entry.0 + 1, self.turn);
        }
    }

    /// Het spel schreef zelf iets in het logboek.
    pub fn say(&mut self, text: &str) {
        self.said.push_str(text);
        if self.said.len() > SAID * 2 {
            let from = (self.said.len() - SAID..).find(|i| self.said.is_char_boundary(*i)).unwrap_or(0);
            self.said.drain(..from);
        }
    }

    fn list(&self, out: &mut String) {
        let mut all: Vec<_> = self.seen.iter().collect();
        all.sort_by_key(|(_, (_, last))| *last);
        for ((what, result), (count, _)) in &all[all.len().saturating_sub(SHOWN)..] {
            let _ = write!(out, "  {count:>7}x {what}");
            let _ = if *result == 0 { writeln!(out) } else { writeln!(out, " -> fout {result:#x}") };
        }
    }
}

impl Machine {
    fn place(&self, addr: u64) -> String {
        match self.modules.iter().rev().find(|(_, start, end)| (*start..*end).contains(&addr)) {
            Some((name, start, _)) => format!("{name}+{:#x}", addr - start),
            None => format!("{addr:#x}"),
        }
    }

    /// De functies die elkaar aanriepen, via de keten van stapelkaders.
    fn path(&mut self, pc: u64, lr: u64, mut frame: u64) -> String {
        let mut out = vec![self.place(pc), self.place(lr)];
        while out.len() < DEPTH && frame != 0 && frame.is_multiple_of(8) {
            let (Ok(next), Ok(back)) = (self.mem.read(frame), self.mem.read(frame.wrapping_add(8))) else { break };
            let (next, back) = (u64::from_le_bytes(next), u64::from_le_bytes(back));
            if back == 0 || next <= frame {
                break;
            }
            if back != lr {
                out.push(self.place(back));
            }
            frame = next;
        }
        out.join(" < ")
    }

    /// Alles wat helpt om te zien waarom een programma niet verder komt.
    pub fn report(&mut self) -> String {
        let secs = self.began.map_or(0.0, |t| t.elapsed().as_secs_f64()).max(0.001);
        let (shown, missed) = self.shown();
        let mut out = format!(
            "Tijd: {secs:.1} s\nInstructies: {} ({:.0} miljoen/s)\nVertaald: {} stukken code\nBeelden gemaakt: {} ({:.1}/s)\nBeelden getoond: {shown} ({:.1}/s), niet op tijd: {missed}\n",
            self.instructions,
            self.instructions as f64 / secs / 1e6,
            self.compiled(),
            self.frames(),
            self.frames() as f64 / secs,
            shown as f64 / secs,
        );
        self.gaps().for_each(|gap| {
            let _ = writeln!(out, "Ontbreekt nog: {gap}");
        });
        if !self.os.calls.said.is_empty() {
            let _ = writeln!(out, "Het spel schreef zelf:");
            self.os.calls.said.lines().filter(|l| !l.trim().is_empty()).for_each(|line| {
                let _ = writeln!(out, "  {line}");
            });
        }
        let late = self.os.audio.late();
        let Pulse { longest, mixed, rushed, dropped, slowest: (slow, what, number), .. } = self.pulse;
        self.pulse.slowest = Default::default();
        let (asked, service) = std::mem::take(&mut self.os.slowest);
        (self.pulse.longest, self.pulse.mixed, self.pulse.rushed, self.pulse.dropped) = Default::default();
        let _ = writeln!(out, "Beurten voor het geluid: langste wachttijd {:.1} ms, {rushed} van {mixed} stukjes in een ruk ingehaald, {dropped} keer geluid vervallen, {late} keer kwam het vervolg van een stem te laat", longest.as_secs_f64() * 1000.0);
        let from = out.len();
        self.os.gpu.report(&mut self.mem, self.os.display.black, &mut out);
        // Dezelfde cijfers van eerder, om te zien wanneer het haperde.
        let compiled = self.compiled();
        let calls = &mut self.os.calls;
        if let Some(line) = out[from..].lines().find(|l| l.starts_with("Laatste ")) {
            let fresh = compiled - std::mem::replace(&mut calls.compiled, compiled);
            calls.history.push_back(format!("{secs:>7.1} s: {}, {fresh} nieuwe stukken spelcode, {dropped} keer geluid vervallen, traagste stap {} ms ({what} {number:#x}), traagste dienst {} ms ({service})", line.split_once(": ").map_or(line, |l| l.1), slow.as_millis(), asked.as_millis()));
            if calls.history.len() > HISTORY {
                calls.history.pop_front();
            }
        }
        let _ = writeln!(out, "Threads:");
        for slot in 0..self.threads.len() {
            let Some(thread) = &self.threads[slot] else { continue };
            let doing = match &thread.state {
                _ if thread.paused => "stilgezet".into(),
                State::Created => "nog niet gestart".into(),
                State::Ready if thread.reading.is_some() => "leest een bestand".into(),
                State::Ready if thread.chip.is_some() => "wacht op de videochip".into(),
                State::Ready => "bezig".into(),
                State::Waiting { on, until } => {
                    let what = match on {
                        Wait::Sleep => "slaapt".into(),
                        Wait::Lock { .. } => "wacht op een slot".into(),
                        Wait::Condition { .. } => "wacht op een conditie".into(),
                        Wait::Address(_) => "wacht op een adres".into(),
                        Wait::Objects(list) => format!("wacht op {}", list.iter().map(|o| self.what(o)).collect::<Vec<_>>().join(", ")),
                    };
                    what + if until.is_some() { " (met tijdslimiet)" } else { "" }
                }
            };
            let (id, priority, core, pc, lr, frame) = (thread.this.id, thread.priority, thread.core, thread.cpu.pc, thread.cpu.x[30], thread.cpu.x[29]);
            let path = self.path(pc, lr, frame);
            let _ = writeln!(out, "  {id} (belang {priority}, kern {core}): {doing}\n      {path}");
            if doing == "bezig" {
                let (x, sp) = (self.threads[slot].as_ref().map_or([0; 31], |t| t.cpu.x), self.threads[slot].as_ref().map_or(0, |t| t.cpu.sp));
                let list: Vec<_> = x.iter().enumerate().map(|(i, v)| format!("x{i}={}", self.place(*v))).collect();
                let _ = writeln!(out, "      {} sp={sp:#x}", list.join(" "));
            }
        }
        out.push_str("Verloop:\n");
        self.os.calls.history.iter().for_each(|line| {
            let _ = writeln!(out, "  {line}");
        });
        out.push_str("Laatste soorten aanroepen:\n");
        self.os.calls.list(&mut out);
        out
    }

    fn what(&self, object: &Object) -> String {
        match object {
            Object::Thread(t) => format!("thread {}", t.id),
            Object::Event(e) => self.os.origins.iter().find(|(known, _)| known.same(e)).map_or("een eigen sein".into(), |(_, from)| format!("sein van {from}")),
            Object::Session(_) => "een dienst".into(),
            _ => "iets anders".into(),
        }
    }
}
