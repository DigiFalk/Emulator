//! Vertaalt ARM-code naar x86-code, per blok en op het moment dat het nodig is.
//!
//! De interpreter (`cpu`) blijft de maatstaf. Alles wat hier niet is vertaald, en elk lastig geval
//! (niet-getallen, paginagrenzen, ontbrekend geheugen), gaat per instructie naar de interpreter.
//! Zo is de uitkomst altijd gelijk; alleen de snelheid verschilt.

#[cfg(target_arch = "x86_64")]
mod block;
#[cfg(target_arch = "x86_64")]
mod exec;
#[cfg(target_arch = "x86_64")]
mod vector;
#[cfg(target_arch = "x86_64")]
mod x86;

#[cfg(target_arch = "x86_64")]
pub use block::{supported, Jit};

/// Op andere processors blijft de interpreter het werk doen.
#[cfg(not(target_arch = "x86_64"))]
pub struct Jit {
    never: std::convert::Infallible,
    pub compiled: u64,
}

#[cfg(not(target_arch = "x86_64"))]
pub fn supported() -> bool {
    false
}

#[cfg(not(target_arch = "x86_64"))]
impl Jit {
    pub fn new() -> Option<Self> {
        None
    }
    pub fn prepare(&mut self, _: &mut super::mem::Memory, _: u64, _: (u64, u64), _: impl FnMut(f32) -> bool) {
        match self.never {}
    }
    pub fn run(&mut self, _: &mut super::cpu::Cpu, _: &mut super::mem::Memory, _: u64) -> (u64, Option<super::cpu::Stop>) {
        match self.never {}
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests;
