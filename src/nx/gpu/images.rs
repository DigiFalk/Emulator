//! Beelden op de videokaart, en het geheugen van de Switch waar ze bij horen.
//!
//! Hetzelfde geheugen kan als doel om in te tekenen, als textuur en door de processor gebruikt
//! worden. Elk beeld weet daarom hoe nieuw zijn inhoud is; wie iets nodig heeft, haalt eerst
//! op wat elders nieuwer is.

use super::astc;
use super::formats::{Format, Kind};
use super::texture::Layout;
use super::vulkan::{Garbage, Piece, Result, Vulkan};
use crate::nx::mem::Memory;
use ash::vk;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    pub cpu: u64,
    pub layout: Layout,
    pub vk: vk::Format,
    pub kind: Kind,
    /// Om rechtstreeks in te schrijven. Een apart beeld, want zulke beelden zijn op veel
    /// videokaarten trager om in te tekenen.
    pub open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct View {
    pub kind: vk::ImageViewType,
    pub format: vk::Format,
    pub aspect: vk::ImageAspectFlags,
    pub swizzle: [vk::ComponentSwizzle; 4],
    pub level: u32,
    pub levels: u32,
    pub layer: u32,
    pub layers: u32,
    pub target: bool,
    pub open: bool,
}

pub struct Image {
    pub vk: vk::Image,
    piece: Piece,
    pub key: Key,
    size: u64,
    views: HashMap<View, vk::ImageView>,
    /// Sinds wanneer het geheugen in de gaten wordt gehouden.
    stamp: u32,
    seen: u64,
    hash: u64,
    /// De videokaart heeft erin getekend en het geheugen weet dat nog niet.
    pub modified: bool,
    /// Waar het programma er sindsdien zelf iets anders overheen zette: daar telt het geheugen.
    holes: Vec<(u64, u64)>,
    /// Hoe nieuw de inhoud is, en wanneer voor het laatst naar anderen gekeken is.
    content: u64,
    looked: u64,
    /// Geschreven sinds het laatste punt waarop alles op elkaar wachtte.
    wrote: u64,
    /// Beurt waarin het beeld voor het laatst gebruikt is.
    used: u64,
}

#[derive(Default)]
pub struct Images {
    list: Vec<Option<Image>>,
    keys: HashMap<Key, usize>,
    /// Beelden met `modified` aan, met hun begin en eind: hier wordt bij elke opdracht in gezocht.
    newer: Vec<(u64, u64, usize)>,
    clock: u64,
    epoch: u64,
    /// Hoe vaak een beeld via het geheugen moest omdat de indeling anders was.
    pub converted: u32,
    /// Hoeveel beelden uit het geheugen kwamen, en hoe lang dat duurde.
    pub loaded: (u32, std::time::Duration),
    /// Wat er met beelden gebeurt, als we tussenbeelden vastleggen.
    pub log: Option<Vec<String>>,
}

/// Snelle vingerafdruk.
pub fn hash(data: &[u8]) -> u64 {
    let mut lanes = [0x9E37_79B9_7F4A_7C15u64, 0xC2B2_AE3D_27D4_EB4F, 0x1656_67B1_9E37_79F9, 0x27D4_EB2F_1656_67C5];
    let (chunks, rest) = data.as_chunks::<32>();
    for chunk in chunks {
        for (lane, b) in lanes.iter_mut().zip(chunk.as_chunks::<8>().0) {
            *lane = (*lane ^ u64::from_le_bytes(*b)).wrapping_mul(0x9FB2_1C65_1E98_DF25).rotate_left(29);
        }
    }
    let mut out = data.len() as u64;
    for v in lanes.into_iter().chain(rest.iter().map(|b| u64::from(*b))) {
        out = (out ^ v).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        out ^= out >> 32;
    }
    out
}

/// Formaat van het beeld zelf; een ander formaat met even grote punten kan er als blik op.
fn base(format: &Format) -> vk::Format {
    use vk::Format as F;
    if format.kind.is_depth() {
        return format.vk;
    }
    if format.block == (1, 1) {
        return match format.bytes {
            1 => F::R8_UNORM,
            2 => F::R8G8_UNORM,
            4 => F::R8G8B8A8_UNORM,
            8 => F::R16G16B16A16_SFLOAT,
            16 => F::R32G32B32A32_SFLOAT,
            _ => format.vk,
        };
    }
    match format.vk {
        F::BC1_RGBA_SRGB_BLOCK => F::BC1_RGBA_UNORM_BLOCK,
        F::BC2_SRGB_BLOCK => F::BC2_UNORM_BLOCK,
        F::BC3_SRGB_BLOCK => F::BC3_UNORM_BLOCK,
        F::BC7_SRGB_BLOCK => F::BC7_UNORM_BLOCK,
        other => other,
    }
}

/// ASTC waar de videokaart zelf niets mee kan; staat er als gewone kleuren op.
pub fn unpacked(vk: &Vulkan, format: &Format) -> bool {
    !vk.can.astc && (157..=184).contains(&format.vk.as_raw())
}

impl Key {
    fn unpacked(&self) -> bool {
        self.layout.block != (1, 1) && self.vk == vk::Format::R8G8B8A8_UNORM
    }
}

fn aspects(kind: Kind) -> vk::ImageAspectFlags {
    match kind {
        Kind::Plain => vk::ImageAspectFlags::COLOR,
        k if k.has_stencil() => vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
        _ => vk::ImageAspectFlags::DEPTH,
    }
}

/// Diepte in het geheugen van de Switch naar losse vlakken voor de videokaart.
fn split(kind: Kind, data: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let word = |b: &[u8; 4]| u32::from_le_bytes(*b);
    let unit = |v: u32| (f64::from(v) / 16_777_215.0) as f32;
    match kind {
        Kind::DepthHigh24 => data.as_chunks::<4>().0.iter().map(|b| (unit(word(b) >> 8).to_le_bytes(), b[0])).fold(Default::default(), join),
        Kind::DepthLow24 => data.as_chunks::<4>().0.iter().map(|b| (unit(word(b) & 0xFF_FFFF).to_le_bytes(), b[3])).fold(Default::default(), join),
        _ => data.as_chunks::<8>().0.iter().map(|b| ([b[0], b[1], b[2], b[3]], b[4])).fold(Default::default(), join),
    }
}
fn join(mut all: (Vec<u8>, Vec<u8>), (depth, stencil): ([u8; 4], u8)) -> (Vec<u8>, Vec<u8>) {
    all.0.extend(depth);
    all.1.push(stencil);
    all
}
fn merge(kind: Kind, depth: &[u8], stencil: &[u8]) -> Vec<u8> {
    let pairs = depth.as_chunks::<4>().0.iter().zip(stencil);
    let whole = |d: &[u8; 4]| (f64::from(f32::from_le_bytes(*d).clamp(0.0, 1.0)) * 16_777_215.0).round() as u32;
    match kind {
        Kind::DepthHigh24 => pairs.flat_map(|(d, s)| (whole(d) << 8 | u32::from(*s)).to_le_bytes()).collect(),
        Kind::DepthLow24 => pairs.flat_map(|(d, s)| (whole(d) | u32::from(*s) << 24).to_le_bytes()).collect(),
        _ => pairs.flat_map(|(d, s)| [d[0], d[1], d[2], d[3], *s, 0, 0, 0]).collect(),
    }
}

impl Images {
    /// Is dit hele gebied van het beeld intussen door iets anders vervangen?
    fn replaced(&self, id: usize, from: u64, to: u64) -> bool {
        let image = self.get(id);
        let (from, to) = (from.max(image.key.cpu), to.min(image.key.cpu + image.size));
        image.holes.iter().any(|h| h.0 <= from && h.1 >= to)
    }

    /// Het programma zette zelf een heel plaatje in het geheugen, misschien over getekende beelden heen.
    /// Die zijn daar dan oud. Ze eerst in het geheugen zetten zou alleen maar wachten op de videokaart zijn.
    pub fn overwritten(&mut self, mem: &mut Memory, cpu: u64, len: u64) {
        let hit: Vec<usize> = self.newer.iter().filter(|(start, end, _)| *start < cpu + len && *end > cpu).map(|o| o.2).collect();
        for id in hit {
            let (start, size) = (self.get(id).key.cpu, self.get(id).size);
            let stamp = mem.watch(start, size);
            let seen = mem.touches();
            let image = self.get_mut(id);
            (image.stamp, image.seen) = (stamp, seen);
            if !image.holes.contains(&(cpu, cpu + len)) {
                image.holes.push((cpu, cpu + len));
            }
        }
    }

    pub fn get(&self, id: usize) -> &Image {
        self.list[id].as_ref().expect("bestaand beeld")
    }
    fn get_mut(&mut self, id: usize) -> &mut Image {
        self.list[id].as_mut().expect("bestaand beeld")
    }

    /// Het beeld bij dit stuk geheugen; maakt het als het er nog niet is.
    pub fn find(&mut self, vk: &mut Vulkan, mem: &mut Memory, cpu: u64, layout: Layout, format: &Format, open: bool) -> Result<usize> {
        let real = if unpacked(vk, format) { vk::Format::R8G8B8A8_UNORM } else { base(format) };
        let key = Key { cpu, layout, vk: real, kind: format.kind, open };
        match self.keys.get(&key) {
            Some(id) => Ok(*id),
            None => self.create(vk, mem, key),
        }
    }

    fn create(&mut self, vk: &mut Vulkan, mem: &mut Memory, key: Key) -> Result<usize> {
        use vk::{ImageCreateFlags as C, ImageUsageFlags as U};
        let l = key.layout;
        let packed = l.block != (1, 1);
        let mut flags = C::empty();
        let mut usage = U::SAMPLED | U::TRANSFER_SRC | U::TRANSFER_DST;
        if key.kind.is_depth() {
            usage |= U::DEPTH_STENCIL_ATTACHMENT;
        } else {
            flags |= C::MUTABLE_FORMAT | C::EXTENDED_USAGE;
            if !packed {
                usage |= U::COLOR_ATTACHMENT;
            }
        }
        if key.open {
            usage |= U::STORAGE;
        }
        if l.depth > 1 && !packed {
            flags |= C::TYPE_2D_ARRAY_COMPATIBLE;
        }
        if l.depth == 1 && l.layers >= 6 && l.width == l.height {
            flags |= C::CUBE_COMPATIBLE;
        }
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(if l.depth > 1 { vk::ImageType::TYPE_3D } else { vk::ImageType::TYPE_2D })
            .format(key.vk)
            .extent(vk::Extent3D { width: l.width, height: l.height, depth: l.depth })
            .mip_levels(l.levels)
            .array_layers(l.layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage);
        let (image, piece) = vk.image(&info)?;
        let cmd = vk.upload()?;
        let all = vk::ImageSubresourceRange { aspect_mask: aspects(key.kind), ..super::vulkan::COLOR };
        let start = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(all)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
        let stages = vk::PipelineStageFlags::ALL_COMMANDS;
        // SAFETY: het beeld is nieuw en van ons.
        unsafe { vk.device.cmd_pipeline_barrier(cmd, stages, stages, vk::DependencyFlags::empty(), &[], &[], &[start]) };
        let size = l.size() as u64;
        let new = Image { vk: image, piece, key, size, views: HashMap::new(), stamp: 0, seen: u64::MAX, hash: 0, modified: false, holes: Vec::new(), content: 0, looked: 0, wrote: 0, used: 0 };
        let id = self.list.iter().position(Option::is_none).unwrap_or_else(|| {
            self.list.push(None);
            self.list.len() - 1
        });
        self.list[id] = Some(new);
        self.keys.insert(key, id);
        // Eerst wat in het geheugen staat; iets nieuwers komt er bij `ready` overheen.
        self.clock += 1;
        self.load(vk, mem, id, None)?;
        Ok(id)
    }

    pub fn view(&mut self, vk: &Vulkan, id: usize, view: View) -> Result<vk::ImageView> {
        let image = self.list[id].as_mut().expect("bestaand beeld");
        if let Some(v) = image.views.get(&view) {
            return Ok(*v);
        }
        let usage = match (view.target, image.key.kind.is_depth()) {
            _ if view.open => vk::ImageUsageFlags::STORAGE,
            (false, _) => vk::ImageUsageFlags::SAMPLED,
            (true, false) => vk::ImageUsageFlags::COLOR_ATTACHMENT,
            (true, true) => vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT,
        };
        let mut usage = vk::ImageViewUsageCreateInfo::default().usage(usage);
        let [r, g, b, a] = view.swizzle;
        let info = vk::ImageViewCreateInfo::default()
            .image(image.vk)
            .view_type(view.kind)
            .format(view.format)
            .components(vk::ComponentMapping { r, g, b, a })
            .subresource_range(vk::ImageSubresourceRange { aspect_mask: view.aspect, base_mip_level: view.level, level_count: view.levels, base_array_layer: view.layer, layer_count: view.layers })
            .push_next(&mut usage);
        // SAFETY: het bereik is door de aanroeper binnen het beeld gehouden.
        let v = unsafe { vk.device.create_image_view(&info, None)? };
        image.views.insert(view, v);
        Ok(v)
    }

    /// Zorgt dat het beeld de nieuwste inhoud heeft.
    pub fn ready(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize) -> Result<()> {
        self.ready_for(vk, mem, id, false)
    }

    /// Met `over` wordt er zo meteen overheen getekend. Programma's gebruiken hetzelfde geheugen
    /// achter elkaar voor tussenbeelden van verschillende maten; wat daar in een andere indeling
    /// stond is dan afgedankt, en omzetten zou alleen maar wachten op de videokaart zijn.
    pub fn ready_for(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize, over: bool) -> Result<()> {
        if !over && !self.get(id).holes.is_empty() {
            // Wordt er wel uit gelezen, dan moeten oud en nieuw samen.
            self.save(vk, mem, id)?;
            self.load(vk, mem, id, None)?;
            self.clock += 1;
        }
        self.look(vk, mem, id)?;
        if self.get(id).looked != self.clock {
            self.gather(vk, mem, id, over)?;
            let clock = self.clock;
            self.get_mut(id).looked = clock;
        }
        self.get_mut(id).used = vk.serial();
        Ok(())
    }

    /// Haalt op wat andere beelden op hetzelfde geheugen aan nieuwers hebben.
    fn gather(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize, over: bool) -> Result<()> {
        let image = self.get(id);
        let (from, to) = (image.key.cpu, image.key.cpu + image.size);
        let near: Vec<usize> = self
            .newer
            .iter()
            .filter(|(start, end, o)| *start < to && *end > from && *o != id)
            .map(|o| o.2)
            .collect();
        for o in &near {
            self.look(vk, mem, *o)?;
        }
        let content = self.get(id).content;
        let mut others: Vec<usize> = near.into_iter().filter(|o| self.get(*o).modified && self.get(*o).content > content && !self.replaced(*o, from, to)).collect();
        if others.is_empty() {
            return Ok(());
        }
        others.sort_by_key(|o| self.get(*o).content);
        // Wat helemaal onder een nieuwer beeld ligt, doet er niet meer toe.
        let whole = |o: &usize| self.get(*o).key.cpu <= from && self.get(*o).key.cpu + self.get(*o).size >= to;
        if let Some(at) = others.iter().rposition(whole) {
            others.drain(..at);
        }
        let mut plans: Vec<_> = others.iter().map(|o| (*o, self.plan(*o, id))).collect();
        // Spellen tekenen eerst de grootste versie en maken daar de kleinere van. Is die net getekend, dan
        // is wat er in een andere indeling nog onder de kleinere ligt een afgedankt tussenbeeld.
        let first = |regions: &Option<Vec<vk::ImageCopy>>| regions.iter().flatten().any(|r| r.dst_subresource.mip_level == 0);
        if let Some(at) = plans.iter().rposition(|p| first(&p.1)).filter(|_| self.get(id).key.layout.levels > 1) {
            let mut n = 0;
            plans.retain(|p| {
                n += 1;
                n > at || p.1.is_some()
            });
        }
        let plans: Option<Vec<_>> = plans.into_iter().map(|(o, regions)| Some((o, regions?))).collect();
        if let Some(plans) = plans {
            vk.pause();
            let cmd = vk.main()?;
            vk.barrier(cmd);
            for (other, regions) in plans {
                self.say(&format!("kopie van {} delen uit", regions.len()), other);
                self.say("   naar", id);
                self.copy(vk, cmd, other, id, &regions);
                vk.barrier(cmd);
                self.get_mut(other).used = vk.serial();
            }
            self.epoch += 1;
            // Even nieuw als het nieuwste waar het vandaan komt, zodat het niet weer teruggaat.
            let content = self.get(others[others.len() - 1]).content;
            self.get_mut(id).content = content;
            return Ok(());
        }
        if over {
            self.say("andere indeling, niet opgehaald voor", id);
            return Ok(());
        }
        self.say("via het geheugen voor", id);
        // Andere indeling: via het geheugen, oudste eerst.
        self.converted += 1;
        if self.get(id).modified {
            others.push(id);
            others.sort_by_key(|o| self.get(*o).content);
        }
        for o in others {
            self.save(vk, mem, o)?;
        }
        self.load(vk, mem, id, None)?;
        self.clock += 1;
        self.get_mut(id).content = self.clock;
        Ok(())
    }

    fn say(&mut self, what: &str, id: usize) {
        if self.log.is_some() {
            let image = self.get(id);
            let (key, content) = (image.key, image.content);
            let line = format!("{what} {:#x} {}x{} niveaus {} {:?} (stand {content})", key.cpu, key.layout.width, key.layout.height, key.layout.levels, key.vk);
            self.log.iter_mut().for_each(|l| l.push(line.clone()));
        }
    }

    fn mark(&mut self, id: usize) {
        if !self.get(id).modified {
            let image = self.get_mut(id);
            image.modified = true;
            let (start, end) = (image.key.cpu, image.key.cpu + image.size);
            self.newer.push((start, end, id));
        }
    }

    /// De videokaart begint in dit beeld te tekenen. Wat er nu in het geheugen staat is vanaf hier oud:
    /// sinds `ready` kan daar nog een ouder beeld naartoe geschreven zijn, en dat mag er niet overheen.
    pub fn begin(&mut self, mem: &mut Memory, id: usize) {
        let image = self.get(id);
        if image.seen != mem.touches() {
            let (cpu, size) = (image.key.cpu, image.size);
            if mem.changed_since(cpu, size, image.stamp) {
                let stamp = mem.watch(cpu, size);
                let now = hash(&mem.bytes(cpu, size).unwrap_or_default());
                let image = self.get_mut(id);
                (image.stamp, image.hash) = (stamp, now);
            }
            self.get_mut(id).seen = mem.touches();
        }
        self.clock += 1;
        self.mark(id);
        let clock = self.clock;
        let image = self.get_mut(id);
        (image.content, image.looked) = (clock, clock);
        image.holes.clear();
        self.bury(id, false);
    }

    /// Oudere beelden die helemaal onder dit beeld liggen hebben niets meer dat telt. Met `partly`
    /// haalt ook wie er half onder ligt zijn inhoud voortaan weer uit het geheugen.
    fn bury(&mut self, id: usize, partly: bool) {
        let top = self.get(id);
        let (from, to, content) = (top.key.cpu, top.key.cpu + top.size, top.content);
        let list = &mut self.list;
        self.newer.retain(|&(start, end, o)| {
            if start >= to || end <= from || o == id {
                return true;
            }
            let image = list[o].as_mut().expect("bestaand beeld");
            if image.content >= content {
                return true;
            }
            let under = start >= from && end <= to;
            if !(under || partly) {
                return true;
            }
            image.modified = false;
            image.holes.clear();
            image.content = 0;
            if partly {
                // Dwingt opnieuw laden af, ook als het geheugen toevallig hetzelfde lijkt.
                (image.hash, image.stamp, image.seen) = (!image.hash, 0, u64::MAX);
            }
            false
        });
    }

    /// Er is in getekend; wie het leest moet daarop wachten.
    pub fn wrote(&mut self, id: usize) {
        self.get_mut(id).wrote = self.epoch + 1;
    }
    pub fn must_wait(&self, id: usize) -> bool {
        self.get(id).wrote == self.epoch + 1
    }
    /// Alles wat hiervoor geschreven is, is nu klaar.
    pub fn waited(&mut self) {
        self.epoch += 1;
    }

    /// Is het geheugen beschreven, en is de inhoud echt anders, dan gaat die naar de videokaart.
    fn look(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize) -> Result<()> {
        let image = self.get(id);
        if image.seen == mem.touches() {
            return Ok(());
        }
        let (cpu, size) = (image.key.cpu, image.size);
        if mem.changed_since(cpu, size, image.stamp) {
            let stamp = mem.watch(cpu, size);
            let raw = mem.bytes(cpu, size).unwrap_or_default();
            let now = hash(&raw);
            let image = self.get_mut(id);
            image.stamp = stamp;
            if !self.get(id).holes.is_empty() {
                // Nog een wijziging erbij: voeg alles samen in het geheugen en begin daarvandaan.
                self.save(vk, mem, id)?;
                self.load(vk, mem, id, None)?;
                self.clock += 1;
            } else if self.get(id).hash != now {
                self.load(vk, mem, id, Some(raw))?;
                self.clock += 1;
            }
        }
        self.get_mut(id).seen = mem.touches();
        Ok(())
    }

    /// Zet het geheugen van de Switch op de videokaart.
    fn load(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize, raw: Option<Vec<u8>>) -> Result<()> {
        self.say("laadt uit het geheugen", id);
        let began = std::time::Instant::now();
        let image = self.list[id].as_mut().expect("bestaand beeld");
        let (key, size) = (image.key, image.size);
        let stamp = mem.watch(key.cpu, size);
        let mut raw = raw.or_else(|| mem.bytes(key.cpu, size).ok()).unwrap_or_default();
        raw.resize(size as usize, 0);
        (image.stamp, image.hash, image.seen) = (stamp, hash(&raw), mem.touches());
        // Wat de videokaart elders nieuwer heeft komt hier nog overheen.
        (image.modified, image.content) = (false, 0);
        image.holes.clear();
        self.newer.retain(|o| o.2 != id);
        let linear = key.layout.untile(&raw);
        drop(raw);
        let planes = if key.kind.has_stencil() {
            let (depth, stencil) = split(key.kind, &linear);
            vec![(vk::ImageAspectFlags::DEPTH, 4, depth), (vk::ImageAspectFlags::STENCIL, 1, stencil)]
        } else {
            vec![(aspects(key.kind), key.layout.bytes, linear)]
        };
        for (aspect, bytes, data) in planes {
            let mut from = 0;
            for level in 0..key.layout.levels {
                let l = key.layout.level(level);
                let line = l.line / key.layout.bytes as usize * bytes as usize;
                let len = line * l.rows * l.depth as usize * key.layout.layers as usize;
                let (buffer, offset) = if key.unpacked() {
                    let slices = l.depth as usize * key.layout.layers as usize;
                    let (width, height) = (l.width as usize, l.height as usize);
                    let (buffer, offset, to) = vk.ring((width * height * 4 * slices) as u64, 16)?;
                    for (raw, to) in data[from..from + len].chunks_exact(len / slices).zip(to.chunks_exact_mut(width * height * 4)) {
                        astc::decode(raw, key.layout.block, width, height, to);
                    }
                    (buffer, offset)
                } else {
                    let (buffer, offset, to) = vk.ring(len as u64, 16)?;
                    to.copy_from_slice(&data[from..from + len]);
                    (buffer, offset)
                };
                from += len;
                let region = Self::region(&key, level, aspect, offset);
                // Is het beeld deze beurt al gebruikt, dan hoort de nieuwe inhoud erachteraan.
                let used = self.get(id).used == vk.serial();
                let cmd = if used {
                    vk.pause();
                    let cmd = vk.main()?;
                    vk.barrier(cmd);
                    cmd
                } else {
                    vk.upload()?
                };
                let image = self.get(id).vk;
                // SAFETY: bron en doel bestaan en zijn groot genoeg voor het gebied.
                unsafe { vk.device.cmd_copy_buffer_to_image(cmd, buffer, image, vk::ImageLayout::GENERAL, &[region]) };
                if used {
                    vk.barrier(cmd);
                }
            }
        }
        self.loaded = (self.loaded.0 + 1, self.loaded.1 + began.elapsed());
        Ok(())
    }

    fn region(key: &Key, level: u32, aspect: vk::ImageAspectFlags, offset: u64) -> vk::BufferImageCopy {
        let l = key.layout.level(level);
        vk::BufferImageCopy::default()
            .buffer_offset(offset)
            .image_subresource(vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: level, base_array_layer: 0, layer_count: key.layout.layers })
            .image_extent(vk::Extent3D { width: l.width, height: l.height, depth: l.depth })
    }

    /// Schrijft wat de videokaart tekende terug naar het geheugen van de Switch.
    fn save(&mut self, vk: &mut Vulkan, mem: &mut Memory, id: usize) -> Result<()> {
        // Een ouder beeld dat er maar half onder ligt gaat eerst, anders is de rest daarvan kwijt.
        let top = self.get(id);
        let (start, end, content) = (top.key.cpu, top.key.cpu + top.size, top.content);
        let half = |from: u64, to: u64| from < end && to > start && (from < start || to > end);
        let mut older: Vec<usize> = self.newer.iter().filter(|(from, to, o)| half(*from, *to) && *o != id && self.get(*o).content < content).map(|o| o.2).collect();
        older.sort_by_key(|o| self.get(*o).content);
        for o in older {
            if self.get(o).modified {
                self.save(vk, mem, o)?;
            }
        }
        self.say("schrijft naar het geheugen", id);
        let image = self.get(id);
        let (key, size, from) = (image.key, image.size, image.vk);
        let planes: &[(vk::ImageAspectFlags, u32)] =
            if key.kind.has_stencil() { &[(vk::ImageAspectFlags::DEPTH, 4), (vk::ImageAspectFlags::STENCIL, 1)] } else { &[(aspects(key.kind), key.layout.bytes)] };
        let unit = |level: u32, bytes: u32| {
            let l = key.layout.level(level);
            l.line / key.layout.bytes as usize * bytes as usize * l.rows * l.depth as usize * key.layout.layers as usize
        };
        let levels = 0..key.layout.levels;
        let total: u64 = planes.iter().flat_map(|(_, b)| levels.clone().map(move |l| (unit(l, *b) as u64).next_multiple_of(16))).sum();
        let buffer = vk.buffer(total, true)?;
        vk.pause();
        let cmd = vk.main()?;
        vk.barrier(cmd);
        let (mut at, mut parts) = (0, Vec::new());
        for (aspect, bytes) in planes {
            for level in levels.clone() {
                let region = Self::region(&key, level, *aspect, at);
                // SAFETY: de buffer is precies zo groot als alle gebieden samen.
                unsafe { vk.device.cmd_copy_image_to_buffer(cmd, from, vk::ImageLayout::GENERAL, buffer.vk, &[region]) };
                parts.push((at as usize, unit(level, *bytes)));
                at += (unit(level, *bytes) as u64).next_multiple_of(16);
            }
        }
        vk.barrier(cmd);
        self.epoch += 1;
        let serial = vk.submit()?;
        vk.wait(serial)?;
        // SAFETY: de videokaart is klaar met schrijven en de buffer blijft tot `discard` bestaan.
        let data = unsafe { std::slice::from_raw_parts(buffer.piece.host, total as usize) };
        let plane = |n: usize| -> Vec<u8> { parts[n * key.layout.levels as usize..][..key.layout.levels as usize].iter().map(|(at, len)| &data[*at..at + len]).collect::<Vec<_>>().concat() };
        let linear = if key.kind.has_stencil() { merge(key.kind, &plane(0), &plane(1)) } else { plane(0) };
        vk.discard(Garbage::Buffer(buffer));
        if let Ok(mut raw) = mem.bytes(key.cpu, size) {
            let old = raw.clone();
            key.layout.tile(&linear, &mut raw);
            // Waar een ander beeld nieuwer is, blijft het geheugen zoals het was.
            let content = self.get(id).content;
            for other in self.newer.iter().filter(|o| o.2 != id).map(|o| self.get(o.2)).filter(|o| o.content > content) {
                let (from, to) = (other.key.cpu.max(key.cpu), (other.key.cpu + other.size).min(key.cpu + size));
                if from < to {
                    let part = (from - key.cpu) as usize..(to - key.cpu) as usize;
                    raw[part.clone()].copy_from_slice(&old[part]);
                }
            }
            for (from, to) in &self.get(id).holes {
                let (from, to) = ((*from).max(key.cpu), (*to).min(key.cpu + size));
                let part = (from - key.cpu) as usize..(to - key.cpu) as usize;
                raw[part.clone()].copy_from_slice(&old[part]);
            }
            let _ = mem.write(key.cpu, &raw);
            let stamp = mem.watch(key.cpu, size);
            let touches = mem.touches();
            let image = self.get_mut(id);
            (image.hash, image.stamp, image.seen) = (hash(&raw), stamp, touches);
        }
        self.bury(id, true);
        self.get_mut(id).modified = false;
        self.get_mut(id).holes.clear();
        self.newer.retain(|o| o.2 != id);
        Ok(())
    }

    /// Brengt het geheugen in dit gebied bij met wat de videokaart tekende.
    pub fn settle(&mut self, vk: &mut Vulkan, mem: &mut Memory, cpu: u64, len: u64) -> Result<()> {
        let mut hit: Vec<usize> = self.newer.iter().filter(|(start, end, _)| *start < cpu + len && *end > cpu).map(|o| o.2).collect();
        hit.sort_by_key(|o| self.get(*o).content);
        for id in hit {
            if self.replaced(id, cpu, cpu + len) {
                continue;
            }
            self.look(vk, mem, id)?;
            if self.get(id).modified {
                self.save(vk, mem, id)?;
            }
        }
        Ok(())
    }

    /// Welke delen van `from` rechtstreeks op delen van `to` passen. `None` als de indeling verschilt.
    fn plan(&self, from: usize, to: usize) -> Option<Vec<vk::ImageCopy>> {
        let (a, b) = (&self.get(from).key, &self.get(to).key);
        let (la, lb) = (&a.layout, &b.layout);
        if a.unpacked() || b.unpacked() || la.bytes != lb.bytes || la.pitch != lb.pitch || a.kind != b.kind {
            return None;
        }
        let parts = |key: &Key| {
            let stride = if key.layout.layers > 1 { key.layout.layer_stride() } else { 0 };
            let layout = key.layout;
            let cpu = key.cpu;
            (0..layout.levels).flat_map(move |level| (0..layout.layers).map(move |layer| (cpu + (layout.level(level).offset + layer as usize * stride) as u64, level, layer)))
        };
        let (start, end) = (b.cpu, b.cpu + self.get(to).size);
        let goal: HashMap<u64, (u32, u32)> = parts(b).map(|(at, level, layer)| (at, (level, layer))).collect();
        let mut out = Vec::new();
        for (at, level, layer) in parts(a) {
            let x = la.level(level);
            if at >= end || at + x.tiles.size() as u64 <= start {
                continue;
            }
            let (to_level, to_layer) = *goal.get(&at)?;
            let y = lb.level(to_level);
            if la.pitch == 0 && !x.tiles.same_rows(&y.tiles) {
                return None;
            }
            // Maten in blokjes; de bron telt in zijn eigen beeldpunten.
            let (wide, high) = ((x.line.min(y.line) / la.bytes as usize) as u32, x.rows.min(y.rows) as u32);
            let extent = vk::Extent3D {
                width: (wide * la.block.0).min(x.width),
                height: (high * la.block.1).min(x.height),
                depth: x.depth.min(y.depth),
            };
            let side = |level, layer| vk::ImageSubresourceLayers { aspect_mask: aspects(a.kind), mip_level: level, base_array_layer: layer, layer_count: 1 };
            out.push(vk::ImageCopy::default().src_subresource(side(level, layer)).dst_subresource(side(to_level, to_layer)).extent(extent));
        }
        Some(out)
    }

    fn copy(&self, vk: &Vulkan, cmd: vk::CommandBuffer, from: usize, to: usize, regions: &[vk::ImageCopy]) {
        if !regions.is_empty() {
            let general = vk::ImageLayout::GENERAL;
            // SAFETY: `plan` houdt de gebieden binnen beide beelden en de formaten zijn even groot.
            unsafe { vk.device.cmd_copy_image(cmd, self.get(from).vk, general, self.get(to).vk, general, regions) };
        }
    }

    /// Het nieuwste beeld dat op dit adres getekend is.
    pub fn drawn_at(&self, cpu: u64) -> Option<usize> {
        self.newer.iter().filter(|o| o.0 == cpu).map(|o| o.2).filter(|o| !self.get(*o).key.kind.is_depth()).max_by_key(|o| self.get(*o).content)
    }

    /// Ruimt op wat lang niet gebruikt is, als het geheugen vol raakt.
    pub fn trim(&mut self, vk: &mut Vulkan, mem: &mut Memory, budget: u64) -> Result<()> {
        if vk.in_use < budget {
            return Ok(());
        }
        let now = vk.serial();
        let mut old: Vec<(u64, usize)> = self.list.iter().enumerate().filter_map(|(i, p)| p.as_ref().map(|p| (p.used, i))).filter(|(used, _)| used + 30 < now).collect();
        old.sort();
        for (_, id) in old.into_iter().take(64) {
            self.look(vk, mem, id)?;
            if self.get(id).modified {
                self.save(vk, mem, id)?;
            }
            let image = self.list[id].take().expect("bestaand beeld");
            self.keys.remove(&image.key);
            vk.discard(Garbage::Image(image.vk, image.piece, image.views.into_values().collect()));
        }
        Ok(())
    }

    /// Gooit alles weg; hoort bij het afsluiten.
    pub fn clear(&mut self, vk: &mut Vulkan) {
        for image in self.list.drain(..).flatten() {
            vk.discard(Garbage::Image(image.vk, image.piece, image.views.into_values().collect()));
        }
        self.keys.clear();
        self.newer.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nx::gpu::formats;
    use crate::nx::mem::{Kind as Use, R, W};

    /// Een beeld met kleinere versies, waarvan alleen de grootste net getekend is, over een groot oud beeld.
    /// Dat hoort op de videokaart te blijven, zonder omweg langs het geheugen.
    #[test]
    fn a_fresh_first_level_needs_no_detour() {
        let Ok(mut vk) = Vulkan::new() else { return };
        let (mut images, mut mem) = (Images::default(), Memory::default());
        let cpu = 0x10_0000;
        assert!(mem.map(cpu, 0x4_0000, Use::Heap, R | W));
        let format = formats::target(0xE0).unwrap();
        let layout = |width, height, high, levels| Layout { width, height, depth: 1, layers: 1, levels, bytes: 4, block: (1, 1), high, deep: 0, pitch: 0, stride: 0 };
        let old = images.find(&mut vk, &mut mem, cpu, layout(160, 180, 4, 1), &format, false).unwrap();
        let top = images.find(&mut vk, &mut mem, cpu, layout(48, 48, 3, 1), &format, false).unwrap();
        for id in [old, top] {
            images.ready_for(&mut vk, &mut mem, id, true).unwrap();
            images.begin(&mut mem, id);
        }
        let all = images.find(&mut vk, &mut mem, cpu, layout(40, 48, 3, 5), &format, false).unwrap();
        images.ready(&mut vk, &mut mem, all).unwrap();
        assert_eq!((images.converted, images.get(all).content), (0, images.get(top).content));
        // Zonder verse grootste versie moet het oude beeld er wel in terug te vinden zijn.
        images.begin(&mut mem, old);
        images.ready(&mut vk, &mut mem, all).unwrap();
        assert_eq!(images.converted, 1);
        images.clear(&mut vk);
    }

    /// Het programma zet een plaatje over een deel van een getekend beeld: daar telt het plaatje, de rest
    /// blijft wat getekend is, en zolang niemand dat leest hoeft er niets heen en weer.
    #[test]
    fn a_picture_over_a_drawing_keeps_the_rest() {
        let Ok(mut vk) = Vulkan::new() else { return };
        let (mut images, mut mem) = (Images::default(), Memory::default());
        let cpu = 0x10_0000;
        assert!(mem.map(cpu, 0x4_0000, Use::Heap, R | W));
        let format = formats::target(0xD5).unwrap();
        let layout = Layout { width: 128, height: 64, depth: 1, layers: 1, levels: 1, bytes: 4, block: (1, 1), high: 3, deep: 0, pitch: 0, stride: 0 };
        mem.write(cpu, &[0x77; 0x8000]).unwrap();
        let id = images.find(&mut vk, &mut mem, cpu, layout, &format, false).unwrap();
        images.ready_for(&mut vk, &mut mem, id, true).unwrap();
        images.begin(&mut mem, id);
        mem.write(cpu, &[0x11; 0x1000]).unwrap();
        images.overwritten(&mut mem, cpu, 0x1000);
        let loads = images.loaded.0;
        // Lezen uit het plaatje en opnieuw erin tekenen mag niets heen en weer schuiven.
        images.settle(&mut vk, &mut mem, cpu, 0x1000).unwrap();
        images.ready_for(&mut vk, &mut mem, id, true).unwrap();
        assert!(images.get(id).modified && images.loaded.0 == loads);
        // Het hele gebied lezen wel: plaatje vooraan, tekening erachter.
        mem.write(cpu + 0x1000, &[0x22; 4]).unwrap();
        images.settle(&mut vk, &mut mem, cpu, 0x8000).unwrap();
        let raw = mem.bytes(cpu, 0x8000).unwrap();
        assert!(raw[..0x1000].iter().all(|b| *b == 0x11) && raw[0x1000..].iter().all(|b| *b == 0x77));
        images.clear(&mut vk);
    }

    /// Twee beelden op hetzelfde geheugen: het oude gaat pas naar het geheugen als het nieuwe al
    /// klaargezet is om in te tekenen. De nieuwe tekening moet dan blijven staan.
    #[test]
    fn a_fresh_drawing_survives_writing_back_an_older_one() {
        let Ok(mut vk) = Vulkan::new() else { return };
        let (mut images, mut mem) = (Images::default(), Memory::default());
        let cpu = 0x10_0000;
        assert!(mem.map(cpu, 0x2_0000, Use::Heap, R | W));
        let format = formats::target(0xD5).unwrap();
        let layout = |width, height, high| Layout { width, height, depth: 1, layers: 1, levels: 1, bytes: 4, block: (1, 1), high, deep: 0, pitch: 0, stride: 0 };
        let old = images.find(&mut vk, &mut mem, cpu, layout(128, 128, 2), &format, false).unwrap();
        let new = images.find(&mut vk, &mut mem, cpu, layout(16, 16, 1), &format, false).unwrap();
        let paint = |images: &Images, vk: &mut Vulkan, id, value| {
            let cmd = vk.main().unwrap();
            let color = vk::ClearColorValue { float32: [value; 4] };
            // SAFETY: het beeld bestaat en staat in de algemene stand.
            unsafe { vk.device.cmd_clear_color_image(cmd, images.get(id).vk, vk::ImageLayout::GENERAL, &color, &[super::super::vulkan::COLOR]) };
            vk.barrier(cmd);
        };
        images.ready_for(&mut vk, &mut mem, old, true).unwrap();
        images.begin(&mut mem, old);
        paint(&images, &mut vk, old, 1.0);
        images.ready_for(&mut vk, &mut mem, new, true).unwrap();
        images.settle(&mut vk, &mut mem, cpu, 0x2_0000).unwrap();
        assert_eq!(mem.read::<4>(cpu).unwrap(), [255; 4]);
        images.begin(&mut mem, new);
        paint(&images, &mut vk, new, 0.0);
        images.ready(&mut vk, &mut mem, new).unwrap();
        assert!(images.get(new).modified);
        images.settle(&mut vk, &mut mem, cpu, 0x2_0000).unwrap();
        assert_eq!(mem.read::<4>(cpu).unwrap(), [0; 4]);
        images.clear(&mut vk);
    }

    #[test]
    fn depth_survives_the_conversion() {
        let data: Vec<u8> = (0..4096u32).flat_map(|i| (i * 1_048_573).to_le_bytes()).collect();
        for kind in [Kind::DepthHigh24, Kind::DepthLow24] {
            let (depth, stencil) = split(kind, &data);
            assert_eq!(merge(kind, &depth, &stencil), data);
        }
    }
}
