//! Bewaart de laatste seconden geluid, om haperen te kunnen onderzoeken. Alleen met
//! `HRG_BEELDEN=map`: zodra daar een bestand `geluid` staat komt er `geluid.wav` naast, met in `stemmen.txt` wat elke
//! stem op dat moment deed.

use super::{Chunk, CHUNK, RATE};
use std::collections::VecDeque;
use std::path::PathBuf;

/// Tien seconden.
const LENGTH: usize = 10 * RATE as usize / CHUNK;

/// Zoveel stukjes zitten er tussen twee aantekeningen.
const STEP: usize = 20;

pub struct Tape {
    dir: Option<PathBuf>,
    chunks: VecDeque<Chunk>,
    /// Om de tiende van een seconde wat de stemmen deden.
    notes: VecDeque<String>,
    count: usize,
}

impl Default for Tape {
    fn default() -> Self {
        Self { dir: std::env::var_os("HRG_BEELDEN").map(PathBuf::from), chunks: VecDeque::new(), notes: VecDeque::new(), count: 0 }
    }
}

impl Tape {
    pub fn add(&mut self, chunk: &Chunk, note: impl FnOnce() -> String) {
        let Some(dir) = &self.dir else { return };
        self.chunks.truncate(LENGTH - 1);
        self.chunks.push_front(*chunk);
        self.count += 1;
        if self.count.is_multiple_of(STEP) {
            self.notes.truncate(LENGTH / STEP - 1);
            self.notes.push_front(note());
        }
        if self.count.is_multiple_of(100) && std::fs::remove_file(dir.join("geluid")).is_ok() {
            let samples = self.chunks.iter().rev().flatten().flatten().flat_map(|v| ((v * 32767.0) as i16).to_le_bytes());
            let notes: String = self.notes.iter().rev().enumerate().map(|(i, n)| format!("moment {}\n{n}", i + 1)).collect();
            let _ = std::fs::write(dir.join("stemmen.txt"), notes);
            let _ = std::fs::write(dir.join("geluid.wav"), wav(&samples.collect::<Vec<_>>()));
        }
    }
}

fn wav(data: &[u8]) -> Vec<u8> {
    let mut out = b"RIFF".to_vec();
    out.extend((data.len() as u32 + 36).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 4).to_le_bytes());
    out.extend(b"\x04\0\x10\0data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    out
}
