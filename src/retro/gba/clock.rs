//! De klok in cassettes als Pokémon Ruby, Sapphire en Emerald. Geeft de tijd van dit apparaat.

pub struct Clock {
    pins: u8,
    /// 1 is uitvoer van het spel naar de klok.
    direction: u8,
    readable: bool,
    active: bool,
    shift: u8,
    count: u8,
    /// Wat we nog terugsturen of verwachten.
    out: Vec<u8>,
    expect: u32,
    command: Option<u8>,
    status: u8,
}

const SCK: u8 = 1;
const SIO: u8 = 2;
const CS: u8 = 4;

impl Clock {
    pub fn new() -> Self {
        Self { pins: 0, direction: 0, readable: false, active: false, shift: 0, count: 0, out: Vec::new(), expect: 0, command: None, status: 0x40 }
    }

    pub fn read(&self, at: u32) -> Option<u16> {
        let value = match at & 0xF {
            4 => self.pins,
            6 => self.direction,
            8 => self.readable as u8,
            _ => return None,
        };
        self.readable.then_some(value as u16)
    }

    pub fn write(&mut self, at: u32, value: u16) {
        let value = value as u8 & 15;
        match at & 0xF {
            4 => self.set_pins(self.pins & !self.direction | value & self.direction),
            6 => self.direction = value,
            8 => self.readable = value & 1 != 0,
            _ => {}
        }
    }

    fn set_pins(&mut self, new: u8) {
        let old = std::mem::replace(&mut self.pins, new);
        if new & CS == 0 {
            (self.active, self.command) = (false, None);
            self.out.clear();
            return;
        }
        if old & CS == 0 {
            (self.active, self.count, self.shift, self.expect) = (new & SCK != 0, 0, 0, 0);
            return;
        }
        if !self.active || old & SCK != 0 || new & SCK == 0 {
            return;
        }
        // Een bit per keer dat de klokdraad omhoog gaat, de laagste eerst.
        if let Some(byte) = self.out.first().copied() {
            self.pins = self.pins & !SIO | (byte >> self.count & 1) << 1;
            self.count += 1;
            if self.count == 8 {
                self.count = 0;
                self.out.remove(0);
            }
            return;
        }
        self.shift |= (new >> 1 & 1) << self.count;
        self.count += 1;
        if self.count < 8 {
            return;
        }
        let byte = std::mem::take(&mut self.shift);
        self.count = 0;
        match self.command {
            None => self.start(byte),
            Some(4) if self.expect > 0 => self.status = byte,
            _ => {}
        }
        self.expect = self.expect.saturating_sub(1);
    }

    fn start(&mut self, byte: u8) {
        if byte & 15 != 6 {
            return;
        }
        let (command, read) = (byte >> 4 & 7, byte & 0x80 != 0);
        self.command = Some(command);
        let size = match command {
            2 => 7,
            4 => 1,
            6 => 3,
            _ => 0,
        };
        if command == 0 {
            self.status = 0;
        }
        if !read {
            self.expect = size + 1;
            return;
        }
        let time = now();
        self.out = match command {
            2 | 6 => {
                let bcd = |v: u32| (v / 10 * 16 + v % 10) as u8;
                let mut t = time.map(bcd);
                let pm = if time[4] >= 12 { 0x80 } else { 0 };
                t[4] = if self.status & 0x40 != 0 { t[4] } else { bcd(time[4] % 12) } | pm;
                t[if command == 2 { 0 } else { 4 }..].to_vec()
            }
            4 => vec![self.status],
            _ => Vec::new(),
        };
    }
}

/// Jaar, maand, dag, weekdag, uur, minuut, seconde van de klok aan de muur.
#[cfg(unix)]
fn now() -> [u32; 7] {
    use std::ffi::{c_char, c_int, c_long};
    #[repr(C)]
    struct Tm {
        v: [c_int; 9],
        offset: c_long,
        zone: *const c_char,
    }
    unsafe extern "C" {
        fn time(out: *mut c_long) -> c_long;
        fn localtime_r(time: *const c_long, out: *mut Tm) -> *mut Tm;
    }
    let mut tm = Tm { v: [0; 9], offset: 0, zone: std::ptr::null() };
    // SAFETY: beide wijzers zijn geldig en `Tm` heeft de vorm die de C-bibliotheek gebruikt.
    unsafe {
        let t = time(std::ptr::null_mut());
        localtime_r(&t, &mut tm);
    }
    let [sec, min, hour, day, month, year, weekday, ..] = tm.v.map(|v| v as u32);
    [year % 100, month + 1, day, weekday, hour, min, sec.min(59)]
}

#[cfg(windows)]
fn now() -> [u32; 7] {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(out: *mut [u16; 8]);
    }
    let mut t = [0u16; 8];
    // SAFETY: SYSTEMTIME bestaat uit acht getallen van 16 bits.
    unsafe { GetLocalTime(&mut t) };
    let [year, month, weekday, day, hour, min, sec, _] = t.map(u32::from);
    [year % 100, month, day, weekday, hour, min, sec]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_time_like_the_games_ask_it() {
        let mut c = Clock::new();
        let mut ask = |command: u8, n: usize| {
            c.write(8, 1);
            c.write(6, 7);
            c.write(4, 1);
            c.write(4, 5);
            for i in 0..8 {
                let bit = (command >> i & 1) as u16 * 2;
                c.write(4, 4 | bit);
                c.write(4, 5 | bit);
            }
            c.write(6, 5);
            let out: Vec<u8> = (0..n).map(|_| (0..8).fold(0, |v, i| { c.write(4, 4); c.write(4, 5); v | ((c.read(4).unwrap() >> 1 & 1) as u8) << i })).collect();
            c.write(4, 1);
            c.write(6, 7);
            out
        };
        assert_eq!(ask(0x80 | 4 << 4 | 6, 1), [0x40]);
        let t = ask(0x80 | 2 << 4 | 6, 7);
        let dec = |b: u8| b as u32 / 16 * 10 + b as u32 % 16;
        assert!(dec(t[0]) >= 24 && (1..=12).contains(&dec(t[1])) && (1..=31).contains(&dec(t[2])) && t[3] < 7, "{t:x?}");
        assert!(dec(t[4] & 0x7F) < 24 && dec(t[5]) < 60 && dec(t[6]) < 60, "{t:x?}");
        assert_eq!(ask(0x80 | 6 << 4 | 6, 3).len(), 3);
    }
}
