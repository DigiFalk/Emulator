//! Geluid naar de luidsprekers.
//!
//! De kern maakt precies zoveel geluid als er beelden zijn, maar de klok van de geluidskaart loopt
//! nooit gelijk met die van het scherm. Daarom houden we een kleine voorraad aan, en rekken we het
//! geluid een fractie (hooguit 0,5%) op of krimpen het als die te klein of te groot wordt.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Voorraad in seconden.
const STOCK: f64 = 0.045;

#[derive(Default)]
struct Queue {
    samples: VecDeque<[f32; 2]>,
    /// Grootste hap die de geluidskaart in één keer neemt.
    bite: usize,
    /// Aantal keer dat de voorraad op was.
    empty: u32,
    last: [f32; 2],
    started: bool,
}

impl Queue {
    fn fill(&mut self, out: &mut [f32], channels: usize, target: usize) {
        self.bite = self.bite.max(out.len() / channels);
        let target = target.max(self.bite * 2);
        if !self.started && self.samples.len() >= target {
            // Geluidskaarten komen soms traag op gang; wat dan te veel klaarstaat is alleen vertraging.
            self.samples.drain(..self.samples.len() - target);
            self.started = true;
        }
        for frame in out.chunks_mut(channels) {
            match if self.started { self.samples.pop_front() } else { None } {
                Some(s) => self.last = s,
                None => {
                    if self.started {
                        self.empty += 1;
                        self.started = false;
                    }
                    // Zacht wegsterven, zonder tik.
                    self.last = self.last.map(|v| v * 0.99);
                }
            }
            match frame {
                [mono] => *mono = (self.last[0] + self.last[1]) / 2.0,
                _ => frame.iter_mut().enumerate().for_each(|(i, v)| *v = self.last.get(i).copied().unwrap_or(0.0)),
            }
        }
    }
}

pub struct Sound {
    _stream: cpal::Stream,
    queue: Arc<Mutex<Queue>>,
    lost: Arc<AtomicBool>,
    resampler: Resampler,
}

impl Sound {
    /// `source` is het aantal monsters dat de kern per seconde aanlevert.
    pub fn open(source: f64, volume: u32) -> Result<Self, String> {
        let device = cpal::default_host().default_output_device().ok_or("geen geluidsapparaat gevonden")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?.config();
        let (rate, channels) = (config.sample_rate, config.channels as usize);
        let queue: Arc<Mutex<Queue>> = Arc::default();
        let lost = Arc::new(AtomicBool::new(false));
        let gone = lost.clone();
        let (shared, target) = (queue.clone(), (rate as f64 * STOCK) as usize);
        let stream = device
            .build_output_stream(
                config,
                move |out: &mut [f32], _| shared.lock().unwrap().fill(out, channels.max(1), target),
                move |e| {
                    use cpal::ErrorKind::{DeviceChanged, RealtimeDenied, Xrun};
                    if !matches!(e.kind(), DeviceChanged | RealtimeDenied | Xrun) && !gone.swap(true, Ordering::Relaxed) {
                        eprintln!("Geluid: {e}");
                    }
                },
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Self { _stream: stream, queue, lost, resampler: Resampler::new(source, rate, volume) })
    }

    pub fn push(&mut self, samples: &[[f32; 2]]) {
        let mut queue = self.queue.lock().unwrap();
        let target = self.resampler.target.max(queue.bite * 2);
        if queue.samples.len() > target * 4 {
            queue.samples.clear();
        }
        let waiting = queue.samples.len();
        self.resampler.run(samples, waiting, target, &mut queue.samples);
    }

    /// Het apparaat is weg, bijvoorbeeld omdat de koptelefoon eruit ging.
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    pub fn gaps(&self) -> u32 {
        self.queue.lock().unwrap().empty
    }
}

struct Resampler {
    step: f64,
    at: f64,
    past: [[f32; 2]; 4],
    input: [f32; 2],
    level: [f32; 2],
    volume: f32,
    target: usize,
}

impl Resampler {
    fn new(source: f64, rate: u32, volume: u32) -> Self {
        Self {
            step: source / rate as f64,
            at: 0.0,
            past: [[0.0; 2]; 4],
            input: [0.0; 2],
            level: [0.0; 2],
            // Zo voelt halverwege ook echt als half zo hard.
            volume: (volume as f32 / 100.0).powi(2),
            target: (rate as f64 * STOCK) as usize,
        }
    }

    fn run(&mut self, samples: &[[f32; 2]], waiting: usize, target: usize, out: &mut VecDeque<[f32; 2]>) {
        let off = (waiting as f64 - target as f64) / target as f64;
        let step = self.step * (1.0 + (off * 0.005).clamp(-0.005, 0.005));
        for sample in samples {
            // Haalt de gelijkstroom eruit, net als de condensator in het apparaat zelf.
            for side in 0..2 {
                self.level[side] = sample[side] - self.input[side] + 0.9985 * self.level[side];
            }
            self.input = *sample;
            self.past = [self.past[1], self.past[2], self.past[3], self.level.map(|v| v * self.volume)];
            while self.at < 1.0 {
                let t = self.at as f32;
                let [a, b, c, d] = self.past;
                out.push_back([0, 1].map(|s| {
                    // Vloeiende kromme door vier monsters.
                    let (m0, m1) = ((c[s] - a[s]) / 2.0, (d[s] - b[s]) / 2.0);
                    let (t2, t3) = (t * t, t * t * t);
                    ((2.0 * t3 - 3.0 * t2 + 1.0) * b[s] + (t3 - 2.0 * t2 + t) * m0 + (3.0 * t2 - 2.0 * t3) * c[s] + (t3 - t2) * m1).clamp(-1.0, 1.0)
                }));
                self.at += step;
            }
            self.at -= 1.0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 65536;
    const SOURCE: f64 = RATE as f64 * 60.0 / 59.7275;

    /// Een geluidskaart die 0,3% te snel of te langzaam loopt mag nooit zonder geluid komen te zitten.
    #[test]
    fn supply_follows_the_sound_card() {
        for (rate, off) in [(48000, 1.003), (48000, 0.997), (44100, 1.0), (96000, 1.002)] {
            let mut queue = Queue::default();
            let mut resampler = Resampler::new(SOURCE, rate, 100);
            let (mut made, mut heard, mut n) = (0.0f64, 0.0f64, 0u32);
            let mut all = Vec::new();
            for frame in 0..60 * 60 {
                made += RATE as f64 / 59.7275;
                let samples: Vec<[f32; 2]> = (0..made as usize)
                    .map(|_| {
                        n += 1;
                        [(n as f32 * 0.05).sin() * 0.5; 2]
                    })
                    .collect();
                made -= samples.len() as f64;
                let waiting = queue.samples.len();
                resampler.run(&samples, waiting, resampler.target, &mut queue.samples);
                heard += rate as f64 / 60.0 * off;
                // De kaart neemt steeds 480 tegelijk.
                while heard >= 480.0 {
                    heard -= 480.0;
                    let mut out = vec![0.0; 960];
                    queue.fill(&mut out, 2, resampler.target);
                    if frame > 600 {
                        all.extend(out.iter().step_by(2).copied());
                    }
                }
            }
            assert_eq!(queue.empty, 0, "{rate} {off}");
            assert!(queue.samples.len() < resampler.target * 3, "{rate} {off}: {}", queue.samples.len());
            // Nergens een tik: opeenvolgende waarden liggen dicht bij elkaar.
            let jump = all.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
            assert!(jump < 0.045, "{rate} {off}: {jump}");
        }
    }
}
