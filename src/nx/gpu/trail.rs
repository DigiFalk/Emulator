//! Legt de tussenbeelden van één beeld vast, om te zien waar een fout in de kleuren begint.
//!
//! Alleen met `HRG_BEELDEN=map`: zodra daar een bestand `nu` staat, komt van het volgende beeld elk
//! tekendoel als plaatje in een submap, met een lijst van wat er gelezen werd.

use super::vulkan::{Buffer, Garbage, Result, Vulkan};
use ash::vk;
use std::fmt::Write;
use std::path::PathBuf;

struct Shot {
    name: String,
    format: vk::Format,
    extent: (u32, u32),
    buffer: Buffer,
    size: usize,
}

#[derive(Default)]
pub struct Trail {
    dir: Option<PathBuf>,
    /// Bezig met vastleggen.
    pub on: bool,
    round: u32,
    passes: u32,
    shots: Vec<Shot>,
    text: String,
    last: String,
}

impl Trail {
    pub fn new() -> Self {
        Self { dir: std::env::var_os("HRG_BEELDEN").map(PathBuf::from), ..Self::default() }
    }

    /// Een regel in de lijst; dezelfde regel achter elkaar telt één keer.
    pub fn note(&mut self, line: impl FnOnce() -> String) {
        if self.on {
            let line = line();
            if line != self.last {
                let _ = writeln!(self.text, "  {line}");
                self.last = line;
            }
        }
    }

    /// Neemt over wat er sinds de vorige keer met de beelden gebeurde.
    pub fn images(&mut self, images: &mut super::images::Images) {
        for line in images.log.iter_mut().flat_map(std::mem::take) {
            let _ = writeln!(self.text, "    {line}");
        }
    }

    pub fn pass(&mut self) {
        if self.on {
            self.passes += 1;
            let _ = writeln!(self.text, "ronde {}", self.passes);
        }
    }

    /// Kopieert een tekendoel; `cmd` zit niet in een tekenronde en alles ervoor is klaar.
    pub fn copy(&mut self, vk: &mut Vulkan, cmd: vk::CommandBuffer, image: vk::Image, cpu: u64, extent: (u32, u32), format: (vk::Format, u32)) -> Result<()> {
        if self.shots.len() >= 200 {
            return Ok(());
        }
        let size = u64::from(extent.0) * u64::from(extent.1) * u64::from(format.1);
        let buffer = vk.buffer(size, true)?;
        let region = vk::BufferImageCopy::default()
            .image_subresource(vk::ImageSubresourceLayers { aspect_mask: vk::ImageAspectFlags::COLOR, mip_level: 0, base_array_layer: 0, layer_count: 1 })
            .image_extent(vk::Extent3D { width: extent.0, height: extent.1, depth: 1 });
        // SAFETY: de buffer past precies om het beeld, en blijft bestaan tot `finish`.
        unsafe { vk.device.cmd_copy_image_to_buffer(cmd, image, vk::ImageLayout::GENERAL, buffer.vk, &[region]) };
        let name = format!("{:03}-{}-{cpu:x}", self.passes, self.shots.len());
        self.shots.push(Shot { name, format: format.0, extent, buffer, size: size as usize });
        Ok(())
    }

    /// Het beeld is af en de videokaart is klaar: schrijf alles weg. Kijkt ook of er een volgende gewenst is.
    pub fn finish(&mut self, vk: &mut Vulkan) {
        let Some(dir) = &self.dir else { return };
        if std::mem::take(&mut self.on) {
            let to = dir.join(format!("beeld{}", self.round));
            let _ = std::fs::create_dir_all(&to);
            for shot in self.shots.drain(..) {
                let (w, h) = shot.extent;
                // SAFETY: de videokaart is klaar met schrijven en de buffer is zo groot als het beeld.
                let raw = unsafe { std::slice::from_raw_parts(shot.buffer.piece.host, shot.size) };
                let (pixels, facts) = picture(shot.format, raw, w as usize * h as usize);
                let _ = writeln!(self.text, "{} {w}x{h} {:?}: {facts}", shot.name, shot.format);
                if raw.len() < 200_000 {
                    let _ = std::fs::write(to.join(format!("{}.bin", shot.name)), raw);
                }
                let _ = image::save_buffer(to.join(shot.name + ".png"), &pixels, w, h, image::ColorType::Rgb8);
                vk.discard(Garbage::Buffer(shot.buffer));
            }
            let _ = std::fs::write(to.join("lijst.txt"), std::mem::take(&mut self.text));
        }
        if std::fs::remove_file(dir.join("nu")).is_ok() {
            (self.on, self.passes, self.round) = (true, 0, self.round + 1);
        }
    }
}

/// Klein kommagetal met `bits` cijfers achter de komma en vijf voor de macht.
fn small(v: u32, bits: u32) -> f32 {
    let (power, rest) = ((v >> bits & 31) as i32, (v & ((1 << bits) - 1)) as f32 / (1 << bits) as f32);
    match power {
        0 => rest * 2f32.powi(-14),
        31 => if rest == 0.0 { f32::INFINITY } else { f32::NAN },
        _ => (1.0 + rest) * 2f32.powi(power - 15),
    }
}

/// Gewone kleuren, en per kanaal het laagste, gemiddelde en hoogste.
fn picture(format: vk::Format, raw: &[u8], count: usize) -> (Vec<u8>, String) {
    use vk::Format as F;
    let word = |at: usize| raw.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
    let half = |at: usize| {
        let v = raw.get(at..at + 2).map_or(0, |b| u32::from(u16::from_le_bytes(b.try_into().unwrap())));
        if v >> 15 != 0 { -small(v & 0x7FFF, 10) } else { small(v, 10) }
    };
    let byte = |at: usize| f32::from(raw.get(at).copied().unwrap_or(0)) / 255.0;
    let read = |i: usize| -> Option<[f32; 4]> {
        Some(match format {
            F::R8G8B8A8_UNORM | F::R8G8B8A8_SRGB => [0, 1, 2, 3].map(|c| byte(i * 4 + c)),
            F::B8G8R8A8_UNORM | F::B8G8R8A8_SRGB => [2, 1, 0, 3].map(|c| byte(i * 4 + c)),
            F::B10G11R11_UFLOAT_PACK32 => {
                let v = word(i * 4);
                [small(v & 0x7FF, 6), small(v >> 11 & 0x7FF, 6), small(v >> 22, 5), 1.0]
            }
            F::A2B10G10R10_UNORM_PACK32 => {
                let v = word(i * 4);
                [(v & 1023) as f32 / 1023.0, (v >> 10 & 1023) as f32 / 1023.0, (v >> 20 & 1023) as f32 / 1023.0, (v >> 30) as f32 / 3.0]
            }
            F::R16G16B16A16_SFLOAT => [0, 2, 4, 6].map(|c| half(i * 8 + c)),
            F::R16G16_SFLOAT => [half(i * 4), half(i * 4 + 2), 0.0, 1.0],
            F::R16_SFLOAT => [half(i * 2), 0.0, 0.0, 1.0],
            F::R32_SFLOAT => [f32::from_bits(word(i * 4)), 0.0, 0.0, 1.0],
            F::R8G8_UNORM => [byte(i * 2), byte(i * 2 + 1), 0.0, 1.0],
            F::R8_UNORM => [byte(i), 0.0, 0.0, 1.0],
            _ => return None,
        })
    };
    if read(0).is_none() {
        return (vec![0; count * 3], "dit formaat kan niet als plaatje".into());
    }
    let (mut low, mut high, mut sum, mut odd) = ([f32::INFINITY; 4], [f32::NEG_INFINITY; 4], [0f64; 4], 0u32);
    let mut out = Vec::with_capacity(count * 3);
    for color in (0..count).filter_map(read) {
        for (c, v) in color.into_iter().enumerate() {
            if v.is_finite() {
                (low[c], high[c], sum[c]) = (low[c].min(v), high[c].max(v), sum[c] + f64::from(v));
            } else {
                odd += 1;
            }
        }
        out.extend(color[..3].iter().map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8));
    }
    let facts = (0..4).map(|c| format!("{}: {:.3}/{:.3}/{:.3}", ["r", "g", "b", "a"][c], low[c], sum[c] / count as f64, high[c])).collect::<Vec<_>>().join(" ");
    (out, format!("{facts}, {odd} ongeldige getallen"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_colors_are_read_right() {
        assert_eq!((small(0x3C0, 6), small(0x1E0, 5), small(0x3C00, 10), small(0, 6)), (1.0, 1.0, 1.0, 0.0));
        let (pixels, facts) = picture(vk::Format::B10G11R11_UFLOAT_PACK32, &0x3C0u32.to_le_bytes(), 1);
        assert_eq!(pixels, [255, 0, 0], "{facts}");
    }
}
