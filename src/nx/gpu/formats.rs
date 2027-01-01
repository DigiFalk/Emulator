//! Beeldformaten van de chip en hun tegenhanger in Vulkan.

use ash::vk::{self, Format as F};

/// Hoe de bytes omgezet moeten worden voor de videokaart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Plain,
    Depth16,
    Depth32,
    /// Diepte in de hoge 24 bits en stencil in de lage 8, of andersom.
    DepthHigh24,
    DepthLow24,
    /// 32 bits diepte, dan 8 bits stencil en 24 lege.
    Depth32Stencil,
}

impl Kind {
    pub fn is_depth(self) -> bool {
        self != Kind::Plain
    }
    pub fn has_stencil(self) -> bool {
        matches!(self, Kind::DepthHigh24 | Kind::DepthLow24 | Kind::Depth32Stencil)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    pub vk: F,
    pub bytes: u32,
    pub block: (u32, u32),
    /// Welk Vulkan-kanaal bij kanaal R, G, B en A van de chip hoort.
    pub order: [u8; 4],
    pub kind: Kind,
}

const RGBA: [u8; 4] = [0, 1, 2, 3];
const BGRA: [u8; 4] = [2, 1, 0, 3];
const ABGR: [u8; 4] = [3, 2, 1, 0];

fn plain(vk: F, bytes: u32) -> Format {
    Format { vk, bytes, block: (1, 1), order: RGBA, kind: Kind::Plain }
}
fn packed(vk: F, bytes: u32) -> Format {
    Format { block: (4, 4), ..plain(vk, bytes) }
}
fn depth(kind: Kind) -> Format {
    let (vk, bytes) = match kind {
        Kind::Depth16 => (F::D16_UNORM, 2),
        Kind::Depth32 => (F::D32_SFLOAT, 4),
        Kind::Depth32Stencil => (F::D32_SFLOAT_S8_UINT, 8),
        _ => (F::D32_SFLOAT_S8_UINT, 4),
    };
    Format { kind, ..plain(vk, bytes) }
}

/// Soorten getallen: 1 snorm, 2 unorm, 3 sint, 4 uint, 7 kommagetal.
pub fn texture(image: u32, component: u32, srgb: bool) -> Option<Format> {
    let by = |list: [F; 5], bytes| {
        let f = match component {
            1 | 5 => list[0],
            2 | 6 => list[1],
            3 => list[2],
            4 => list[3],
            7 => list[4],
            _ => F::UNDEFINED,
        };
        (f != F::UNDEFINED).then(|| plain(f, bytes))
    };
    const NO: F = F::UNDEFINED;
    let color = |linear, gamma| if srgb { gamma } else { linear };
    Some(match image {
        0x01 => by([NO, NO, F::R32G32B32A32_SINT, F::R32G32B32A32_UINT, F::R32G32B32A32_SFLOAT], 16)?,
        0x02 => by([NO, NO, F::R32G32B32_SINT, F::R32G32B32_UINT, F::R32G32B32_SFLOAT], 12)?,
        0x03 => by([F::R16G16B16A16_SNORM, F::R16G16B16A16_UNORM, F::R16G16B16A16_SINT, F::R16G16B16A16_UINT, F::R16G16B16A16_SFLOAT], 8)?,
        0x04 => by([NO, NO, F::R32G32_SINT, F::R32G32_UINT, F::R32G32_SFLOAT], 8)?,
        0x06 => packed(color(F::ETC2_R8G8B8_UNORM_BLOCK, F::ETC2_R8G8B8_SRGB_BLOCK), 8),
        0x0A => packed(color(F::ETC2_R8G8B8A1_UNORM_BLOCK, F::ETC2_R8G8B8A1_SRGB_BLOCK), 8),
        0x0B => packed(color(F::ETC2_R8G8B8A8_UNORM_BLOCK, F::ETC2_R8G8B8A8_SRGB_BLOCK), 16),
        0x08 if srgb => plain(F::R8G8B8A8_SRGB, 4),
        0x08 => by([F::R8G8B8A8_SNORM, F::R8G8B8A8_UNORM, F::R8G8B8A8_SINT, F::R8G8B8A8_UINT, NO], 4)?,
        0x09 if component == 4 => plain(F::A2B10G10R10_UINT_PACK32, 4),
        0x09 => plain(F::A2B10G10R10_UNORM_PACK32, 4),
        0x0C => by([F::R16G16_SNORM, F::R16G16_UNORM, F::R16G16_SINT, F::R16G16_UINT, F::R16G16_SFLOAT], 4)?,
        0x0F => by([NO, NO, F::R32_SINT, F::R32_UINT, F::R32_SFLOAT], 4)?,
        0x10 => packed(F::BC6H_SFLOAT_BLOCK, 16),
        0x11 => packed(F::BC6H_UFLOAT_BLOCK, 16),
        0x12 => Format { order: ABGR, ..plain(F::R4G4B4A4_UNORM_PACK16, 2) },
        0x13 => Format { order: ABGR, ..plain(F::R5G5B5A1_UNORM_PACK16, 2) },
        0x14 => Format { order: BGRA, ..plain(F::A1R5G5B5_UNORM_PACK16, 2) },
        0x15 => Format { order: BGRA, ..plain(F::R5G6B5_UNORM_PACK16, 2) },
        0x17 => packed(color(F::BC7_UNORM_BLOCK, F::BC7_SRGB_BLOCK), 16),
        0x18 => by([F::R8G8_SNORM, F::R8G8_UNORM, F::R8G8_SINT, F::R8G8_UINT, NO], 2)?,
        0x19 => packed(if component == 1 { F::EAC_R11_SNORM_BLOCK } else { F::EAC_R11_UNORM_BLOCK }, 8),
        0x1A => packed(if component == 1 { F::EAC_R11G11_SNORM_BLOCK } else { F::EAC_R11G11_UNORM_BLOCK }, 16),
        0x1B => by([F::R16_SNORM, F::R16_UNORM, F::R16_SINT, F::R16_UINT, F::R16_SFLOAT], 2)?,
        0x1D => by([F::R8_SNORM, F::R8_UNORM, F::R8_SINT, F::R8_UINT, NO], 1)?,
        0x20 => plain(F::E5B9G9R9_UFLOAT_PACK32, 4),
        0x21 => plain(F::B10G11R11_UFLOAT_PACK32, 4),
        0x24 => packed(color(F::BC1_RGBA_UNORM_BLOCK, F::BC1_RGBA_SRGB_BLOCK), 8),
        0x25 => packed(color(F::BC2_UNORM_BLOCK, F::BC2_SRGB_BLOCK), 16),
        0x26 => packed(color(F::BC3_UNORM_BLOCK, F::BC3_SRGB_BLOCK), 16),
        0x27 => packed(if component == 1 { F::BC4_SNORM_BLOCK } else { F::BC4_UNORM_BLOCK }, 8),
        0x28 => packed(if component == 1 { F::BC5_SNORM_BLOCK } else { F::BC5_UNORM_BLOCK }, 16),
        0x29 => depth(Kind::DepthHigh24),
        0x2A | 0x2B => depth(Kind::DepthLow24),
        0x2F => depth(Kind::Depth32),
        0x30 => depth(Kind::Depth32Stencil),
        0x3A => depth(Kind::Depth16),
        0x40..=0x57 => {
            let (block, vk, gamma) = match image {
                0x40 => ((4, 4), F::ASTC_4X4_UNORM_BLOCK, F::ASTC_4X4_SRGB_BLOCK),
                0x50 => ((5, 4), F::ASTC_5X4_UNORM_BLOCK, F::ASTC_5X4_SRGB_BLOCK),
                0x41 => ((5, 5), F::ASTC_5X5_UNORM_BLOCK, F::ASTC_5X5_SRGB_BLOCK),
                0x51 => ((6, 5), F::ASTC_6X5_UNORM_BLOCK, F::ASTC_6X5_SRGB_BLOCK),
                0x42 => ((6, 6), F::ASTC_6X6_UNORM_BLOCK, F::ASTC_6X6_SRGB_BLOCK),
                0x55 => ((8, 5), F::ASTC_8X5_UNORM_BLOCK, F::ASTC_8X5_SRGB_BLOCK),
                0x52 => ((8, 6), F::ASTC_8X6_UNORM_BLOCK, F::ASTC_8X6_SRGB_BLOCK),
                0x44 => ((8, 8), F::ASTC_8X8_UNORM_BLOCK, F::ASTC_8X8_SRGB_BLOCK),
                0x56 => ((10, 5), F::ASTC_10X5_UNORM_BLOCK, F::ASTC_10X5_SRGB_BLOCK),
                0x57 => ((10, 6), F::ASTC_10X6_UNORM_BLOCK, F::ASTC_10X6_SRGB_BLOCK),
                0x53 => ((10, 8), F::ASTC_10X8_UNORM_BLOCK, F::ASTC_10X8_SRGB_BLOCK),
                0x45 => ((10, 10), F::ASTC_10X10_UNORM_BLOCK, F::ASTC_10X10_SRGB_BLOCK),
                0x54 => ((12, 10), F::ASTC_12X10_UNORM_BLOCK, F::ASTC_12X10_SRGB_BLOCK),
                0x46 => ((12, 12), F::ASTC_12X12_UNORM_BLOCK, F::ASTC_12X12_SRGB_BLOCK),
                _ => return None,
            };
            Format { block, ..packed(color(vk, gamma), 16) }
        }
        _ => return None,
    })
}

/// Formaten om in te tekenen.
pub fn target(surface: u32) -> Option<Format> {
    Some(match surface {
        0xC0 | 0xC3 => plain(F::R32G32B32A32_SFLOAT, 16),
        0xC1 | 0xC4 => plain(F::R32G32B32A32_SINT, 16),
        0xC2 | 0xC5 => plain(F::R32G32B32A32_UINT, 16),
        0xC6 => plain(F::R16G16B16A16_UNORM, 8),
        0xC7 => plain(F::R16G16B16A16_SNORM, 8),
        0xC8 => plain(F::R16G16B16A16_SINT, 8),
        0xC9 => plain(F::R16G16B16A16_UINT, 8),
        0xCA | 0xCE => plain(F::R16G16B16A16_SFLOAT, 8),
        0xCB => plain(F::R32G32_SFLOAT, 8),
        0xCC => plain(F::R32G32_SINT, 8),
        0xCD => plain(F::R32G32_UINT, 8),
        0xCF | 0xE6 | 0xFD | 0xFE => plain(F::B8G8R8A8_UNORM, 4),
        0xD0 | 0xE7 => plain(F::B8G8R8A8_SRGB, 4),
        0xD1 => plain(F::A2B10G10R10_UNORM_PACK32, 4),
        0xD2 => plain(F::A2B10G10R10_UINT_PACK32, 4),
        0xD5 | 0xF9 => plain(F::R8G8B8A8_UNORM, 4),
        0xD6 | 0xFA => plain(F::R8G8B8A8_SRGB, 4),
        0xD7 => plain(F::R8G8B8A8_SNORM, 4),
        0xD8 => plain(F::R8G8B8A8_SINT, 4),
        0xD9 => plain(F::R8G8B8A8_UINT, 4),
        0xDA => plain(F::R16G16_UNORM, 4),
        0xDB => plain(F::R16G16_SNORM, 4),
        0xDC => plain(F::R16G16_SINT, 4),
        0xDD => plain(F::R16G16_UINT, 4),
        0xDE => plain(F::R16G16_SFLOAT, 4),
        0xDF => plain(F::A2R10G10B10_UNORM_PACK32, 4),
        0xE0 => plain(F::B10G11R11_UFLOAT_PACK32, 4),
        0xE3 => plain(F::R32_SINT, 4),
        0xE4 => plain(F::R32_UINT, 4),
        0xE5 => plain(F::R32_SFLOAT, 4),
        0xE8 => plain(F::R5G6B5_UNORM_PACK16, 2),
        0xE9 | 0xF8 | 0xFB | 0xFC => plain(F::A1R5G5B5_UNORM_PACK16, 2),
        0xEA => plain(F::R8G8_UNORM, 2),
        0xEB => plain(F::R8G8_SNORM, 2),
        0xEC => plain(F::R8G8_SINT, 2),
        0xED => plain(F::R8G8_UINT, 2),
        0xEE => plain(F::R16_UNORM, 2),
        0xEF => plain(F::R16_SNORM, 2),
        0xF0 => plain(F::R16_SINT, 2),
        0xF1 => plain(F::R16_UINT, 2),
        0xF2 => plain(F::R16_SFLOAT, 2),
        0xF3 | 0xF7 => plain(F::R8_UNORM, 1),
        0xF4 => plain(F::R8_SNORM, 1),
        0xF5 => plain(F::R8_SINT, 1),
        0xF6 => plain(F::R8_UINT, 1),
        _ => return None,
    })
}

pub fn depth_target(surface: u32) -> Option<Format> {
    Some(depth(match surface {
        0x0A => Kind::Depth32,
        0x13 => Kind::Depth16,
        0x14 => Kind::DepthHigh24,
        0x15 | 0x16 | 0x18 => Kind::DepthLow24,
        0x19 => Kind::Depth32Stencil,
        _ => return None,
    }))
}

/// Wat de shader voor getallen uit een beeld of een hoekpunt krijgt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Number {
    #[default]
    Float,
    Int,
    Uint,
    /// Hele getallen die als kommagetal worden doorgegeven.
    IntToFloat,
    UintToFloat,
}

pub fn number(f: F) -> Number {
    match f {
        F::R32G32B32A32_SINT | F::R32G32B32_SINT | F::R32G32_SINT | F::R32_SINT | F::R16G16B16A16_SINT | F::R16G16_SINT | F::R16_SINT | F::R8G8B8A8_SINT | F::R8G8_SINT | F::R8_SINT => Number::Int,
        F::R32G32B32A32_UINT | F::R32G32B32_UINT | F::R32G32_UINT | F::R32_UINT | F::R16G16B16A16_UINT | F::R16G16_UINT | F::R16_UINT | F::R8G8B8A8_UINT | F::R8G8_UINT | F::R8_UINT
        | F::A2B10G10R10_UINT_PACK32 => Number::Uint,
        _ => Number::Float,
    }
}

/// Eén gegeven van een hoekpunt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Vertex {
    pub vk: F,
    pub number: Number,
    /// Vierde kanaal dat niet in het geheugen staat maar in Vulkan wel gelezen wordt.
    pub three: bool,
}

/// `size` en `kind` zoals in de registers; `bgra` wisselt rood en blauw.
pub fn vertex(size: u32, kind: u32, bgra: bool) -> Option<Vertex> {
    // Volgorde: snorm, unorm, sint, uint, kommagetal
    let (list, three) = match size {
        0x01 => ([F::UNDEFINED, F::UNDEFINED, F::R32G32B32A32_SINT, F::R32G32B32A32_UINT, F::R32G32B32A32_SFLOAT], false),
        0x02 => ([F::UNDEFINED, F::UNDEFINED, F::R32G32B32_SINT, F::R32G32B32_UINT, F::R32G32B32_SFLOAT], false),
        0x03 | 0x05 => ([F::R16G16B16A16_SNORM, F::R16G16B16A16_UNORM, F::R16G16B16A16_SINT, F::R16G16B16A16_UINT, F::R16G16B16A16_SFLOAT], size == 0x05),
        0x04 => ([F::UNDEFINED, F::UNDEFINED, F::R32G32_SINT, F::R32G32_UINT, F::R32G32_SFLOAT], false),
        0x0A | 0x13 if bgra => ([F::B8G8R8A8_SNORM, F::B8G8R8A8_UNORM, F::B8G8R8A8_SINT, F::B8G8R8A8_UINT, F::UNDEFINED], size == 0x13),
        0x0A | 0x13 => ([F::R8G8B8A8_SNORM, F::R8G8B8A8_UNORM, F::R8G8B8A8_SINT, F::R8G8B8A8_UINT, F::UNDEFINED], size == 0x13),
        0x0F => ([F::R16G16_SNORM, F::R16G16_UNORM, F::R16G16_SINT, F::R16G16_UINT, F::R16G16_SFLOAT], false),
        0x12 => ([F::UNDEFINED, F::UNDEFINED, F::R32_SINT, F::R32_UINT, F::R32_SFLOAT], false),
        0x18 => ([F::R8G8_SNORM, F::R8G8_UNORM, F::R8G8_SINT, F::R8G8_UINT, F::UNDEFINED], false),
        0x1B => ([F::R16_SNORM, F::R16_UNORM, F::R16_SINT, F::R16_UINT, F::R16_SFLOAT], false),
        0x1D => ([F::R8_SNORM, F::R8_UNORM, F::R8_SINT, F::R8_UINT, F::UNDEFINED], false),
        0x30 if bgra => ([F::A2R10G10B10_SNORM_PACK32, F::A2R10G10B10_UNORM_PACK32, F::A2R10G10B10_SINT_PACK32, F::A2R10G10B10_UINT_PACK32, F::UNDEFINED], false),
        0x30 => ([F::A2B10G10R10_SNORM_PACK32, F::A2B10G10R10_UNORM_PACK32, F::A2B10G10R10_SINT_PACK32, F::A2B10G10R10_UINT_PACK32, F::UNDEFINED], false),
        0x31 => ([F::UNDEFINED, F::UNDEFINED, F::UNDEFINED, F::UNDEFINED, F::B10G11R11_UFLOAT_PACK32], false),
        _ => return None,
    };
    let (vk, number) = match kind {
        1 => (list[0], Number::Float),
        2 => (list[1], Number::Float),
        3 => (list[2], Number::Int),
        4 => (list[3], Number::Uint),
        5 => (list[3], Number::UintToFloat),
        6 => (list[2], Number::IntToFloat),
        7 => (list[4], Number::Float),
        _ => return None,
    };
    (vk != F::UNDEFINED).then_some(Vertex { vk, number, three })
}

/// Kanaalkeuze uit een textuurbeschrijving: 0 nul, 2-5 RGBA, 6 en 7 één.
pub fn swizzle(pick: u32, order: [u8; 4]) -> vk::ComponentSwizzle {
    const VK: [vk::ComponentSwizzle; 4] = [vk::ComponentSwizzle::R, vk::ComponentSwizzle::G, vk::ComponentSwizzle::B, vk::ComponentSwizzle::A];
    match pick {
        2..=5 => VK[order[pick as usize - 2] as usize],
        6 | 7 => vk::ComponentSwizzle::ONE,
        _ => vk::ComponentSwizzle::ZERO,
    }
}
