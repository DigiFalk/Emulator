//! Tekenprogramma's maken zonder dat het spel stilvalt.
//!
//! Het stuurprogramma heeft voor een goed geoptimaliseerd programma al gauw tientallen
//! milliseconden nodig. Daarom komt er eerst een vlot gemaakte versie, en maken aparte threads
//! intussen de goede. Losse voorwerpen in een scène wachten zelfs daar niet op: die verschijnen een
//! paar beelden later. Alles komt ook op schijf, zodat het de volgende keer meteen klaar is.

use super::draw::{build, PipelineKey};
use ash::vk;
use std::path::PathBuf;
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const LARGEST: u64 = 512 << 20;

fn file() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("digifalk-emulator").join("tekenprogrammas.bin"))
}

/// Wat er vorige keren gemaakt is. Het stuurprogramma kijkt zelf na of het nog bij de videokaart past.
pub fn saved() -> Vec<u8> {
    let Some(path) = file() else { return Vec::new() };
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LARGEST) {
        return Vec::new();
    }
    std::fs::read(path).unwrap_or_default()
}

fn save(device: &ash::Device, cache: vk::PipelineCache) {
    // SAFETY: de verzameling leeft zolang deze thread loopt en mag door meer threads gebruikt worden.
    let data = unsafe { device.get_pipeline_cache_data(cache) };
    if let (Ok(data), Some(path)) = (data, file()) {
        // Eerst ernaast: half geschreven mag nooit de echte worden.
        let next = path.with_extension(format!("{}.nieuw", std::process::id()));
        let _ = path.parent().map(std::fs::create_dir_all);
        if std::fs::write(&next, data).and_then(|()| std::fs::rename(&next, &path)).is_err() {
            let _ = std::fs::remove_file(next);
        }
    }
}

/// Hooguit zoveel threads; er blijven altijd kernen over voor het spel zelf.
const HELPERS: usize = 4;

#[derive(Default)]
struct Jobs {
    /// Hier wacht een voorwerp in beeld op: eerst een vlotte versie.
    urgent: VecDeque<PipelineKey>,
    /// Werkt al, maar kan sneller.
    better: VecDeque<PipelineKey>,
    dirty: bool,
    stop: bool,
}

struct Shared {
    jobs: Mutex<Jobs>,
    news: Condvar,
    device: ash::Device,
    cache: vk::PipelineCache,
    /// Alleen om te meten: doe alsof elk programma nieuw is en zo lang duurt.
    cold: Option<Duration>,
}

impl Shared {
    fn build(&self, key: &PipelineKey, flags: vk::PipelineCreateFlags) -> super::vulkan::Result<vk::Pipeline> {
        if let Some(time) = self.cold {
            std::thread::sleep(time);
        }
        build(&self.device, self.cache, key, flags)
    }

    fn work(&self, ready: &Sender<(PipelineKey, vk::Pipeline)>) {
        let mut jobs = self.jobs.lock().unwrap();
        while !jobs.stop {
            let (key, flags) = if let Some(key) = jobs.urgent.pop_front() {
                (key, vk::PipelineCreateFlags::DISABLE_OPTIMIZATION)
            } else if let Some(key) = jobs.better.pop_front() {
                (key, vk::PipelineCreateFlags::empty())
            } else {
                let (now, wait) = self.news.wait_timeout(jobs, Duration::from_secs(5)).unwrap();
                jobs = now;
                // Even niets te doen: bewaren voor de volgende keer.
                if wait.timed_out() && !jobs.stop && std::mem::take(&mut jobs.dirty) {
                    drop(jobs);
                    save(&self.device, self.cache);
                    jobs = self.jobs.lock().unwrap();
                }
                continue;
            };
            jobs.dirty = true;
            drop(jobs);
            let made = self.build(&key, flags);
            jobs = self.jobs.lock().unwrap();
            if let Ok(made) = made {
                if !flags.is_empty() {
                    jobs.better.push_back(key.clone());
                }
                let _ = ready.send((key, made));
            }
        }
    }
}

pub struct Improver {
    shared: Arc<Shared>,
    done: Receiver<(PipelineKey, vk::Pipeline)>,
    threads: Vec<JoinHandle<()>>,
}

impl Improver {
    pub fn new(device: ash::Device, cache: vk::PipelineCache) -> Self {
        let cold = std::env::var("HRG_KOUD").ok().and_then(|ms| ms.parse().ok()).map(Duration::from_millis);
        let shared = Arc::new(Shared { jobs: Mutex::default(), news: Condvar::new(), device, cache, cold });
        let (ready, done) = channel();
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        let threads = (0..cores.saturating_sub(2).clamp(1, HELPERS))
            .filter_map(|_| {
                let (shared, ready) = (shared.clone(), ready.clone());
                std::thread::Builder::new().name("tekenprogramma's".into()).spawn(move || shared.work(&ready)).ok()
            })
            .collect();
        Self { shared, done, threads }
    }

    fn add(&self, key: PipelineKey, list: fn(&mut Jobs) -> &mut VecDeque<PipelineKey>) -> bool {
        if !self.threads.is_empty() {
            list(&mut self.shared.jobs.lock().unwrap()).push_back(key);
            self.shared.news.notify_one();
        }
        !self.threads.is_empty()
    }

    /// Vraagt om de goede versie. Geeft `false` als er geen thread is om dat te doen.
    pub fn improve(&self, key: PipelineKey) -> bool {
        self.add(key, |jobs| &mut jobs.better)
    }

    /// Maakt een vlotte versie naast het spel. Geeft `false` als er geen thread is om dat te doen.
    pub fn start(&self, key: PipelineKey) -> bool {
        self.add(key, |jobs| &mut jobs.urgent)
    }

    /// Het programma als het stuurprogramma het nog kent.
    pub fn known(&self, key: &PipelineKey) -> Option<vk::Pipeline> {
        if self.shared.cold.is_some() {
            return None;
        }
        self.shared.build(key, vk::PipelineCreateFlags::FAIL_ON_PIPELINE_COMPILE_REQUIRED).ok()
    }

    pub fn build(&self, key: &PipelineKey, flags: vk::PipelineCreateFlags) -> super::vulkan::Result<vk::Pipeline> {
        self.shared.build(key, flags)
    }

    /// Er is iets gemaakt dat het bewaren waard is.
    pub fn changed(&self) {
        self.shared.jobs.lock().unwrap().dirty = true;
    }

    pub fn ready(&self) -> Option<(PipelineKey, vk::Pipeline)> {
        self.done.try_recv().ok()
    }

    /// Stopt de threads; geeft wat er nog klaarlag.
    pub fn stop(&mut self) -> Vec<vk::Pipeline> {
        self.shared.jobs.lock().unwrap().stop = true;
        self.shared.news.notify_all();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        if std::mem::take(&mut self.shared.jobs.lock().unwrap().dirty) {
            save(&self.shared.device, self.shared.cache);
        }
        self.done.try_iter().map(|(_, p)| p).collect()
    }
}
