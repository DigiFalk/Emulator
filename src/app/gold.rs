//! Lijsten van oud goud: een bolle rand met een groef, belicht van linksboven, met slijtage en
//! donkere aanslag. De vorm komt uit de kleuren, de ouderdom uit een zelf berekend plaatje.

use super::look::layers;
use eframe::egui::epaint::{Mesh, Vertex};
use eframe::egui::{self, pos2, vec2, Color32, ColorImage, CornerRadius, Painter, Pos2, Rect, Response, Shape, Stroke, TextureId, TextureOptions, Ui, Vec2, WidgetText};

/// Zoveel beeldpunten beslaat het plaatje van oud goud voordat het zich herhaalt.
const GRAIN: f32 = 220.0;
const LIGHT: Vec2 = vec2(-0.45, -0.89);

/// De lijst in doorsnede: plek van buiten (0) naar binnen (1), en hoe ver het metaal daar naar
/// buiten (+) of naar binnen (-) helt.
const PROFILE: [(f32, f32); 9] =
    [(0.0, 1.0), (0.14, 0.85), (0.34, 0.0), (0.52, -0.9), (0.60, -1.0), (0.66, 1.0), (0.78, 0.3), (0.90, -0.5), (1.0, -1.0)];

#[derive(Clone, Copy)]
pub struct Gold(TextureId);

/// Van donker brons tot glanzend goud.
fn metal(light: f32) -> Color32 {
    const STEPS: [(f32, [f32; 3]); 5] =
        [(0.0, [46.0, 27.0, 9.0]), (0.3, [112.0, 72.0, 24.0]), (0.55, [184.0, 134.0, 56.0]), (0.8, [232.0, 190.0, 104.0]), (1.0, [255.0, 240.0, 190.0])];
    let light = light.clamp(0.0, 1.0);
    let i = STEPS.iter().rposition(|(at, _)| *at <= light).unwrap_or(0).min(STEPS.len() - 2);
    let ((from, a), (to, b)) = (STEPS[i], STEPS[i + 1]);
    let part: [u8; 3] = std::array::from_fn(|c| egui::lerp(a[c]..=b[c], (light - from) / (to - from)) as u8);
    Color32::from_rgb(part[0], part[1], part[2])
}

/// Kleur van metaal dat naar `outward` helt.
fn lit(outward: Vec2, slope: f32, shine: f32) -> Color32 {
    let flat = (1.0 - slope * slope).max(0.0).sqrt();
    metal(0.40 + outward.dot(LIGHT) * slope * 0.52 + flat * 0.16 + shine)
}

/// Slijtage: grof vlekkerig, fijne putjes en een enkele kras.
fn grain(size: usize) -> ColorImage {
    let mut pixels = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            let (u, v) = (x as f32 / size as f32, y as f32 / size as f32);
            // Spiegelen aan de rand, zodat herhaling geen naad geeft.
            let (u, v) = (1.0 - (u * 2.0 - 1.0).abs(), 1.0 - (v * 2.0 - 1.0).abs());
            let blotch = ((layers(u * 7.0, v * 7.0, 4, 21) - 0.34) * 3.2).clamp(0.0, 1.0);
            let pits = ((layers(u * 46.0, v * 46.0, 2, 22) - 0.24) * 5.0).clamp(0.0, 1.0);
            let scratch = 1.0 - (layers(u * 26.0 + v * 9.0, v * 3.0, 2, 23) * 2.0 - 1.0).abs().mul_add(-9.0, 1.0).max(0.0) * 0.28;
            let keep = (0.50 + 0.50 * blotch) * (0.62 + 0.38 * pits) * scratch;
            // Aanslag is bruin en niet grijs: blauw verdwijnt het eerst.
            let part = |weight: f32| (255.0 * (1.0 - (1.0 - keep) * weight)) as u8;
            pixels.push(Color32::from_rgb(part(0.88), part(1.0), part(1.12)));
        }
    }
    ColorImage::new([size, size], pixels)
}

impl Gold {
    pub fn new(ctx: &egui::Context) -> (Self, egui::TextureHandle) {
        let options = TextureOptions { wrap_mode: egui::TextureWrapMode::Repeat, ..TextureOptions::LINEAR };
        let texture = ctx.load_texture("oud goud", grain(256), options);
        (Self(texture.id()), texture)
    }

    fn vertex(pos: Pos2, place: Vec2, color: Color32) -> Vertex {
        Vertex { pos, uv: (place / GRAIN).to_pos2(), color }
    }

    /// Lijst langs de binnenkant van `rect`. `shine` maakt hem lichter, voor wat gekozen is.
    pub fn frame(self, painter: &Painter, rect: Rect, radius: f32, width: f32, shine: f32) {
        let radius = radius.clamp(width, (rect.size().min_elem() / 2.0).max(width));
        // Zachte schaduw eromheen, zodat de lijst loskomt van de steen.
        for (grow, alpha) in [(0.45, 34), (0.2, 60)] {
            let out = rect.expand(width * grow).translate(vec2(0.0, width * 0.15));
            painter.rect_stroke(out, CornerRadius::same(radius.min(250.0) as u8), Stroke::new(width * 0.5, Color32::from_black_alpha(alpha)), egui::StrokeKind::Inside);
        }
        const TURN: usize = 7;
        let inner = rect.shrink(radius);
        let corners = [inner.right_bottom(), inner.left_bottom(), inner.left_top(), inner.right_top()];
        let mut mesh = Mesh::with_texture(self.0);
        for (at, slope) in PROFILE {
            for (c, corner) in corners.iter().enumerate() {
                for i in 0..TURN {
                    let angle = (c as f32 + i as f32 / (TURN - 1) as f32) * std::f32::consts::FRAC_PI_2;
                    let out = Vec2::angled(angle);
                    let pos = *corner + out * (radius - at * width);
                    mesh.vertices.push(Self::vertex(pos, pos - rect.min, lit(out, slope, shine)));
                }
            }
        }
        let n = (TURN * 4) as u32;
        for ring in 0..PROFILE.len() as u32 - 1 {
            for i in 0..n {
                let (a, b) = (ring * n + i, ring * n + (i + 1) % n);
                mesh.add_triangle(a, b, a + n);
                mesh.add_triangle(b, b + n, a + n);
            }
        }
        painter.add(Shape::mesh(mesh));
    }

    /// Lijst op een vlak dat in de ruimte staat; `map` geeft de plek op het scherm.
    pub fn face(self, painter: &Painter, size: Vec2, width: f32, map: impl Fn(Vec2) -> Pos2, light: f32, shown: f32) {
        let mut mesh = Mesh::with_texture(self.0);
        for (out, along) in [(vec2(0.0, -1.0), 0), (vec2(1.0, 0.0), 1), (vec2(0.0, 1.0), 2), (vec2(-1.0, 0.0), 3)] {
            let first = mesh.vertices.len() as u32;
            for (at, slope) in PROFILE {
                let r = Rect::from_min_size(Pos2::ZERO, size).shrink(at * width);
                let corners = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()];
                let color = lit(out, slope, 0.04).lerp_to_gamma(Color32::BLACK, 1.0 - light).gamma_multiply(shown);
                for p in [corners[along], corners[(along + 1) % 4]] {
                    mesh.vertices.push(Self::vertex(map(p.to_vec2()), p.to_vec2(), color));
                }
            }
            for i in 0..PROFILE.len() as u32 - 1 {
                let a = first + i * 2;
                mesh.add_triangle(a, a + 1, a + 2);
                mesh.add_triangle(a + 1, a + 3, a + 2);
            }
        }
        painter.add(Shape::mesh(mesh));
    }

    /// Liggende sierlijst.
    pub fn bar(self, painter: &Painter, rect: Rect) {
        let mut mesh = Mesh::with_texture(self.0);
        for (i, (at, slope)) in PROFILE.into_iter().enumerate() {
            let y = egui::lerp(rect.top()..=rect.bottom(), at);
            for x in [rect.left(), rect.right()] {
                mesh.vertices.push(Self::vertex(pos2(x, y), vec2(x, y), lit(vec2(0.0, -1.0), slope, 0.0)));
            }
            if i > 0 {
                let a = i as u32 * 2 - 2;
                mesh.add_triangle(a, a + 1, a + 2);
                mesh.add_triangle(a + 1, a + 3, a + 2);
            }
        }
        painter.add(Shape::mesh(mesh));
    }

    /// Ronde knop van goud, voor op de hoeken van het venster.
    fn boss(self, painter: &Painter, center: Pos2, size: f32) {
        painter.circle_filled(center, size * 0.5, metal(0.42));
        self.frame(painter, Rect::from_center_size(center, Vec2::splat(size)), size / 2.0, size * 0.34, 0.03);
        painter.circle_filled(center, size * 0.17, metal(0.5));
        painter.circle_filled(center + LIGHT * size * 0.05, size * 0.08, metal(0.9));
    }

    /// De lijst om het hele venster.
    pub fn window(self, painter: &Painter, rect: Rect) {
        self.frame(painter, rect, 10.0, 9.0, 0.0);
        let inner = rect.shrink(9.0);
        for corner in [inner.left_top(), inner.right_top(), inner.left_bottom(), inner.right_bottom()] {
            self.boss(painter, corner, 24.0);
        }
    }

    /// Lijst om een knop die er al staat.
    pub fn around(self, ui: &Ui, button: &Response, radius: f32) {
        let shine = if button.hovered() { 0.16 } else { 0.0 };
        self.frame(ui.painter(), button.rect, radius, 3.5, shine);
    }

    pub fn button(self, ui: &mut Ui, text: impl Into<WidgetText>) -> Response {
        let button = ui.add(egui::Button::new(text).stroke(Stroke::NONE));
        self.around(ui, &button, 8.0);
        button
    }

    /// Dialoog in een gouden lijst.
    pub fn dialog(self, ctx: &egui::Context, name: &'static str, fill: Color32, add: impl FnOnce(&mut Ui)) {
        egui::Modal::new(egui::Id::unique(name)).frame(egui::Frame::NONE).show(ctx, |ui| {
            let panel = egui::Frame::new().fill(fill).corner_radius(12).inner_margin(26).show(ui, add);
            self.frame(ui.painter(), panel.response.rect, 12.0, 9.0, 0.0);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_comes_from_above_and_gold_looks_worn() {
        let sum = |c: Color32| c.r() as u32 + c.g() as u32 + c.b() as u32;
        let up = vec2(0.0, -1.0);
        assert!(sum(lit(up, 1.0, 0.0)) > sum(lit(up, 0.0, 0.0)) && sum(lit(up, 0.0, 0.0)) > sum(lit(-up, 1.0, 0.0)));
        let image = grain(64);
        let bright: Vec<u32> = image.pixels().iter().map(|p| sum(*p)).collect();
        assert!(bright.iter().min().unwrap() * 2 < *bright.iter().max().unwrap());
        assert_eq!(metal(-1.0), metal(0.0));
        assert_eq!(metal(2.0), Color32::from_rgb(255, 240, 190));
    }
}
