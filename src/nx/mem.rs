//! Geheugen van de geëmuleerde Switch: losse gebieden met hun eigen rechten.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fault {
    pub addr: u64,
    pub write: bool,
}

struct Region {
    base: u64,
    data: Vec<u8>,
    writable: bool,
}

#[derive(Default)]
pub struct Memory {
    regions: Vec<Region>,
    last: usize,
}

impl Memory {
    /// Overlappende gebieden zijn een fout van de aanroeper.
    pub fn map(&mut self, base: u64, data: Vec<u8>, writable: bool) {
        let end = base + data.len() as u64;
        assert!(self.regions.iter().all(|r| end <= r.base || base >= r.base + r.data.len() as u64), "overlap");
        self.regions.push(Region { base, data, writable });
    }

    /// Vergroot of verkleint het gebied op `base`.
    pub fn resize(&mut self, base: u64, size: usize) {
        match self.regions.iter_mut().find(|r| r.base == base) {
            Some(r) => r.data.resize(size, 0),
            None => self.map(base, vec![0; size], true),
        }
    }

    #[inline(always)]
    fn find(&mut self, addr: u64, len: usize, write: bool) -> Result<(usize, usize), Fault> {
        let hit = |r: &Region| {
            let off = addr.wrapping_sub(r.base);
            (off < r.data.len() as u64 && r.data.len() as u64 - off >= len as u64 && (r.writable || !write)).then_some(off as usize)
        };
        if let Some(off) = self.regions.get(self.last).and_then(hit) {
            return Ok((self.last, off));
        }
        for (i, r) in self.regions.iter().enumerate() {
            if let Some(off) = hit(r) {
                self.last = i;
                return Ok((i, off));
            }
        }
        Err(Fault { addr, write })
    }

    #[inline(always)]
    pub fn read<const N: usize>(&mut self, addr: u64) -> Result<[u8; N], Fault> {
        let (i, off) = self.find(addr, N, false)?;
        let mut out = [0; N];
        out.copy_from_slice(&self.regions[i].data[off..off + N]);
        Ok(out)
    }

    #[inline(always)]
    pub fn write(&mut self, addr: u64, bytes: &[u8]) -> Result<(), Fault> {
        let (i, off) = self.find(addr, bytes.len(), true)?;
        self.regions[i].data[off..off + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    pub fn slice(&mut self, addr: u64, len: usize) -> Result<&[u8], Fault> {
        let (i, off) = self.find(addr, len, false)?;
        Ok(&self.regions[i].data[off..off + len])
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
}
