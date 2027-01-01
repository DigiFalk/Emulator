//! Geheugen van de geëmuleerde Switch: een paginatabel over 36 bits adresruimte.
//!
//! Elke ingang bevat het hostadres van de pagina plus, in de onderste 12 bits, de rechten,
//! de soort en de kenmerken. Zo is een gewone lees- of schrijfactie één opzoeking.
//! Hostgeheugen wordt pas toegewezen als een pagina voor het eerst wordt gebruikt.

use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fault {
    pub addr: u64,
    pub write: bool,
}

pub const PAGE: u64 = 0x1000;
pub const LIMIT: u64 = 1 << 36;
const PAGES: usize = (LIMIT / PAGE) as usize;
/// Pagina's per telblok; lege blokken worden bij `query` overgeslagen.
const BLOCK: usize = 512;
const CHUNK: usize = 0x20_0000;

pub const R: u64 = 1;
pub const W: u64 = 2;
pub const X: u64 = 4;
const META: u64 = PAGE - 1;
const KIND_SHIFT: u32 = 3;
const ATTR_SHIFT: u32 = 8;

/// Soorten geheugen met de nummers die Horizon gebruikt.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub enum Kind {
    CodeStatic = 0x03,
    CodeMutable = 0x04,
    Heap = 0x05,
    Shared = 0x06,
    Stack = 0x0B,
    ThreadLocal = 0x0C,
    Transfer = 0x0E,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Info {
    pub addr: u64,
    pub size: u64,
    pub kind: u8,
    pub attr: u8,
    pub perm: u64,
}

/// Een hostpagina die op meerdere gastadressen kan staan.
#[derive(Clone, Copy)]
pub struct Frame(u64);

pub struct Memory {
    table: Vec<u64>,
    /// Snelle weg voor vertaalde code, eerst voor lezen en dan voor schrijven: wat je bij een
    /// gastadres optelt om het hostadres te krijgen. Nul betekent: neem de gewone weg.
    fast: Vec<u64>,
    /// Uit deze pagina's is code vertaald; verandert er een, dan gaat `code_version` omhoog.
    code: Vec<u64>,
    code_version: u64,
    /// Pagina's waarvan de videochip wil weten of ze veranderen, en wanneer dat voor het laatst gebeurde.
    watched: Vec<u64>,
    changed: Vec<u32>,
    change: u32,
    touches: u64,
    used: Vec<u16>,
    chunks: Vec<*mut u8>,
    /// Vrije hostpagina's; de inhoud wordt bij hergebruik gewist.
    free: Vec<u64>,
    fresh: u64,
    fresh_end: u64,
}

// SAFETY: de hostpagina's zijn van deze `Memory` alleen; er is geen gedeelde toegang.
unsafe impl Send for Memory {}

impl Default for Memory {
    fn default() -> Self {
        Self { table: vec![0; PAGES], fast: vec![0; PAGES * 2], code: vec![0; PAGES / 64], code_version: 0, watched: vec![0; PAGES / 64], changed: vec![0; PAGES], change: 1, touches: 0, used: vec![0; PAGES / BLOCK], chunks: Vec::new(), free: Vec::new(), fresh: 0, fresh_end: 0 }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        for &chunk in &self.chunks {
            // SAFETY: met dezelfde indeling toegewezen in `new_frame`.
            unsafe { dealloc(chunk, Self::layout()) }
        }
    }
}

impl Memory {
    fn layout() -> Layout {
        Layout::from_size_align(CHUNK, PAGE as usize).unwrap()
    }

    fn new_frame(&mut self) -> u64 {
        if let Some(frame) = self.free.pop() {
            // SAFETY: een vrijgegeven pagina uit een van onze blokken.
            unsafe { std::ptr::write_bytes(frame as usize as *mut u8, 0, PAGE as usize) };
            return frame;
        }
        if self.fresh == self.fresh_end {
            // SAFETY: de indeling heeft een vaste grootte boven nul.
            let chunk = unsafe { alloc_zeroed(Self::layout()) };
            if chunk.is_null() {
                handle_alloc_error(Self::layout());
            }
            self.chunks.push(chunk);
            self.fresh = chunk as usize as u64;
            self.fresh_end = self.fresh + CHUNK as u64;
        }
        self.fresh += PAGE;
        self.fresh - PAGE
    }

    fn pages(addr: u64, size: u64) -> Option<std::ops::Range<usize>> {
        let end = addr.checked_add(size)?;
        (addr.is_multiple_of(PAGE) && size.is_multiple_of(PAGE) && size > 0 && end <= LIMIT)
            .then_some((addr / PAGE) as usize..(end / PAGE) as usize)
    }

    fn set(&mut self, page: usize, entry: u64) {
        let was = self.table[page] != 0;
        let is = entry != 0;
        if is && !was {
            self.used[page / BLOCK] += 1;
        } else if was && !is {
            self.used[page / BLOCK] -= 1;
        }
        self.table[page] = entry;
        self.touch(page);
        self.refresh(page);
    }

    /// Onthoudt dat deze pagina is veranderd, als iemand daarop let.
    #[inline(always)]
    fn touch(&mut self, page: usize) {
        if self.watched[page / 64] >> (page % 64) & 1 != 0 {
            self.touched(page);
        }
    }

    #[cold]
    fn touched(&mut self, page: usize) {
        self.watched[page / 64] &= !(1 << (page % 64));
        self.changed[page] = self.change;
        self.touches += 1;
        self.refresh(page);
    }

    fn touched_pages(addr: u64, size: u64) -> std::ops::Range<usize> {
        let end = addr.saturating_add(size).min(LIMIT).div_ceil(PAGE) as usize;
        ((addr / PAGE) as usize).min(end)..end
    }

    /// Let vanaf nu op veranderingen in dit gebied; het getal is voor `changed_since`.
    pub fn watch(&mut self, addr: u64, size: u64) -> u32 {
        self.change += 1;
        for page in Self::touched_pages(addr, size) {
            if self.watched[page / 64] >> (page % 64) & 1 == 0 {
                self.watched[page / 64] |= 1 << (page % 64);
                self.refresh(page);
            }
        }
        self.change
    }

    /// Verandert zolang er iets gebeurt in gebieden waarop gelet wordt.
    pub fn touches(&self) -> u64 {
        self.touches
    }

    pub fn changed_since(&self, addr: u64, size: u64, since: u32) -> bool {
        self.changed[Self::touched_pages(addr, size)].iter().any(|c| *c >= since)
    }

    /// Werkt de snelle weg bij na elke verandering van een ingang.
    fn refresh(&mut self, page: usize) {
        let entry = self.table[page];
        let delta = (entry & !META).wrapping_sub(page as u64 * PAGE);
        for (half, need) in [R, W].into_iter().enumerate() {
            let watched = need == W && self.watched[page / 64] >> (page % 64) & 1 != 0;
            self.fast[half * PAGES + page] = if entry & !META != 0 && entry & need != 0 && !watched { delta } else { 0 };
        }
        if self.code[page / 64] >> (page % 64) & 1 != 0 {
            self.code_version += 1;
        }
    }

    pub(super) fn fast_table(&self) -> *const u64 {
        self.fast.as_ptr()
    }
    /// Afstand in bytes van de leestabel naar de schrijftabel.
    pub(super) const WRITE_TABLE: i32 = (PAGES * 8) as i32;
    pub(super) const PAGE_COUNT: i32 = PAGES as i32;

    pub(super) fn code_version(&self) -> u64 {
        self.code_version
    }

    pub(super) fn mark_code(&mut self, addr: u64) {
        let page = (addr / PAGE) as usize;
        self.code[page / 64] |= 1 << (page % 64);
    }

    pub(super) fn forget_code(&mut self) {
        self.code.fill(0);
    }

    /// Het programma meldt dat er op dit adres andere code staat.
    pub(super) fn code_changed(&mut self, addr: u64) {
        let page = (addr / PAGE) as usize;
        if self.code.get(page / 64).is_some_and(|c| c >> (page % 64) & 1 != 0) {
            self.code_version += 1;
        }
    }

    pub fn is_free(&self, addr: u64, size: u64) -> bool {
        Self::pages(addr, size).is_some_and(|p| self.table[p].iter().all(|e| *e == 0))
    }

    /// Of het hele gebied bestaat (los van de rechten).
    pub fn is_mapped(&self, addr: u64, size: u64) -> bool {
        Self::pages(addr, size).is_some_and(|p| self.table[p].iter().all(|e| *e != 0))
    }

    /// Nieuw, leeg geheugen. Geeft `false` als het bereik ongeldig of bezet is.
    #[must_use]
    pub fn map(&mut self, addr: u64, size: u64, kind: Kind, perm: u64) -> bool {
        if !self.is_free(addr, size) {
            return false;
        }
        for page in Self::pages(addr, size).unwrap() {
            self.set(page, (kind as u64) << KIND_SHIFT | perm);
        }
        true
    }

    /// Zet bestaande hostpagina's (ook) op een ander adres.
    #[must_use]
    pub fn map_frames(&mut self, addr: u64, frames: &[Frame], kind: Kind, perm: u64) -> bool {
        if !self.is_free(addr, frames.len() as u64 * PAGE) {
            return false;
        }
        for (i, frame) in frames.iter().enumerate() {
            self.set((addr / PAGE) as usize + i, frame.0 | (kind as u64) << KIND_SHIFT | perm);
        }
        true
    }

    /// De hostpagina's onder een bereik; wijst ze zo nodig toe.
    pub fn frames(&mut self, addr: u64, size: u64) -> Option<Vec<Frame>> {
        if !self.is_mapped(addr, size) {
            return None;
        }
        Some(Self::pages(addr, size)?.map(|page| Frame(self.back(page))).collect())
    }

    /// Losse pagina's voor gedeeld geheugen met een systeemdienst.
    pub fn new_frames(&mut self, count: usize) -> Vec<Frame> {
        (0..count).map(|_| Frame(self.new_frame())).collect()
    }

    pub fn write_frames(&mut self, frames: &[Frame], offset: usize, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            let at = offset + i;
            // SAFETY: frames verwijzen altijd naar een hele pagina van ons.
            unsafe { *((frames[at / PAGE as usize].0 as usize as *mut u8).add(at % PAGE as usize)) = *b };
        }
    }

    /// `release` geeft de hostpagina's terug; doe dat alleen als ze nergens anders staan.
    pub fn unmap(&mut self, addr: u64, size: u64, release: bool) {
        for page in Self::pages(addr, size).into_iter().flatten() {
            let frame = self.table[page] & !META;
            if release && frame != 0 {
                self.free.push(frame);
            }
            self.set(page, 0);
        }
    }

    pub fn protect(&mut self, addr: u64, size: u64, perm: u64) -> bool {
        if !self.is_mapped(addr, size) {
            return false;
        }
        for page in Self::pages(addr, size).unwrap() {
            self.table[page] = self.table[page] & !(R | W | X) | perm;
            self.refresh(page);
        }
        true
    }

    pub fn set_kind(&mut self, addr: u64, size: u64, kind: Kind) {
        for page in Self::pages(addr, size).into_iter().flatten().filter(|p| self.table[*p] != 0).collect::<Vec<_>>() {
            self.table[page] = self.table[page] & !(0x1F << KIND_SHIFT) | (kind as u64) << KIND_SHIFT;
        }
    }

    pub fn set_attr(&mut self, addr: u64, size: u64, mask: u64, value: u64) -> bool {
        // 0x10 zet de rechten vast (firmware 17 en later). Dat beveiligt het spel tegen zichzelf;
        // wij nemen het aan zonder het af te dwingen.
        if !self.is_mapped(addr, size) || (mask | value) & !0x1F != 0 {
            return false;
        }
        let mask = mask & 0xF;
        for page in Self::pages(addr, size).unwrap() {
            self.table[page] = self.table[page] & !(mask << ATTR_SHIFT) | (value & mask) << ATTR_SHIFT;
        }
        true
    }

    /// Het aaneengesloten gebied rond `addr` met overal dezelfde eigenschappen.
    pub fn query(&self, addr: u64) -> Info {
        if addr >= LIMIT {
            return Info { addr: LIMIT, size: 0u64.wrapping_sub(LIMIT), kind: 0x10, attr: 0, perm: 0 };
        }
        let page = (addr / PAGE) as usize;
        let meta = self.table[page] & META;
        let skip = |p: usize| meta == 0 && self.used[p / BLOCK] == 0;
        let mut start = page;
        while start > 0 && self.table[start - 1] & META == meta {
            start = if skip(start - 1) { (start - 1) / BLOCK * BLOCK } else { start - 1 };
        }
        let mut end = page + 1;
        while end < PAGES && self.table[end] & META == meta {
            end = if skip(end) { (end / BLOCK + 1) * BLOCK } else { end + 1 };
        }
        Info {
            addr: start as u64 * PAGE,
            size: (end - start) as u64 * PAGE,
            kind: (meta >> KIND_SHIFT & 0x1F) as u8,
            attr: (meta >> ATTR_SHIFT) as u8,
            perm: meta & (R | W | X),
        }
    }

    /// Zorgt dat een bestaande pagina hostgeheugen heeft.
    fn back(&mut self, page: usize) -> u64 {
        if self.table[page] & !META == 0 {
            self.table[page] |= self.new_frame();
            self.refresh(page);
        }
        self.table[page] & !META
    }

    /// Hostadres voor een toegang binnen één pagina.
    #[inline(always)]
    fn host(&mut self, addr: u64, need: u64) -> Result<*mut u8, Fault> {
        let entry = self.table.get((addr / PAGE) as usize).copied().unwrap_or(0);
        if entry & need == 0 || entry & !META == 0 {
            return self.host_slow(addr, need);
        }
        Ok((entry & !META | addr & META) as usize as *mut u8)
    }

    #[cold]
    fn host_slow(&mut self, addr: u64, need: u64) -> Result<*mut u8, Fault> {
        let page = (addr / PAGE) as usize;
        if self.table.get(page).is_none_or(|e| e & need == 0) {
            return Err(Fault { addr, write: need == W });
        }
        Ok((self.back(page) | addr & META) as usize as *mut u8)
    }

    #[inline(always)]
    pub fn read<const N: usize>(&mut self, addr: u64) -> Result<[u8; N], Fault> {
        let mut out = [0; N];
        if addr & META > PAGE - N as u64 {
            self.read_into(addr, &mut out)?;
            return Ok(out);
        }
        let from = self.host(addr, R)?;
        // SAFETY: `from` wijst in een pagina van ons en de toegang past binnen die pagina.
        unsafe { std::ptr::copy_nonoverlapping(from, out.as_mut_ptr(), N) };
        Ok(out)
    }

    pub fn read_into(&mut self, mut addr: u64, mut out: &mut [u8]) -> Result<(), Fault> {
        while !out.is_empty() {
            let len = out.len().min((PAGE - (addr & META)) as usize);
            let from = self.host(addr, R)?;
            let (now, later) = out.split_at_mut(len);
            // SAFETY: `len` blijft binnen de pagina.
            unsafe { std::ptr::copy_nonoverlapping(from, now.as_mut_ptr(), len) };
            out = later;
            addr = addr.wrapping_add(len as u64);
        }
        Ok(())
    }

    /// Kopie van een stuk geheugen. Controleert eerst of het bestaat, zodat een
    /// onzinnige lengte geen reusachtige toewijzing geeft.
    pub fn bytes(&mut self, addr: u64, len: u64) -> Result<Vec<u8>, Fault> {
        self.check(addr, len, R)?;
        let mut out = vec![0; len as usize];
        self.read_into(addr, &mut out)?;
        Ok(out)
    }

    fn check(&self, addr: u64, len: u64, need: u64) -> Result<(), Fault> {
        let fault = Fault { addr, write: need == W };
        let end = addr.checked_add(len).filter(|e| *e <= LIMIT).ok_or(fault)?;
        let pages = (addr / PAGE) as usize..end.div_ceil(PAGE) as usize;
        if len > 0 && self.table[pages].iter().any(|e| e & need == 0) {
            return Err(fault);
        }
        Ok(())
    }

    #[inline(always)]
    pub fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        if (addr & META) as usize + bytes.len() > PAGE as usize {
            return self.write_long(addr, bytes);
        }
        let to = self.host(addr, W)?;
        self.touch((addr / PAGE) as usize);
        // SAFETY: `to` wijst in een pagina van ons en de toegang past binnen die pagina.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to, bytes.len()) };
        Ok(())
    }

    #[cold]
    fn write_long(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        // Eerst alles controleren: een mislukte schrijfactie laat niets half achter.
        self.check(addr, bytes.len() as u64, W)?;
        self.poke(addr, bytes, W)
    }

    fn poke(&mut self, mut addr: u64, mut bytes: &[u8], need: u64) -> Result<(), Fault> {
        while !bytes.is_empty() {
            let len = bytes.len().min((PAGE - (addr & META)) as usize);
            let to = self.host(addr, need)?;
            self.touch((addr / PAGE) as usize);
            let (now, later) = bytes.split_at(len);
            // SAFETY: `len` blijft binnen de pagina.
            unsafe { std::ptr::copy_nonoverlapping(now.as_ptr(), to, len) };
            bytes = later;
            addr += len as u64;
        }
        Ok(())
    }

    /// Voor de lader: schrijft ook in alleen-lezen geheugen.
    pub fn load_image(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.poke(addr, bytes, R)
    }

    /// Leest 1, 2, 4, 8 of 16 bytes.
    #[inline(always)]
    pub fn load(&mut self, addr: u64, size: u32) -> Result<u128, Fault> {
        Ok(match size {
            1 => u8::from_le_bytes(self.read(addr)?) as u128,
            2 => u16::from_le_bytes(self.read(addr)?) as u128,
            4 => u32::from_le_bytes(self.read(addr)?) as u128,
            8 => u64::from_le_bytes(self.read(addr)?) as u128,
            _ => u128::from_le_bytes(self.read(addr)?),
        })
    }

    #[inline(always)]
    pub fn store(&mut self, addr: u64, size: u32, value: u128) -> Result<(), Fault> {
        self.write(addr, &value.to_le_bytes()[..size as usize])
    }

    pub fn read_u32(&mut self, addr: u64) -> Result<u32, Fault> {
        Ok(u32::from_le_bytes(self.read(addr)?))
    }

    pub fn write_u32(&mut self, addr: u64, value: u32) -> Result<(), Fault> {
        self.write(addr, &value.to_le_bytes())
    }
}
