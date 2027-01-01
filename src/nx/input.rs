//! Knoppen en aanraakscherm, doorgegeven via het gedeelde geheugen van de hid-dienst.

use super::mem::{Frame, Memory};

pub const PAGES: usize = 0x40;

/// Stand van de knoppen, met de knopnummers van de Switch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
    pub buttons: u64,
    /// -1.0 tot 1.0, rechts en omhoog positief.
    pub left: [f32; 2],
    pub right: [f32; 2],
    /// Aanraking in beeldpunten van 1280x720.
    pub touch: Option<[u32; 2]>,
}

pub mod button {
    pub const A: u64 = 1;
    pub const B: u64 = 1 << 1;
    pub const X: u64 = 1 << 2;
    pub const Y: u64 = 1 << 3;
    pub const STICK_L: u64 = 1 << 4;
    pub const STICK_R: u64 = 1 << 5;
    pub const L: u64 = 1 << 6;
    pub const R: u64 = 1 << 7;
    pub const ZL: u64 = 1 << 8;
    pub const ZR: u64 = 1 << 9;
    pub const PLUS: u64 = 1 << 10;
    pub const MINUS: u64 = 1 << 11;
    pub const LEFT: u64 = 1 << 12;
    pub const UP: u64 = 1 << 13;
    pub const RIGHT: u64 = 1 << 14;
    pub const DOWN: u64 = 1 << 15;
}

const TOUCH: usize = 0x400;
/// Ingang 8 van de controllers: de aangeklikte Joy-Cons.
const HANDHELD: usize = 0x9A00 + 8 * 0x5000;
const HANDHELD_STYLE: u32 = 2;
/// Ingang 0: een losse controller, zoals bij een Switch aan de tv.
const FIRST: usize = 0x9A00;
const FULL_STYLE: u32 = 1;
const FULL_STATES: usize = FIRST + 0x28;
const HANDHELD_STATES: usize = HANDHELD + 0x28 + 0x350;
const RING: u64 = 17;
const STICK_MAX: f32 = 32767.0;

fn stick(axis: [f32; 2]) -> [i32; 2] {
    axis.map(|v| (v.clamp(-1.0, 1.0) * STICK_MAX) as i32)
}

/// Zet een meting in de ring; de teller telt gewoon door.
fn push(mem: &mut Memory, frames: &[Frame], at: usize, count: u64, state: &[u8]) {
    let tail = count % RING;
    let entry = at + 0x20 + tail as usize * (8 + state.len());
    mem.write_frames(frames, entry, &count.to_le_bytes());
    mem.write_frames(frames, entry + 8, state);
    let header = [0, RING, tail, (count + 1).min(RING - 1)].map(u64::to_le_bytes).concat();
    mem.write_frames(frames, at, &header);
}

pub fn setup(mem: &mut Memory, frames: &[Frame], docked: bool) {
    if docked {
        mem.write_frames(frames, HANDHELD, &0u32.to_le_bytes());
        mem.write_frames(frames, FIRST, &FULL_STYLE.to_le_bytes());
        mem.write_frames(frames, FIRST + 16776, &1u32.to_le_bytes());
        mem.write_frames(frames, FIRST + 16796, &[4u32; 3].map(u32::to_le_bytes).concat());
        return;
    }
    mem.write_frames(frames, HANDHELD, &HANDHELD_STYLE.to_le_bytes());
    // Linker- en rechterhelft vast aan het scherm, batterij vol.
    mem.write_frames(frames, HANDHELD + 16776, &0xCu32.to_le_bytes());
    mem.write_frames(frames, HANDHELD + 16796, &[4u32; 3].map(u32::to_le_bytes).concat());
}

pub fn update(mem: &mut Memory, frames: &[Frame], count: u64, pad: &Pad, docked: bool) {
    let mut buttons = pad.buttons;
    for (axis, first) in [(pad.left, 16), (pad.right, 20)] {
        // De stick telt ook als vier knoppen: links, omhoog, rechts, omlaag.
        let on = [axis[0] < -0.5, axis[1] > 0.5, axis[0] > 0.5, axis[1] < -0.5];
        buttons |= on.iter().enumerate().map(|(i, on)| (*on as u64) << (first + i)).sum::<u64>();
    }
    let mut state = [count.to_le_bytes(), buttons.to_le_bytes()].concat();
    for v in stick(pad.left).into_iter().chain(stick(pad.right)) {
        state.extend(v.to_le_bytes());
    }
    // Aangesloten met een draad; in de hand geldt dat ook voor beide helften.
    state.extend(if docked { 3u32 } else { 0x3F }.to_le_bytes());
    state.extend(0u32.to_le_bytes());
    push(mem, frames, if docked { FULL_STATES } else { HANDHELD_STATES }, count, &state);

    let mut touch = vec![0; 16 + 16 * 40];
    touch[..8].copy_from_slice(&count.to_le_bytes());
    if let Some([x, y]) = pad.touch {
        touch[8] = 1;
        let finger = [0, 0, 0, 0, x, y, 15, 15, 0, 0].map(u32::to_le_bytes).concat();
        touch[16..56].copy_from_slice(&finger);
    }
    push(mem, frames, TOUCH, count, &touch);
}
