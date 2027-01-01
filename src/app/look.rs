//! De uitstraling: wit marmer met goud, of zwart marmer met goud.

use super::gold::Gold;
use eframe::egui::{self, pos2, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, Stroke, TextureHandle, TextureOptions};
use std::sync::Arc;

pub struct Look {
    dark: bool,
    pub bg: Color32,
    pub side: Color32,
    pub card: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub warn: Color32,
    /// Goud voor vlakken en randen; `title` is goud dat ook als tekst leesbaar is.
    pub gold: Color32,
    pub title: Color32,
    pub on_gold: Color32,
    /// Fijne gouden lijn om kaarten en knoppen.
    pub line: Color32,
    vein: [f32; 3],
}

pub static LIGHT: Look = Look {
    dark: false,
    bg: Color32::from_rgb(247, 245, 241),
    side: Color32::from_rgba_premultiplied(226, 224, 219, 226),
    card: Color32::from_rgba_premultiplied(216, 215, 212, 216),
    text: Color32::from_rgb(38, 33, 26),
    muted: Color32::from_rgb(98, 89, 76),
    warn: Color32::from_rgb(168, 58, 20),
    gold: Color32::from_rgb(201, 160, 72),
    title: Color32::from_rgb(138, 98, 22),
    on_gold: Color32::from_rgb(30, 22, 8),
    line: Color32::from_rgb(217, 194, 146),
    vein: [214.0, 211.0, 207.0],
};

pub static DARK: Look = Look {
    dark: true,
    bg: Color32::from_rgb(14, 13, 15),
    side: Color32::from_rgba_premultiplied(15, 14, 15, 224),
    card: Color32::from_rgba_premultiplied(25, 23, 23, 220),
    text: Color32::from_rgb(244, 238, 226),
    muted: Color32::from_rgb(180, 170, 152),
    warn: Color32::from_rgb(255, 158, 102),
    gold: Color32::from_rgb(212, 170, 82),
    title: Color32::from_rgb(232, 196, 116),
    on_gold: Color32::from_rgb(26, 19, 6),
    line: Color32::from_rgb(92, 74, 40),
    vein: [44.0, 42.0, 42.0],
};

impl Look {
    pub fn of(theme: egui::Theme) -> &'static Self {
        if theme == egui::Theme::Dark { &DARK } else { &LIGHT }
    }

    pub fn visuals(&self) -> egui::Visuals {
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = self.bg;
        v.window_fill = self.bg;
        v.window_stroke = Stroke::new(1.5, self.gold);
        v.override_text_color = Some(self.text);
        v.extreme_bg_color = self.line;
        v.selection.bg_fill = self.gold;
        v.selection.stroke = Stroke::new(1.0, self.on_gold);
        let w = &mut v.widgets;
        for (state, edge) in [(&mut w.inactive, self.line), (&mut w.hovered, self.gold), (&mut w.active, self.gold), (&mut w.open, self.gold)] {
            state.weak_bg_fill = self.card;
            state.bg_fill = self.card;
            state.bg_stroke = Stroke::new(1.0, edge);
            state.corner_radius = CornerRadius::same(8);
        }
        v
    }

    /// Hoe donker een hoesje mag worden dat opzij staat.
    pub fn side_light(&self) -> f32 {
        if self.dark { 0.7 } else { 0.9 }
    }

    /// Het marmer, zelf berekend: rustige aders met heel licht een draad goud.
    pub fn marble(&self, width: usize, height: usize) -> ColorImage {
        let rgb = |c: Color32| [c.r(), c.g(), c.b()].map(f32::from);
        let (base, gold) = (rgb(self.bg), rgb(self.gold));
        let mut pixels = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                // Schuin en uitgerekt, zoals aders in echte steen lopen.
                let (px, py) = (x as f32 / height as f32, y as f32 / height as f32);
                let (u, v) = (px * 0.8 + py * 0.6, (py * 0.8 - px * 0.6) * 1.7);
                let bend = layers(u * 1.6, v * 1.6, 4, 1) - 0.5;
                let cloud = layers(u * 1.3 + bend, v * 1.3, 3, 2);
                let ridge = |scale: f32, seed: u32| {
                    1.0 - (layers(u * scale + bend * 2.2, v * scale + bend * 1.4, 5, seed) * 2.0 - 1.0).abs()
                };
                let soft = ridge(1.5, 3).powi(9) * 0.5 + ridge(3.1, 4).powi(22) * 0.35 * cloud + (cloud - 0.5).max(0.0) * 0.5;
                let thread = ridge(1.1, 5).powi(70) * ((cloud - 0.42) * 5.0).clamp(0.0, 1.0) * 0.14;
                let color: [u8; 3] = std::array::from_fn(|i| {
                    let stone = egui::lerp(base[i]..=self.vein[i], soft.min(1.0));
                    egui::lerp(stone..=gold[i], thread) as u8
                });
                pixels.push(Color32::from_rgb(color[0], color[1], color[2]));
            }
        }
        ColorImage::new([width, height], pixels)
    }
}

fn hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    (h ^ (h >> 15)) as f32 / u32::MAX as f32
}

/// Vloeiende ruis van 0 tot 1, in lagen van grof naar fijn.
pub fn layers(mut x: f32, mut y: f32, count: u32, seed: u32) -> f32 {
    let (mut sum, mut total, mut weight) = (0.0, 0.0, 1.0);
    for i in 0..count {
        let (x0, y0) = (x.floor(), y.floor());
        let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
        let (tx, ty) = (smooth(x - x0), smooth(y - y0));
        let at = |dx, dy| hash(x0 as i32 + dx, y0 as i32 + dy, seed * 31 + i);
        let top = egui::lerp(at(0, 0)..=at(1, 0), tx);
        sum += weight * egui::lerp(top..=egui::lerp(at(0, 1)..=at(1, 1), tx), ty);
        total += weight;
        weight *= 0.5;
        (x, y) = (x * 2.03 + 11.7, y * 2.03 + 5.3);
    }
    sum / total
}

/// Het lettertype voor titels.
pub fn title_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("titel".into()))
}

pub struct Decor {
    marble: Option<(&'static str, TextureHandle)>,
    pub grail: TextureHandle,
    pub gold: Gold,
    _grain: TextureHandle,
}

impl Decor {
    pub fn new(ctx: &egui::Context) -> Self {
        let mut fonts = FontDefinitions::default();
        fonts.font_data.insert("Cinzel".into(), Arc::new(FontData::from_static(include_bytes!("../../assets/Cinzel.ttf"))));
        // Tekens die Cinzel niet heeft, komen uit de gewone lettertypes.
        let mut titles = vec!["Cinzel".to_string()];
        titles.extend(fonts.families[&FontFamily::Proportional].iter().cloned());
        fonts.families.insert(FontFamily::Name("titel".into()), titles);
        ctx.set_fonts(fonts);
        ctx.set_visuals_of(egui::Theme::Light, LIGHT.visuals());
        ctx.set_visuals_of(egui::Theme::Dark, DARK.visuals());
        let image = image::load_from_memory(include_bytes!("../../assets/grail.png")).expect("plaatje zit in het programma").into_rgba8();
        let size = [image.width() as usize, image.height() as usize];
        let smooth = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };
        let grail = ctx.load_texture("graal", ColorImage::from_rgba_unmultiplied(size, &image), smooth);
        let (gold, _grain) = Gold::new(ctx);
        Self { marble: None, grail, gold, _grain }
    }

    /// Vult het venster met marmer.
    pub fn paint(&mut self, ui: &egui::Ui, look: &Look) {
        let name = if look.dark { "donker marmer" } else { "licht marmer" };
        if self.marble.as_ref().is_none_or(|(n, _)| *n != name) {
            self.marble = Some((name, ui.ctx().load_texture(name, look.marble(1024, 640), TextureOptions::LINEAR)));
        }
        let Some((_, marble)) = &self.marble else { return };
        let full = ui.ctx().content_rect();
        // Het hele venster, zonder het marmer uit te rekken.
        let size = marble.resolution_vec2();
        let part = full.size() / size / (full.width() / size.x).max(full.height() / size.y);
        ui.painter().image(marble.id(), full, Rect::from_min_size(pos2(0.0, 0.0), part), Color32::WHITE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(c: Color32) -> f32 {
        let part = |v: u8| ((v as f32 / 255.0 + 0.055) / 1.055).powf(2.4);
        0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_on_marble() {
        for look in [&LIGHT, &DARK] {
            let mut pixels = look.marble(256, 160).pixels().to_vec();
            pixels.sort_by(|a, b| luminance(*a).total_cmp(&luminance(*b)));
            // Het lastigste stuk steen, afgezien van een enkele dunne ader.
            let hard = pixels[if look.dark { pixels.len() * 97 / 100 } else { pixels.len() * 3 / 100 }];
            for (color, least) in [(look.text, 7.0), (look.muted, 4.0), (look.warn, 4.0), (look.title, 3.0)] {
                assert!(contrast(color, hard) >= least, "donker: {}, {color:?} op {hard:?}: {}", look.dark, contrast(color, hard));
            }
            assert!(contrast(look.on_gold, look.gold) > 7.0);
        }
    }
}
