//! Tekenprogramma's maken zonder dat het spel stilvalt.
//!
//! Het stuurprogramma heeft voor een goed geoptimaliseerd programma al gauw tientallen
//! milliseconden nodig. Daarom komt er eerst een vlot gemaakte versie, en maakt een aparte thread
//! intussen de goede. Alles komt ook op schijf, zodat het de volgende keer meteen klaar is.

use super::draw::{build, PipelineKey};
use ash::vk;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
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

pub struct Improver {
    jobs: Option<Sender<Option<PipelineKey>>>,
    done: Receiver<(PipelineKey, vk::Pipeline)>,
    thread: Option<JoinHandle<()>>,
}

impl Improver {
    pub fn new(device: ash::Device, cache: vk::PipelineCache) -> Self {
        let (jobs, todo) = channel::<Option<PipelineKey>>();
        let (ready, done) = channel();
        let thread = std::thread::Builder::new().name("tekenprogramma's".into()).spawn(move || {
            let mut dirty = false;
            loop {
                match todo.recv_timeout(Duration::from_secs(5)) {
                    Ok(Some(key)) => {
                        dirty = true;
                        if let Ok(made) = build(&device, cache, &key, vk::PipelineCreateFlags::empty()) {
                            let _ = ready.send((key, made));
                        }
                    }
                    Ok(None) => dirty = true,
                    // Even niets te doen: bewaren voor de volgende keer.
                    Err(RecvTimeoutError::Timeout) if dirty => {
                        save(&device, cache);
                        dirty = false;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            if dirty {
                save(&device, cache);
            }
        });
        Self { jobs: Some(jobs), done, thread: thread.ok() }
    }

    /// Vraagt om de goede versie. Geeft `false` als er geen thread is om dat te doen.
    pub fn improve(&self, key: PipelineKey) -> bool {
        self.thread.is_some() && self.jobs.as_ref().is_some_and(|j| j.send(Some(key)).is_ok())
    }
    /// Er is iets gemaakt dat het bewaren waard is.
    pub fn changed(&self) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(None);
        }
    }

    pub fn ready(&self) -> Option<(PipelineKey, vk::Pipeline)> {
        self.done.try_recv().ok()
    }

    /// Stopt de thread; geeft wat er nog klaarlag.
    pub fn stop(&mut self) -> Vec<vk::Pipeline> {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.done.try_iter().map(|(_, p)| p).collect()
    }
}
