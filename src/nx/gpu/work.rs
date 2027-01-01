//! Houdt bij wat de videochip tekent en wat hij overslaat, voor het verslag.

use ash::vk;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::time::{Duration, Instant};

/// Zoveel tekendoelen en redenen komen er in het verslag.
const SHOWN: usize = 90;

/// Adres, breedte, hoogte en formaat.
type Target = (u64, u32, u32, vk::Format);

/// Alles wat er in één beeld gebeurde.
#[derive(Default)]
struct Picture {
    /// Getekend, gewist, gekopieerd; in volgorde van gebruik.
    targets: Vec<(Target, [u32; 3])>,
    lost: BTreeMap<String, u32>,
}

/// Hoe snel het ging sinds het vorige verslag.
#[derive(Default)]
struct Speed {
    since: Option<Instant>,
    pictures: u32,
    last: Option<Instant>,
    worst: Duration,
    /// Opdrachten van het programma verwerken, en daarvan het maken van tekenprogramma's.
    busy: Duration,
    built: (u32, Duration),
}

#[derive(Default)]
pub struct Work {
    /// Liever een voorwerp dat iets later verschijnt dan een spel dat stilvalt.
    pub hasty: bool,
    /// Tekenopdrachten die daarom zijn overgeslagen.
    pub skipped: u32,
    pub card: String,
    total: [u64; 4],
    now: Picture,
    last: Picture,
    shown: String,
    /// Gelezen woorden uit de opdrachtstroom, en uitgevoerde macro's.
    pub words: u64,
    pub macros: u64,
    /// Gestarte rekenprogramma's.
    pub computed: u64,
    speed: Speed,
}

#[derive(Clone, Copy)]
pub enum Kind {
    Draw,
    Clear,
    Blit,
}

impl Work {
    pub fn did(&mut self, kind: Kind, target: Target) {
        self.total[kind as usize] += 1;
        let at = self.now.targets.iter().position(|t| t.0 == target);
        let at = at.unwrap_or_else(|| {
            self.now.targets.push((target, [0; 3]));
            self.now.targets.len() - 1
        });
        self.now.targets[at].1[kind as usize] += 1;
        if self.now.targets.len() > 1000 {
            self.now.targets.clear();
        }
    }

    pub fn lost(&mut self, why: &str) {
        self.total[3] += 1;
        if let Some(n) = self.now.lost.get_mut(why) {
            *n += 1;
        } else if self.now.lost.len() < 200 {
            self.now.lost.insert(why.into(), 1);
        }
    }

    pub fn busy(&mut self, time: Duration) {
        self.speed.busy += time;
    }
    pub fn built(&mut self, time: Duration) {
        self.speed.built = (self.speed.built.0 + 1, self.speed.built.1 + time);
    }

    /// Snelheid sinds het vorige verslag; daarna begint het tellen opnieuw.
    pub fn speed(&mut self, waited: Duration, converted: u32, prepared: [(u32, Duration); 2], out: &mut String) {
        let now = Instant::now();
        let old = std::mem::take(&mut self.speed);
        (self.speed.since, self.speed.last) = (Some(now), old.last);
        let Some(since) = old.since else { return };
        let secs = (now - since).as_secs_f64().max(0.001);
        let share = |d: Duration| d.as_secs_f64() * 100.0 / secs;
        let _ = writeln!(
            out,
            "Laatste {secs:.1} s: {:.1} beelden/s, langste beeld {} ms, videochip {:.0}% van de tijd (wachten op de videokaart {:.0}%), {} tekenprogramma's gemaakt in {} ms, {converted} beelden omgezet, {} plaatjes geladen in {} ms, {} shaders vertaald in {} ms, {} tekenopdrachten uitgesteld",
            f64::from(old.pictures) / secs,
            old.worst.as_millis(),
            share(old.busy),
            share(waited),
            old.built.0,
            old.built.1.as_millis(),
            prepared[0].0,
            prepared[0].1.as_millis(),
            prepared[1].0,
            prepared[1].1.as_millis(),
            std::mem::take(&mut self.skipped)
        );
    }

    /// Het programma biedt een beeld aan; `drawn` zegt of de videokaart het getekend heeft.
    pub fn presented(&mut self, cpu: u64, drawn: bool) {
        self.shown = format!("{cpu:#x}, {}", if drawn { "getekend door de videokaart" } else { "niet door de videokaart getekend" });
        self.last = std::mem::take(&mut self.now);
        let now = Instant::now();
        self.speed.worst = self.speed.worst.max(self.speed.last.map_or(Duration::ZERO, |l| now - l));
        (self.speed.last, self.speed.pictures) = (Some(now), self.speed.pictures + 1);
    }

    /// De doelen van het laatste beeld: (adres, aantal beeldpunten).
    pub fn places(&self) -> Vec<(u64, u64)> {
        self.last.targets.iter().take(SHOWN).map(|((cpu, w, h, _), _)| (*cpu, u64::from(*w) * u64::from(*h))).collect()
    }

    /// `filled` is per doel welk deel niet nul is, als dat bekeken is.
    pub fn report(&self, filled: &[Option<u32>], out: &mut String) {
        let [draws, clears, blits, lost] = self.total;
        let _ = writeln!(out, "Opdrachten voor de videochip: {} woorden, {} macro's", self.words, self.macros);
        if self.card.is_empty() && lost == 0 {
            let _ = writeln!(out, "Getekend: niets");
            return;
        }
        let _ = writeln!(out, "Videokaart: {}", self.card);
        let _ = writeln!(out, "Getekend: {draws}, gewist: {clears}, gekopieerd: {blits}, overgeslagen: {lost}, berekend: {}", self.computed);
        // Is er nog niets aangeboden, dan telt wat er tot nu toe gebeurde.
        let picture = if self.shown.is_empty() { &self.now } else { &self.last };
        if !self.shown.is_empty() {
            let _ = writeln!(out, "Laatst aangeboden beeld: {}", self.shown);
        }
        for (i, ((cpu, width, height, format), [draws, clears, blits])) in picture.targets.iter().take(SHOWN).enumerate() {
            let filled = filled.get(i).copied().flatten().map_or(String::new(), |p| format!(", {p}% niet nul"));
            let _ = writeln!(out, "  {cpu:#x} {width}x{height} {format:?}: {draws} getekend, {clears} gewist, {blits} gekopieerd{filled}");
        }
        for (why, count) in picture.lost.iter().take(SHOWN) {
            let _ = writeln!(out, "  {count}x overgeslagen: {why}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_is_about_the_last_picture() {
        let mut work = Work { card: "test".into(), ..Work::default() };
        let target = (0x1000, 64, 32, vk::Format::R8G8B8A8_UNORM);
        work.did(Kind::Clear, target);
        work.did(Kind::Draw, target);
        work.did(Kind::Draw, target);
        work.lost("geometrieshader");
        work.presented(0x1000, true);
        work.did(Kind::Draw, (0x2000, 1, 1, vk::Format::R8_UNORM));
        let mut out = String::new();
        work.report(&[Some(7)], &mut out);
        assert!(out.contains("Getekend: 3, gewist: 1, gekopieerd: 0, overgeslagen: 1"), "{out}");
        assert!(out.contains("0x1000 64x32 R8G8B8A8_UNORM: 2 getekend, 1 gewist, 0 gekopieerd, 7% niet nul") && out.contains("1x overgeslagen: geometrieshader"), "{out}");
        assert!(!out.contains("0x2000"), "{out}");
    }
}
