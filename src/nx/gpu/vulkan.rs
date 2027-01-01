//! Toegang tot de videokaart van de speler: apparaat kiezen, geheugen verdelen en opdrachten
//! in beurten wegsturen.

use ash::vk;
use std::collections::BTreeMap;
use std::ffi::CStr;

pub type Result<T> = std::result::Result<T, vk::Result>;

/// Zoveel beurten kunnen er tegelijk onderweg zijn.
/// Zoveel beurten mogen er bij de videokaart in de rij staan. Een druk beeld heeft er zo zes nodig;
/// met te weinig staat de processor te wachten terwijl hij al aan het volgende beeld kan werken.
const BATCHES: usize = 10;
const CHUNK: u64 = 16 << 20;
const BLOCK: u64 = 64 << 20;

/// Wat de videokaart kan, voor zover niet vanzelfsprekend.
#[derive(Clone, Copy, Default, Debug)]
pub struct Abilities {
    pub depth_clamp: bool,
    pub anisotropy: f32,
    pub wireframe: bool,
    pub logic: bool,
    pub cube_arrays: bool,
    pub large_points: f32,
    pub divisor: bool,
    pub bc: bool,
    pub astc: bool,
    pub etc: bool,
    pub uniform_align: u64,
    pub storage_align: u64,
    pub border_color: bool,
    /// In elk soort beeld lezen en schrijven zonder het formaat vooraf te noemen.
    pub surfaces: bool,
    /// Alleen een tekenprogramma maken als het al in de verzameling zit.
    pub only_known: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub memory: vk::DeviceMemory,
    pub offset: u64,
    size: u64,
    kind: (u32, bool),
    block: usize,
    /// Zichtbaar voor de processor, of leeg.
    pub host: *mut u8,
}

struct Block {
    memory: vk::DeviceMemory,
    size: u64,
    free: BTreeMap<u64, u64>,
    host: *mut u8,
}

#[derive(Clone, Copy)]
pub struct Buffer {
    pub vk: vk::Buffer,
    pub piece: Piece,
}

pub enum Garbage {
    Image(vk::Image, Piece, Vec<vk::ImageView>),
    Buffer(Buffer),
    Pipeline(vk::Pipeline),
}

#[derive(Default)]
struct Batch {
    pool: vk::CommandPool,
    upload: vk::CommandBuffer,
    main: vk::CommandBuffer,
    /// Waarde van de teller als deze beurt klaar is; 0 is nooit verstuurd.
    serial: u64,
    started: bool,
    uploads: bool,
    sets: Vec<vk::DescriptorPool>,
    set: usize,
    chunks: Vec<(Buffer, u64)>,
    chunk: usize,
    used: u64,
    garbage: Vec<Garbage>,
}

pub struct Vulkan {
    _entry: ash::Entry,
    instance: ash::Instance,
    messenger: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    pub device: ash::Device,
    physical: vk::PhysicalDevice,
    queue: vk::Queue,
    memories: vk::PhysicalDeviceMemoryProperties,
    pub can: Abilities,
    pub name: String,
    /// Hoelang er op de videokaart gewacht is.
    pub waited: std::cell::Cell<std::time::Duration>,
    blocks: std::collections::HashMap<(u32, bool), Vec<Option<Block>>>,
    /// Bytes die nu voor beelden en buffers in gebruik zijn.
    pub in_use: u64,
    timeline: vk::Semaphore,
    batches: [Batch; BATCHES],
    now: usize,
    serial: u64,
    pub pipelines: vk::PipelineCache,
    /// Er loopt een tekenronde.
    pub drawing: bool,
}

/// Hulpmiddel bij ontwikkelen: laat de controlelaag van Vulkan meekijken.
fn checking() -> bool {
    std::env::var_os("HRG_VULKAN_CHECK").is_some()
}

unsafe extern "system" fn complain(
    _: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _: *mut std::ffi::c_void,
) -> vk::Bool32 {
    // SAFETY: Vulkan geeft geldige gegevens mee voor de duur van de aanroep.
    let text = unsafe { (*data).message_as_c_str() };
    eprintln!("vulkan: {}", text.map(CStr::to_string_lossy).unwrap_or_default());
    vk::FALSE
}

pub const COLOR: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: vk::REMAINING_MIP_LEVELS,
    base_array_layer: 0,
    layer_count: vk::REMAINING_ARRAY_LAYERS,
};

impl Vulkan {
    pub fn new() -> std::result::Result<Self, String> {
        // SAFETY: gewone opbouw van Vulkan; alles wat gemaakt wordt blijft van deze structuur.
        unsafe {
            let entry = ash::Entry::load().map_err(|_| "er is geen Vulkan-stuurprogramma geïnstalleerd".to_string())?;
            let version = entry.try_enumerate_instance_version().ok().flatten().unwrap_or(vk::API_VERSION_1_0);
            if version < vk::API_VERSION_1_3 {
                return Err("het Vulkan-stuurprogramma is te oud (1.3 nodig)".into());
            }
            let app = vk::ApplicationInfo::default().application_name(c"Holy Retro Grail").api_version(vk::API_VERSION_1_3);
            let (mut layers, mut extensions) = (Vec::new(), Vec::new());
            if checking() {
                layers.push(c"VK_LAYER_KHRONOS_validation".as_ptr());
                extensions.push(ash::ext::debug_utils::NAME.as_ptr());
            }
            let fail = |e: vk::Result| format!("Vulkan start niet ({e})");
            let info = vk::InstanceCreateInfo::default().application_info(&app).enabled_layer_names(&layers).enabled_extension_names(&extensions);
            let instance = entry.create_instance(&info, None).map_err(fail)?;
            let messenger = checking()
                .then(|| {
                    let utils = ash::ext::debug_utils::Instance::new(&entry, &instance);
                    let info = vk::DebugUtilsMessengerCreateInfoEXT::default()
                        .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
                        .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION)
                        .pfn_user_callback(Some(complain));
                    utils.create_debug_utils_messenger(&info, None).ok().map(|m| (utils, m))
                })
                .flatten();
            let made = Self::pick(&entry, &instance);
            let (device, queue, family, physical, can) = match made {
                Ok(made) => made,
                Err(e) => {
                    if let Some((utils, m)) = messenger {
                        utils.destroy_debug_utils_messenger(m, None);
                    }
                    instance.destroy_instance(None);
                    return Err(e);
                }
            };
            let memories = instance.get_physical_device_memory_properties(physical);
            let name = instance.get_physical_device_properties(physical).device_name_as_c_str().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let mut kind = vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
            let timeline = device.create_semaphore(&vk::SemaphoreCreateInfo::default().push_next(&mut kind), None).map_err(fail)?;
            let saved = super::pipelines::saved();
            let pipelines = device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default().initial_data(&saved), None).map_err(fail)?;
            let mut batches: [Batch; BATCHES] = Default::default();
            for batch in &mut batches {
                let info = vk::CommandPoolCreateInfo::default().queue_family_index(family).flags(vk::CommandPoolCreateFlags::TRANSIENT);
                batch.pool = device.create_command_pool(&info, None).map_err(fail)?;
                let info = vk::CommandBufferAllocateInfo::default().command_pool(batch.pool).command_buffer_count(2);
                let both = device.allocate_command_buffers(&info).map_err(fail)?;
                (batch.upload, batch.main) = (both[0], both[1]);
            }
            Ok(Self {
                _entry: entry,
                instance,
                messenger,
                device,
                physical,
                queue,
                memories,
                can,
                name,
                waited: Default::default(),
                blocks: Default::default(),
                in_use: 0,
                timeline,
                batches,
                now: 0,
                serial: 1,
                pipelines,
                drawing: false,
            })
        }
    }

    /// Kiest de snelste videokaart die alles heeft wat we nodig hebben.
    #[allow(clippy::type_complexity)]
    unsafe fn pick(entry: &ash::Entry, instance: &ash::Instance) -> std::result::Result<(ash::Device, vk::Queue, u32, vk::PhysicalDevice, Abilities), String> {
        let _ = entry;
        let mut why = "geen videokaart met Vulkan gevonden".to_string();
        let mut list: Vec<_> = instance.enumerate_physical_devices().unwrap_or_default().into_iter().map(|p| (instance.get_physical_device_properties(p), p)).collect();
        list.sort_by_key(|(p, _)| match p.device_type {
            vk::PhysicalDeviceType::DISCRETE_GPU => 0,
            vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
            vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
            _ => 3,
        });
        for (properties, physical) in list {
            let name = properties.device_name_as_c_str().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if properties.api_version < vk::API_VERSION_1_3 {
                why = format!("{name} kan geen Vulkan 1.3");
                continue;
            }
            let (mut f11, mut f12, mut f13) = (vk::PhysicalDeviceVulkan11Features::default(), vk::PhysicalDeviceVulkan12Features::default(), vk::PhysicalDeviceVulkan13Features::default());
            let mut all = vk::PhysicalDeviceFeatures2::default().push_next(&mut f11).push_next(&mut f12).push_next(&mut f13);
            instance.get_physical_device_features2(physical, &mut all);
            let has = all.features;
            let mut subgroups = vk::PhysicalDeviceSubgroupProperties::default();
            instance.get_physical_device_properties2(physical, &mut vk::PhysicalDeviceProperties2::default().push_next(&mut subgroups));
            let needed = [
                (f11.shader_draw_parameters, "shaderDrawParameters"),
                (subgroups.supported_operations.contains(vk::SubgroupFeatureFlags::QUAD).into(), "quadOperations"),
                (f12.timeline_semaphore, "timelineSemaphore"),
                (f13.dynamic_rendering, "dynamicRendering"),
                (f13.shader_demote_to_helper_invocation, "shaderDemoteToHelperInvocation"),
                (has.independent_blend, "independentBlend"),
                (has.shader_clip_distance, "shaderClipDistance"),
                (has.dual_src_blend, "dualSrcBlend"),
            ];
            if let Some((_, missing)) = needed.iter().find(|n| n.0 == vk::FALSE) {
                why = format!("{name} mist {missing}");
                continue;
            }
            let families = instance.get_physical_device_queue_family_properties(physical);
            let Some(family) = families.iter().position(|f| f.queue_flags.contains(vk::QueueFlags::GRAPHICS)) else { continue };
            let extensions = instance.enumerate_device_extension_properties(physical).unwrap_or_default();
            let offers = |wanted: &CStr| extensions.iter().any(|e| e.extension_name_as_c_str() == Ok(wanted));
            let mut names = Vec::new();
            let divisor = offers(ash::ext::vertex_attribute_divisor::NAME);
            let border = offers(ash::ext::custom_border_color::NAME);
            if divisor {
                names.push(ash::ext::vertex_attribute_divisor::NAME.as_ptr());
            }
            if border {
                names.push(ash::ext::custom_border_color::NAME.as_ptr());
            }
            let yes = |b: vk::Bool32| b != vk::FALSE;
            let can = Abilities {
                depth_clamp: yes(has.depth_clamp),
                anisotropy: if yes(has.sampler_anisotropy) { properties.limits.max_sampler_anisotropy } else { 1.0 },
                wireframe: yes(has.fill_mode_non_solid),
                logic: yes(has.logic_op),
                cube_arrays: yes(has.image_cube_array),
                large_points: if yes(has.large_points) { properties.limits.point_size_range[1] } else { 1.0 },
                divisor,
                bc: yes(has.texture_compression_bc),
                astc: yes(has.texture_compression_astc_ldr),
                etc: yes(has.texture_compression_etc2),
                uniform_align: properties.limits.min_uniform_buffer_offset_alignment.max(16),
                storage_align: properties.limits.min_storage_buffer_offset_alignment.max(16),
                border_color: border,
                only_known: yes(f13.pipeline_creation_cache_control),
                surfaces: yes(has.shader_storage_image_read_without_format) && yes(has.shader_storage_image_write_without_format),
            };
            let features = vk::PhysicalDeviceFeatures::default()
                .robust_buffer_access(true)
                .independent_blend(true)
                .dual_src_blend(true)
                .shader_clip_distance(true)
                .shader_image_gather_extended(yes(has.shader_image_gather_extended))
                .shader_storage_image_read_without_format(can.surfaces)
                .shader_storage_image_write_without_format(can.surfaces)
                .depth_clamp(can.depth_clamp)
                .depth_bias_clamp(yes(has.depth_bias_clamp))
                .sampler_anisotropy(yes(has.sampler_anisotropy))
                .fill_mode_non_solid(can.wireframe)
                .logic_op(can.logic)
                .image_cube_array(can.cube_arrays)
                .large_points(yes(has.large_points))
                .texture_compression_bc(can.bc)
                .texture_compression_astc_ldr(can.astc)
                .texture_compression_etc2(can.etc);
            let mut f11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
            let mut f12 = vk::PhysicalDeviceVulkan12Features::default().timeline_semaphore(true);
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().dynamic_rendering(true).pipeline_creation_cache_control(can.only_known).shader_demote_to_helper_invocation(true);
            let mut by = vk::PhysicalDeviceVertexAttributeDivisorFeaturesEXT::default().vertex_attribute_instance_rate_divisor(true).vertex_attribute_instance_rate_zero_divisor(true);
            let mut edge = vk::PhysicalDeviceCustomBorderColorFeaturesEXT::default().custom_border_colors(true).custom_border_color_without_format(true);
            let queues = [vk::DeviceQueueCreateInfo::default().queue_family_index(family as u32).queue_priorities(&[1.0])];
            let mut info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names)
                .enabled_features(&features)
                .push_next(&mut f11)
                .push_next(&mut f12)
                .push_next(&mut f13);
            if divisor {
                info = info.push_next(&mut by);
            }
            if border {
                info = info.push_next(&mut edge);
            }
            match instance.create_device(physical, &info, None) {
                Ok(device) => {
                    let queue = device.get_device_queue(family as u32, 0);
                    return Ok((device, queue, family as u32, physical, can));
                }
                Err(e) => why = format!("{name} start niet ({e})"),
            }
        }
        Err(why)
    }

    // ---- Geheugen ----

    fn allocate(&mut self, need: vk::MemoryRequirements, image: bool, wanted: &[vk::MemoryPropertyFlags]) -> Result<Piece> {
        let kinds = &self.memories.memory_types[..self.memories.memory_type_count as usize];
        let fits: Vec<_> = wanted
            .iter()
            .filter_map(|w| kinds.iter().enumerate().find(|(i, k)| need.memory_type_bits >> i & 1 != 0 && k.property_flags.contains(*w)).map(|(i, k)| (i as u32, k.property_flags)))
            .collect();
        // Het snelste geheugen is vaak klein. Is het vol, dan is het gewone ook goed.
        let mut result = Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY);
        for (index, flags) in fits {
            result = self.allocate_from(need, image, index, flags);
            if !matches!(result, Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY)) {
                break;
            }
        }
        result
    }

    fn allocate_from(&mut self, need: vk::MemoryRequirements, image: bool, index: u32, flags: vk::MemoryPropertyFlags) -> Result<Piece> {
        let kind = (index, image);
        let blocks = self.blocks.entry(kind).or_default();
        for (n, block) in blocks.iter_mut().enumerate() {
            let Some(block) = block else { continue };
            let spot = block.free.iter().find_map(|(at, len)| {
                let start = at.next_multiple_of(need.alignment);
                (start + need.size <= at + len).then_some((*at, *len, start))
            });
            if let Some((at, len, start)) = spot {
                block.free.remove(&at);
                if start > at {
                    block.free.insert(at, start - at);
                }
                if start + need.size < at + len {
                    block.free.insert(start + need.size, at + len - start - need.size);
                }
                self.in_use += need.size;
                // SAFETY: de plek ligt binnen het blok.
                let host = if block.host.is_null() { block.host } else { unsafe { block.host.add(start as usize) } };
                return Ok(Piece { memory: block.memory, offset: start, size: need.size, kind, block: n, host });
            }
        }
        let size = if need.size > BLOCK / 2 { need.size } else { BLOCK };
        // SAFETY: gewone toewijzing; het blok blijft bestaan tot alles eruit weg is.
        let (memory, host) = unsafe {
            let memory = self.device.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(size).memory_type_index(index), None)?;
            let host = if flags.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) { self.device.map_memory(memory, 0, size, vk::MemoryMapFlags::empty())?.cast() } else { std::ptr::null_mut() };
            (memory, host)
        };
        let block = Block { memory, size, free: if size > need.size { BTreeMap::from([(need.size, size - need.size)]) } else { BTreeMap::new() }, host };
        let n = blocks.iter().position(Option::is_none).unwrap_or_else(|| {
            blocks.push(None);
            blocks.len() - 1
        });
        blocks[n] = Some(block);
        self.in_use += need.size;
        Ok(Piece { memory, offset: 0, size: need.size, kind, block: n, host })
    }

    fn release(&mut self, piece: Piece) {
        self.in_use -= piece.size;
        let Some(slot) = self.blocks.get_mut(&piece.kind).and_then(|b| b.get_mut(piece.block)) else { return };
        let Some(block) = slot else { return };
        let (mut at, mut len) = (piece.offset, piece.size);
        if let Some((before, size)) = block.free.range(..at).next_back().map(|(a, b)| (*a, *b)) {
            if before + size == at {
                block.free.remove(&before);
                (at, len) = (before, len + size);
            }
        }
        if let Some(size) = block.free.remove(&(at + len)) {
            len += size;
        }
        block.free.insert(at, len);
        if len == block.size {
            // SAFETY: niets in dit blok is nog in gebruik.
            unsafe { self.device.free_memory(block.memory, None) };
            *slot = None;
        }
    }

    /// Of de videokaart rechtstreeks in beelden van dit formaat kan schrijven.
    pub fn can_store(&self, format: vk::Format) -> bool {
        // SAFETY: alleen een vraag aan de gekozen videokaart.
        let p = unsafe { self.instance.get_physical_device_format_properties(self.physical, format) };
        self.can.surfaces && p.optimal_tiling_features.contains(vk::FormatFeatureFlags::STORAGE_IMAGE)
    }

    /// Buffer die de processor vult; `read` kiest geheugen dat ook snel terug te lezen is.
    pub fn buffer(&mut self, size: u64, read: bool) -> Result<Buffer> {
        use vk::{BufferUsageFlags as U, MemoryPropertyFlags as M};
        let usage = U::TRANSFER_SRC | U::TRANSFER_DST | U::UNIFORM_BUFFER | U::STORAGE_BUFFER | U::VERTEX_BUFFER | U::INDEX_BUFFER;
        let shared = M::HOST_VISIBLE | M::HOST_COHERENT;
        let wanted: &[M] = if read { &[shared | M::HOST_CACHED, shared] } else { &[shared | M::DEVICE_LOCAL, shared] };
        // SAFETY: de buffer wordt meteen aan geheugen gekoppeld dat groot genoeg is.
        unsafe {
            let vk = self.device.create_buffer(&vk::BufferCreateInfo::default().size(size).usage(usage), None)?;
            let piece = self.allocate(self.device.get_buffer_memory_requirements(vk), false, wanted)?;
            self.device.bind_buffer_memory(vk, piece.memory, piece.offset)?;
            Ok(Buffer { vk, piece })
        }
    }

    pub fn image(&mut self, info: &vk::ImageCreateInfo) -> Result<(vk::Image, Piece)> {
        // SAFETY: als hierboven.
        unsafe {
            let vk = self.device.create_image(info, None)?;
            let piece = match self.allocate(self.device.get_image_memory_requirements(vk), true, &[vk::MemoryPropertyFlags::DEVICE_LOCAL, vk::MemoryPropertyFlags::empty()]) {
                Ok(piece) => piece,
                Err(e) => {
                    self.device.destroy_image(vk, None);
                    return Err(e);
                }
            };
            self.device.bind_image_memory(vk, piece.memory, piece.offset)?;
            Ok((vk, piece))
        }
    }

    /// Ruimt iets op zodra de videokaart er klaar mee is.
    pub fn discard(&mut self, garbage: Garbage) {
        self.batches[self.now].garbage.push(garbage);
    }

    fn destroy(&mut self, garbage: Garbage) {
        // SAFETY: wordt alleen aangeroepen als de beurt die het gebruikte klaar is.
        unsafe {
            match garbage {
                Garbage::Image(image, piece, views) => {
                    for view in views {
                        self.device.destroy_image_view(view, None);
                    }
                    self.device.destroy_image(image, None);
                    self.release(piece);
                }
                Garbage::Pipeline(pipeline) => self.device.destroy_pipeline(pipeline, None),
                Garbage::Buffer(buffer) => {
                    self.device.destroy_buffer(buffer.vk, None);
                    self.release(buffer.piece);
                }
            }
        }
    }

    /// Ruimte voor gegevens die alleen deze beurt nodig zijn.
    pub fn ring(&mut self, len: u64, align: u64) -> Result<(vk::Buffer, u64, &mut [u8])> {
        let batch = &mut self.batches[self.now];
        let mut at = batch.used.next_multiple_of(align);
        while batch.chunks.get(batch.chunk).is_none_or(|c| at + len > c.1) {
            if batch.chunk < batch.chunks.len() {
                batch.chunk += 1;
                at = 0;
                continue;
            }
            let size = len.max(CHUNK);
            let buffer = self.buffer(size, false)?;
            self.batches[self.now].chunks.push((buffer, size));
            return self.ring_at(0, len);
        }
        self.ring_at(at, len)
    }
    fn ring_at(&mut self, at: u64, len: u64) -> Result<(vk::Buffer, u64, &mut [u8])> {
        let batch = &mut self.batches[self.now];
        batch.used = at + len;
        let buffer = batch.chunks[batch.chunk].0;
        // SAFETY: dit stuk van de buffer is deze beurt nog aan niemand gegeven.
        Ok((buffer.vk, at, unsafe { std::slice::from_raw_parts_mut(buffer.piece.host.add(at as usize), len as usize) }))
    }

    /// Hoeveel er deze beurt al klaargezet is.
    pub fn ring_used(&self) -> u64 {
        let batch = &self.batches[self.now];
        batch.chunk as u64 * CHUNK + batch.used
    }

    // ---- Opdrachten ----

    fn start(&mut self) -> Result<()> {
        if self.batches[self.now].started {
            return Ok(());
        }
        self.wait(self.batches[self.now].serial)?;
        for garbage in std::mem::take(&mut self.batches[self.now].garbage) {
            self.destroy(garbage);
        }
        let batch = &mut self.batches[self.now];
        (batch.started, batch.uploads, batch.chunk, batch.used, batch.set) = (true, false, 0, 0, 0);
        // SAFETY: de vorige keer dat deze opdrachten gebruikt werden is klaar.
        unsafe {
            self.device.reset_command_pool(batch.pool, vk::CommandPoolResetFlags::empty())?;
            for pool in &batch.sets {
                self.device.reset_descriptor_pool(*pool, vk::DescriptorPoolResetFlags::empty())?;
            }
            let info = vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            self.device.begin_command_buffer(batch.upload, &info)?;
            self.device.begin_command_buffer(batch.main, &info)?;
        }
        Ok(())
    }

    pub fn main(&mut self) -> Result<vk::CommandBuffer> {
        self.start()?;
        Ok(self.batches[self.now].main)
    }

    /// Opdrachten die vóór alle tekenopdrachten van deze beurt gaan.
    pub fn upload(&mut self) -> Result<vk::CommandBuffer> {
        self.start()?;
        self.batches[self.now].uploads = true;
        Ok(self.batches[self.now].upload)
    }

    /// Sluit de tekenronde af; kopiëren en wachten mag alleen daarbuiten.
    pub fn pause(&mut self) {
        if std::mem::take(&mut self.drawing) {
            // SAFETY: de ronde is in deze opdrachtlijst begonnen.
            unsafe { self.device.cmd_end_rendering(self.batches[self.now].main) };
        }
    }

    /// Nummer van de lopende beurt.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Alles ervoor moet klaar en zichtbaar zijn voor alles erna.
    pub fn barrier(&self, cmd: vk::CommandBuffer) {
        let all = vk::MemoryBarrier::default().src_access_mask(vk::AccessFlags::MEMORY_WRITE).dst_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE);
        let stages = vk::PipelineStageFlags::ALL_COMMANDS;
        // SAFETY: `cmd` wordt opgenomen en zit niet in een tekenronde.
        unsafe { self.device.cmd_pipeline_barrier(cmd, stages, stages, vk::DependencyFlags::empty(), &[all], &[], &[]) };
    }

    /// Stuurt de lopende beurt weg en geeft zijn nummer.
    pub fn submit(&mut self) -> Result<u64> {
        self.start()?;
        self.pause();
        let batch = &self.batches[self.now];
        if batch.uploads {
            self.barrier(batch.upload);
        }
        // Wat hierna komt, ook in een volgende beurt, ziet het resultaat.
        self.barrier(batch.main);
        let (serial, signal) = (self.serial, [self.timeline]);
        let values = [serial];
        // SAFETY: beide opdrachtlijsten zijn compleet en worden pas na `serial` hergebruikt.
        unsafe {
            self.device.end_command_buffer(batch.upload)?;
            self.device.end_command_buffer(batch.main)?;
            let lists = [batch.upload, batch.main];
            let mut timeline = vk::TimelineSemaphoreSubmitInfo::default().signal_semaphore_values(&values);
            let info = vk::SubmitInfo::default().command_buffers(if batch.uploads { &lists } else { &lists[1..] }).signal_semaphores(&signal).push_next(&mut timeline);
            self.device.queue_submit(self.queue, &[info], vk::Fence::null())?;
        }
        let batch = &mut self.batches[self.now];
        (batch.serial, batch.started) = (serial, false);
        self.serial += 1;
        self.now = (self.now + 1) % BATCHES;
        // De volgende beurt moet vrij zijn voordat er iets in klaargezet wordt.
        self.start()?;
        Ok(serial)
    }

    /// Of deze beurt al klaar is.
    pub fn passed(&self, serial: u64) -> bool {
        // SAFETY: de teller hoort bij dit apparaat.
        unsafe { self.device.get_semaphore_counter_value(self.timeline) }.is_ok_and(|now| now >= serial)
    }

    pub fn wait(&self, serial: u64) -> Result<()> {
        if serial == 0 {
            return Ok(());
        }
        let (semaphores, values) = ([self.timeline], [serial]);
        let began = std::time::Instant::now();
        // SAFETY: de teller hoort bij dit apparaat.
        let result = unsafe { self.device.wait_semaphores(&vk::SemaphoreWaitInfo::default().semaphores(&semaphores).values(&values), 5_000_000_000) };
        self.waited.set(self.waited.get() + began.elapsed());
        result
    }

    pub fn descriptor_set(&mut self, layout: vk::DescriptorSetLayout) -> Result<vk::DescriptorSet> {
        self.start()?;
        loop {
            let batch = &mut self.batches[self.now];
            if batch.set == batch.sets.len() {
                let size = |ty| vk::DescriptorPoolSize { ty, descriptor_count: 4096 };
                let sizes = [size(vk::DescriptorType::UNIFORM_BUFFER), size(vk::DescriptorType::STORAGE_BUFFER), size(vk::DescriptorType::COMBINED_IMAGE_SAMPLER), size(vk::DescriptorType::STORAGE_IMAGE)];
                // SAFETY: gewone aanmaak.
                batch.sets.push(unsafe { self.device.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1024).pool_sizes(&sizes), None)? });
            }
            let layouts = [layout];
            let info = vk::DescriptorSetAllocateInfo::default().descriptor_pool(batch.sets[batch.set]).set_layouts(&layouts);
            // SAFETY: de verzameling wordt pas bij de volgende beurt geleegd.
            match unsafe { self.device.allocate_descriptor_sets(&info) } {
                Ok(sets) => return Ok(sets[0]),
                Err(vk::Result::ERROR_OUT_OF_POOL_MEMORY | vk::Result::ERROR_FRAGMENTED_POOL) => batch.set += 1,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Vulkan {
    fn drop(&mut self) {
        // SAFETY: eerst wachten tot de videokaart niets meer doet, dan alles weg.
        unsafe {
            let _ = self.device.device_wait_idle();
            for n in 0..BATCHES {
                for garbage in std::mem::take(&mut self.batches[n].garbage) {
                    self.destroy(garbage);
                }
                for (buffer, _) in std::mem::take(&mut self.batches[n].chunks) {
                    self.destroy(Garbage::Buffer(buffer));
                }
                for pool in &self.batches[n].sets {
                    self.device.destroy_descriptor_pool(*pool, None);
                }
                self.device.destroy_command_pool(self.batches[n].pool, None);
            }
            self.device.destroy_pipeline_cache(self.pipelines, None);
            self.device.destroy_semaphore(self.timeline, None);
            for block in self.blocks.values().flatten().flatten() {
                self.device.free_memory(block.memory, None);
            }
            self.device.destroy_device(None);
            if let Some((utils, messenger)) = &self.messenger {
                utils.destroy_debug_utils_messenger(*messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}
