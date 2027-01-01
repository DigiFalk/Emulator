//! Kiest wanneer het volgende beeld op het scherm komt.
//!
//! De kern levert beelden in een vast ritme, maar niet op de milliseconde. Daarom houden we er een
//! achter de hand en bepaalt deze klok wanneer het volgende komt. Zo staat elk beeld even lang, en
//! vangt het ene beeld op voorraad een trager moment op. Geen scherm ververst precies 60 keer per
//! seconde; loopt de voorraad daardoor langzaam op of leeg, dan vragen we de kern een fractie mee te
//! schuiven (hooguit 0,2%, dat hoor en zie je niet).

use std::time::{Duration, Instant};

/// Zoveel beelden in voorraad voor we beginnen.
const BUFFER: usize = 2;
const TARGET: f64 = 1.5;
/// Zijn er meer, dan loopt het scherm achter en vervalt er een.
const TOO_MANY: usize = 3;
/// Zo lang wachten we hooguit op de voorraad; sommige programma's tekenen alleen als er iets verandert.
const PATIENCE: Duration = Duration::from_millis(70);
/// Na zoveel beelden zonder hapering vullen we de voorraad weer aan als hij opraakt.
const SMOOTH: u32 = 30;

pub struct Pacer {
    interval: Duration,
    /// Wanneer het volgende beeld hoort te komen; `None` zolang er niets in voorraad is.
    due: Option<Instant>,
    first_waiting: Option<Instant>,
    last: Option<Instant>,
    /// Tijd tussen twee verversingen van dit scherm, geschat.
    refresh: f64,
    in_a_row: u32,
    /// Gemiddeld aantal beelden in voorraad op het moment dat er een wordt getoond.
    level: f64,
}

impl Pacer {
    pub fn new(fps: u32) -> Self {
        let interval = Duration::from_secs(1) / if fps >= 60 { 60 } else { 30 };
        Self { interval, due: None, first_waiting: None, last: None, refresh: 1.0 / 60.0, in_a_row: SMOOTH, level: TARGET }
    }

    /// Hoeveel miljoensten langer de kern over een beeld moet doen om gelijk te blijven lopen.
    pub fn drift(&self) -> i32 {
        ((self.level - TARGET).clamp(-1.0, 1.0) * 2000.0) as i32
    }

    /// Tijd tussen twee verversingen van het scherm.
    pub fn refresh(&self) -> Duration {
        Duration::from_secs_f64(self.refresh)
    }

    /// Roep dit aan bij elke verversing van het scherm. Geeft hoeveel van de `waiting` beelden je
    /// uit de voorraad haalt; het laatste daarvan is het beeld om te tonen.
    pub fn step(&mut self, now: Instant, waiting: usize) -> usize {
        if let Some(gap) = self.last.map(|t| (now - t).as_secs_f64()).filter(|t| *t < 0.05) {
            self.refresh += (gap - self.refresh) * 0.05;
        }
        self.last = Some(now);
        let Some(due) = self.due else {
            if waiting == 0 {
                self.first_waiting = None;
                return 0;
            }
            let since = *self.first_waiting.get_or_insert(now);
            // Een programma dat het tempo niet haalt krijgt geen voorraad: dat maakt het alleen schokkeriger.
            if waiting < BUFFER && self.in_a_row >= SMOOTH && now - since < PATIENCE {
                return 0;
            }
            (self.first_waiting, self.in_a_row) = (None, 0);
            self.due = Some(now + self.interval);
            return 1;
        };
        // Het dichtstbijzijnde moment dat dit scherm kan tonen.
        if now + Duration::from_secs_f64(self.refresh / 2.0) < due {
            return 0;
        }
        if waiting == 0 {
            if now > due + self.interval / 2 {
                self.due = None;
            }
            return 0;
        }
        self.in_a_row += 1;
        self.level += (waiting as f64 - self.level) * 0.05;
        // Schuif langzaam mee met het scherm, zodat we niet precies tussen twee verversingen belanden.
        let late = now.saturating_duration_since(due).as_secs_f64() - due.saturating_duration_since(now).as_secs_f64();
        let next = due + Duration::from_secs_f64(self.interval.as_secs_f64() + 0.1 * late);
        self.due = Some(if next <= now { now + self.interval } else { next });
        if waiting > TOO_MANY { 2 } else { 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Speelt `seconds` af op een scherm van `hz`, met beelden die tot 8 ms te laat komen.
    /// Geeft per getoond beeld hoeveel verversingen het bleef staan, en hoeveel er vervielen.
    fn play(hz: f64, fps: u32, seconds: f64) -> (Vec<u32>, usize) {
        let start = Instant::now();
        let mut pacer = Pacer::new(fps);
        let (mut made, mut taken, mut held, mut stays, mut dropped) = (0u32, 0, 0, Vec::new(), 0);
        let mut next = 0.0;
        for tick in 0..(seconds * hz) as u32 {
            // Het scherm zelf is ook niet op de microseconde precies.
            let now = tick as f64 / hz + (tick * 7919 % 10) as f64 * 1e-4;
            while next + (made * 31 % 9) as f64 * 1e-3 <= now {
                made += 1;
                next += (1.0 + pacer.drift() as f64 * 1e-6) / fps as f64;
            }
            let n = pacer.step(start + Duration::from_secs_f64(now), (made - taken) as usize);
            taken += n as u32;
            if n > 0 {
                stays.push(held);
                dropped += n - 1;
                held = 0;
            }
            held += 1;
        }
        (stays.split_off(5), dropped)
    }

    #[test]
    fn every_frame_stays_equally_long() {
        for (hz, fps, steps) in [(60.0, 30, 2), (59.94, 30, 2), (60.05, 30, 2), (120.0, 30, 4), (60.0, 60, 1), (90.0, 30, 3)] {
            let (stays, dropped) = play(hz, fps, 60.0);
            let odd = stays.iter().filter(|s| **s != steps).count();
            assert!(odd <= 4, "{hz} Hz, {fps} fps: {odd} van {} beelden stonden te kort of te lang", stays.len());
            assert!(dropped <= 2, "{hz} Hz: {dropped} vervallen");
            assert!((stays.len() as f64 - 60.0 * fps as f64).abs() < 12.0, "{hz} Hz: {} beelden", stays.len());
        }
    }

    #[test]
    fn screens_that_do_not_divide_stay_close() {
        // 144 Hz (Legion Go): 30 past daar 4,8 keer in, dus 5, 5, 5, 5, 4.
        let (stays, dropped) = play(144.0, 30, 60.0);
        assert!(stays.iter().filter(|s| !(4..=5).contains(*s)).count() <= 4);
        assert!(stays.len() > 1780 && dropped <= 2, "{} {dropped}", stays.len());
    }

    #[test]
    fn slow_programs_are_shown_when_ready() {
        let (start, mut pacer, mut shown) = (Instant::now(), Pacer::new(30), 0);
        let (mut made, mut taken) = (0, 0);
        for tick in 0..600 {
            let now = tick as f64 / 60.0;
            made = made.max((now * 12.0) as usize);
            let n = pacer.step(start + Duration::from_secs_f64(now), made - taken);
            (taken, shown) = (taken + n, shown + n.min(1));
        }
        assert!(shown >= 116, "{shown}");
    }
}
