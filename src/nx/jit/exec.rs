//! Geheugen waar de processor code uit mag uitvoeren.

pub struct Exec {
    start: *mut u8,
    size: usize,
    used: usize,
}

// SAFETY: het geheugen is van deze `Exec` alleen.
unsafe impl Send for Exec {}

#[cfg(unix)]
mod os {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void;
        fn munmap(addr: *mut c_void, len: usize) -> i32;
    }
    #[cfg(target_os = "linux")]
    const ANONYMOUS: i32 = 0x20;
    #[cfg(not(target_os = "linux"))]
    const ANONYMOUS: i32 = 0x1000;

    pub fn alloc(size: usize) -> *mut u8 {
        // SAFETY: nieuw geheugen zonder bestand; de uitkomst wordt gecontroleerd.
        let p = unsafe { mmap(std::ptr::null_mut(), size, 7, 2 | ANONYMOUS, -1, 0) };
        if p as isize == -1 { std::ptr::null_mut() } else { p.cast() }
    }
    pub unsafe fn free(p: *mut u8, size: usize) {
        // SAFETY: afkomstig van `alloc`, met dezelfde grootte.
        unsafe { munmap(p.cast(), size) };
    }
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    }

    pub fn alloc(size: usize) -> *mut u8 {
        // SAFETY: reserveert nieuw geheugen dat lezen, schrijven en uitvoeren toestaat.
        unsafe { VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 0x40) }.cast()
    }
    pub unsafe fn free(p: *mut u8, _: usize) {
        // SAFETY: afkomstig van `alloc`.
        unsafe { VirtualFree(p.cast(), 0, 0x8000) };
    }
}

impl Exec {
    /// `None` als het systeem dit niet toestaat.
    pub fn new(size: usize) -> Option<Self> {
        let start = os::alloc(size);
        (!start.is_null()).then_some(Self { start, size, used: 0 })
    }

    /// Adres waar de volgende code komt.
    pub fn next(&self) -> u64 {
        self.start as u64 + self.used as u64
    }

    pub fn left(&self) -> usize {
        self.size - self.used
    }

    pub fn used(&self) -> usize {
        self.used
    }

    /// Gooit alles na `used` weg.
    pub fn reset(&mut self, used: usize) {
        self.used = used;
    }

    pub fn push(&mut self, code: &[u8]) {
        assert!(code.len() <= self.left());
        // SAFETY: past net; er draait op dit moment geen vertaalde code.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), self.start.add(self.used), code.len()) };
        self.used = (self.used + code.len()).next_multiple_of(16).min(self.size);
    }

    /// Wijst een 32-bits sprongafstand op adres `at` naar `to`.
    pub fn patch(&mut self, at: u64, to: u64) {
        let offset = (at - self.start as u64) as usize;
        assert!(offset + 4 <= self.used);
        let distance = to.wrapping_sub(at + 4) as i32;
        // SAFETY: `at` ligt in onze eigen code.
        unsafe { self.start.add(offset).cast::<i32>().write_unaligned(distance) };
    }
}

impl Drop for Exec {
    fn drop(&mut self) {
        // SAFETY: dit geheugen wordt hierna niet meer gebruikt.
        unsafe { os::free(self.start, self.size) };
    }
}
