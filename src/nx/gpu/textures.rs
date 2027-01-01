//! Beschrijvingen van texturen en samplers, zoals programma's die in het geheugen zetten.

use super::formats::{self, Format};
use super::shader::Dim;
use super::texture::Layout;
use super::vulkan::{Result, Vulkan};
use ash::vk;

fn bits(word: u32, at: u32, len: u32) -> u32 {
    word >> at & ((1u64 << len) - 1) as u32
}

#[derive(Clone, Debug, PartialEq)]
pub struct Texture {
    pub va: u64,
    pub layout: Layout,
    pub format: Format,
    pub swizzle: [vk::ComponentSwizzle; 4],
    /// 0: 1D, 1: 2D, 2: 3D, 3: kubus
    pub dim: u32,
    pub first_level: u32,
    pub levels: u32,
    pub first_layer: u32,
    pub stencil: bool,
}

/// Leest een beschrijving van 32 bytes.
pub fn texture(w: &[u32; 8]) -> std::result::Result<Texture, String> {
    let number = bits(w[0], 7, 3);
    let (image, srgb) = (bits(w[0], 0, 7), w[4] >> 22 & 1 != 0);
    let format = formats::texture(image, number, srgb).ok_or_else(|| format!("textuurformaat {image:#x} soort {number}"))?;
    let version = bits(w[2], 21, 3);
    let (width, height, depth) = (bits(w[4], 0, 16) + 1, bits(w[5], 0, 16) + 1, bits(w[5], 16, 14) + 1);
    let kind = bits(w[4], 23, 4);
    if bits(w[7], 8, 4) != 0 {
        return Err("textuur met meerdere monsters".into());
    }
    let (dim, layers) = match kind {
        0 => (0, 1),
        1 | 7 => (1, 1),
        2 => (2, 1),
        3 => (3, 6),
        4 => (0, depth),
        5 => (1, depth),
        8 => (3, depth * 6),
        _ => return Err("textuur die een gewone buffer is".into()),
    };
    let pitch = if version == 2 { bits(w[3], 0, 16) << 5 } else { 0 };
    if !matches!(version, 2 | 3) {
        return Err(format!("textuurindeling {version}"));
    }
    let high = bits(w[3], 3, 3).min(5);
    let first_layer = bits(w[4], 16, 3) | bits(w[2], 16, 5) << 3 | bits(w[2], 29, 3) << 8;
    let most = 32 - width.max(height).max(if dim == 2 { depth } else { 1 }).leading_zeros();
    let levels = if pitch > 0 || kind == 7 { 1 } else { (bits(w[3], 28, 4) + 1).min(most) };
    let (low, top) = (bits(w[7], 0, 4).min(levels - 1), bits(w[7], 4, 4).min(levels - 1));
    let stencil = format.kind.has_stencil() && number == 4;
    let swizzle = std::array::from_fn(|i| {
        let pick = bits(w[0], 19 + i as u32 * 3, 3);
        if format.kind.is_depth() {
            // Diepte staat bij Vulkan in rood, welk kanaal het programma ook kiest.
            return match pick {
                0 => vk::ComponentSwizzle::ZERO,
                6 | 7 => vk::ComponentSwizzle::ONE,
                _ => vk::ComponentSwizzle::R,
            };
        }
        formats::swizzle(pick, format.order)
    });
    Ok(Texture {
        va: u64::from(w[1]) | u64::from(w[2] & 0xFF) << 32,
        layout: Layout {
            width,
            height: if dim == 0 { 1 } else { height },
            depth: if dim == 2 { depth } else { 1 },
            layers: first_layer + layers,
            levels,
            bytes: format.bytes,
            block: format.block,
            high,
            deep: bits(w[3], 6, 3).min(5),
            pitch,
            stride: 0,
        },
        format,
        swizzle,
        dim,
        first_level: low,
        levels: top.max(low) - low + 1,
        first_layer,
        stencil,
    })
}

/// Hoe een shader dit beeld wil zien. `None` als het beeld daar niet bij past.
pub fn view_kind(texture: &Texture, dim: Dim, array: bool) -> Option<(vk::ImageViewType, u32)> {
    let layers = texture.layout.layers - texture.first_layer;
    Some(match (dim, array) {
        (Dim::D3, _) if texture.dim == 2 => (vk::ImageViewType::TYPE_3D, 1),
        (Dim::D1 | Dim::D2, false) if texture.dim != 2 => (vk::ImageViewType::TYPE_2D, 1),
        (Dim::D1 | Dim::D2, true) if texture.dim != 2 => (vk::ImageViewType::TYPE_2D_ARRAY, layers),
        (Dim::Cube, false) if texture.dim == 3 => (vk::ImageViewType::CUBE, 6),
        (Dim::Cube, true) if texture.dim == 3 => (vk::ImageViewType::CUBE_ARRAY, layers / 6 * 6),
        _ => return None,
    })
}

/// Waarden 1-8 van de chip, of die van OpenGL vanaf 0x200.
pub fn compare(v: u32) -> vk::CompareOp {
    let n = if v >= 0x200 { v & 7 } else { v.wrapping_sub(1) & 7 };
    vk::CompareOp::from_raw(n as i32)
}

/// Kommagetal met vaste komma: 13 bits met teken, 8 achter de komma.
fn bias(v: u32) -> f32 {
    ((v << 19) as i32 >> 19) as f32 / 256.0
}

pub fn sampler(vk: &Vulkan, w: &[u32; 8]) -> Result<vk::Sampler> {
    use vk::SamplerAddressMode as A;
    let wrap = |v| match v {
        0 => A::REPEAT,
        1 => A::MIRRORED_REPEAT,
        3 | 4 => A::CLAMP_TO_BORDER,
        // Eén keer spiegelen en dan de rand; dat kan Vulkan alleen met een uitbreiding.
        5..=7 => A::MIRRORED_REPEAT,
        _ => A::CLAMP_TO_EDGE,
    };
    let filter = |v| if v == 2 { vk::Filter::LINEAR } else { vk::Filter::NEAREST };
    let steps = bits(w[0], 20, 3);
    let anisotropy = [1.0, 2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 16.0f32][steps as usize].min(vk.can.anisotropy);
    let mip = bits(w[1], 6, 2);
    let (least, most) = (bits(w[2], 0, 12) as f32 / 256.0, bits(w[2], 12, 12) as f32 / 256.0);
    let colors = [w[4], w[5], w[6], w[7]].map(f32::from_bits);
    let modes = [bits(w[0], 0, 3), bits(w[0], 3, 3), bits(w[0], 6, 3)];
    let fixed = match colors {
        [_, _, _, 0.0] => vk::BorderColor::FLOAT_TRANSPARENT_BLACK,
        [r, g, b, _] if r + g + b >= 1.5 => vk::BorderColor::FLOAT_OPAQUE_WHITE,
        _ => vk::BorderColor::FLOAT_OPAQUE_BLACK,
    };
    let exact = matches!(colors, [0.0, 0.0, 0.0, 0.0 | 1.0] | [1.0, 1.0, 1.0, 1.0]);
    let own = vk.can.border_color && !exact && modes.iter().any(|m| matches!(m, 3 | 4));
    let mut custom = vk::SamplerCustomBorderColorCreateInfoEXT::default().custom_border_color(vk::ClearColorValue { float32: colors });
    let mut info = vk::SamplerCreateInfo::default()
        .address_mode_u(wrap(modes[0]))
        .address_mode_v(wrap(modes[1]))
        .address_mode_w(wrap(modes[2]))
        .mag_filter(filter(bits(w[1], 0, 2)))
        .min_filter(filter(bits(w[1], 4, 2)))
        .mipmap_mode(if mip == 3 { vk::SamplerMipmapMode::LINEAR } else { vk::SamplerMipmapMode::NEAREST })
        .mip_lod_bias(bias(bits(w[1], 12, 13)).clamp(-15.0, 15.0))
        .anisotropy_enable(anisotropy > 1.0)
        .max_anisotropy(anisotropy)
        .compare_enable(w[0] >> 9 & 1 != 0)
        .compare_op(compare(bits(w[0], 10, 3) + 1))
        .min_lod(least)
        // Zonder kleinere versies telt alleen de grootste, maar vergroten en verkleinen blijven verschillen.
        .max_lod(if mip <= 1 { 0.25 } else { most.max(least) })
        .border_color(if own { vk::BorderColor::FLOAT_CUSTOM_EXT } else { fixed });
    if mip <= 1 {
        info = info.min_lod(0.0);
    }
    if own {
        info = info.push_next(&mut custom);
    }
    // SAFETY: alle waarden liggen binnen de grenzen van het apparaat.
    unsafe { vk.device.create_sampler(&info, None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_texture_description() {
        // RGBA8 unorm, 256x128, 4 versies, blokken van 4 GOB's hoog
        let format = 0x08 | 2 << 7 | 2 << 10 | 2 << 13 | 2 << 16 | 2 << 19 | 3 << 22 | 4 << 25 | 5 << 28;
        let w = [format, 0x1234_5000, 1 | 3 << 21, 2 << 3 | 3 << 28, 255 | 1 << 23, 127 | 1 << 31, 0, 3 << 4];
        let t = texture(&w).unwrap();
        assert_eq!((t.va, t.layout.width, t.layout.height, t.layout.levels, t.layout.high), (0x1_1234_5000, 256, 128, 4, 2));
        assert_eq!((t.format.vk, t.levels, t.swizzle[2]), (vk::Format::R8G8B8A8_UNORM, 4, vk::ComponentSwizzle::B));
        assert_eq!(view_kind(&t, Dim::D2, false), Some((vk::ImageViewType::TYPE_2D, 1)));
        assert_eq!(view_kind(&t, Dim::Cube, false), None);
    }

    #[test]
    fn comparison_comes_in_two_notations() {
        assert_eq!(compare(2), vk::CompareOp::LESS);
        assert_eq!(compare(0x203), vk::CompareOp::LESS_OR_EQUAL);
        assert_eq!(compare(8), vk::CompareOp::ALWAYS);
    }
}
