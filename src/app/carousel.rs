//! De games als echte hoesjes op een rij: het gekozen hoesje vooraan, de andere schuin ernaast.
//!
//! egui tekent alleen platte vlakken. We rekenen het perspectief daarom zelf uit en tekenen elk
//! vlak in smalle stroken, zodat de plaatjes niet vervormen.

use super::browse::Spot;
use super::{title_font, App};
use crate::systems::SYSTEMS;
use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Galley, Pos2, Rect, Sense, Shape, Stroke, TextureId, Vec2};
use std::sync::Arc;

/// Zoveel hoesjes aan elke kant van het gekozen spel.
const SIDE: f32 = 7.0;
const STRIPS: usize = 14;

/// Plek en stand van een hoesje. Maten in beeldpunten; y telt omhoog vanaf de vloer.
#[derive(Clone, Copy)]
struct Case {
    size: Vec2,
    depth: f32,
    x: f32,
    z: f32,
    turn: f32,
}

/// Waar de kijker staat.
#[derive(Clone, Copy)]
struct Eye {
    center: f32,
    floor: f32,
    height: f32,
    distance: f32,
}

/// Plek in de rij: 0 is vooraan, negatief links en positief rechts.
fn place(offset: f32, size: Vec2, height: f32) -> Case {
    let near = offset.clamp(-1.0, 1.0);
    let rest = offset - near;
    // Vooraan licht gedraaid, zodat je de rug ziet; opzij gericht naar het midden.
    let turn = near * 1.0 - (1.0 - near.abs()) * 0.5;
    Case {
        size,
        depth: height * 0.1,
        x: (near * 0.84 + rest * 0.36) * height,
        z: (near.abs() * 0.38 + rest.abs() * 0.05) * height,
        turn,
    }
}

impl Case {
    /// `u` loopt van links naar rechts over de voorkant, `v` van de vloer omhoog, `q` naar achteren.
    fn point(&self, eye: Eye, u: f32, v: f32, q: f32) -> Pos2 {
        let (sin, cos) = self.turn.sin_cos();
        let u = u - self.size.x / 2.0;
        let x = self.x + u * cos + q * sin;
        let z = self.z - u * sin + q * cos;
        let scale = eye.distance / (eye.distance + z).max(1.0);
        pos2(eye.center + x * scale, eye.floor - eye.height - (v - eye.height) * scale)
    }

    /// Hoekpunten van de voorkant, met de klok mee vanaf linksboven.
    fn front(&self, eye: Eye) -> [Pos2; 4] {
        let Vec2 { x: w, y: h } = self.size;
        [(0.0, h), (w, h), (w, 0.0), (0.0, 0.0)].map(|(u, v)| self.point(eye, u, v, 0.0))
    }

    /// Of de zijkant bij `u` naar de kijker is gericht.
    fn side_visible(&self, eye: Eye, left: bool) -> bool {
        let u = if left { 0.0 } else { self.size.x };
        let (near, far) = (self.point(eye, u, 0.0, 0.0).x, self.point(eye, u, 0.0, self.depth).x);
        if left { far < near } else { far > near }
    }
}

fn shade(color: Color32, light: f32) -> Color32 {
    let part = |c: u8| (c as f32 * light).min(255.0) as u8;
    Color32::from_rgba_premultiplied(part(color.r()), part(color.g()), part(color.b()), color.a())
}

/// Een vlak in stroken. `at(x, y)` geeft de plek voor 0..1 van links naar rechts en boven naar
/// onder, `tint(y)` de kleur.
fn surface(texture: TextureId, uv: Rect, at: impl Fn(f32, f32) -> Pos2, tint: impl Fn(f32) -> Color32) -> Mesh {
    let mut mesh = Mesh::with_texture(texture);
    for i in 0..=STRIPS {
        let x = i as f32 / STRIPS as f32;
        for y in [0.0, 1.0] {
            let uv = pos2(egui::lerp(uv.left()..=uv.right(), x), egui::lerp(uv.top()..=uv.bottom(), y));
            mesh.vertices.push(Vertex { pos: at(x, y), uv, color: tint(y) });
        }
        if i > 0 {
            let n = i as u32 * 2;
            mesh.add_triangle(n - 2, n - 1, n);
            mesh.add_triangle(n - 1, n, n + 1);
        }
    }
    mesh
}

/// Tekst die met een vlak meedraait.
fn text(galley: &Galley, font: [usize; 2], at: impl Fn(Vec2) -> Pos2, color: Color32) -> Mesh {
    let mut mesh = Mesh::with_texture(TextureId::default());
    for row in &galley.rows {
        let first = mesh.vertices.len() as u32;
        mesh.vertices.extend(row.visuals.mesh.vertices.iter().map(|v| Vertex {
            pos: at(row.pos.to_vec2() + v.pos.to_vec2()),
            uv: pos2(v.uv.x / font[0] as f32, v.uv.y / font[1] as f32),
            color,
        }));
        mesh.indices.extend(row.visuals.mesh.indices.iter().map(|i| i + first));
    }
    mesh
}

/// Wat er op een hoesje staat.
struct Art {
    cover: Option<(TextureId, Vec2)>,
    /// Vierkant pictogram op een gekleurde voorkant (Switch), in plaats van een hele voorkant.
    framed: bool,
    accent: Color32,
    name: Arc<Galley>,
    spine: Arc<Galley>,
    light: f32,
    /// 1 is helemaal zichtbaar, 0 verdwenen.
    shown: f32,
}

fn case_size(cover: Option<Vec2>, framed: bool, height: f32) -> Vec2 {
    let ratio = match cover {
        Some(size) if !framed && size.y > 0.0 => size.x / size.y,
        _ => 0.66,
    };
    // Liggende hoesjes worden niet breder, maar lager.
    let width = (height * ratio).clamp(height * 0.5, height * 1.05);
    vec2(width, (width / ratio).min(height))
}

fn draw(painter: &egui::Painter, case: &Case, eye: Eye, art: &Art, font: [usize; 2]) {
    let Art { light, shown, .. } = *art;
    let Vec2 { x: w, y: h } = case.size;
    let d = case.depth;
    let add = |mesh: Mesh| {
        painter.add(Shape::mesh(mesh));
    };
    // Eerst de spiegeling op de vloer, dan het hoesje zelf.
    for mirrored in [true, false] {
        const SEEN: f32 = 0.3;
        // Hoogte boven de vloer voor 0..1 van boven naar onder in het vlak.
        let level = |y: f32| if mirrored { -(1.0 - y) * h * SEEN } else { (1.0 - y) * h };
        let tint = |color: Color32, l: f32| {
            move |y: f32| {
                shade(color, l * light).gamma_multiply(if mirrored { y * 0.28 * shown } else { shown })
            }
        };
        // De spiegeling toont alleen het onderste stuk, ondersteboven.
        let part = |uv: Rect| {
            if mirrored { Rect::from_min_max(pos2(uv.left(), uv.bottom() - uv.height() * SEEN), uv.max) } else { uv }
        };
        let flat = Rect::from_min_max(WHITE_UV, WHITE_UV);
        for left in [true, false] {
            if case.side_visible(eye, left) {
                let u = if left { 0.0 } else { w };
                let color = if left { art.accent } else { Color32::from_gray(70) };
                let side = |x: f32, y: f32| case.point(eye, u, level(y), if left { (1.0 - x) * d } else { x * d });
                add(surface(TextureId::default(), flat, side, tint(color, 0.62)));
            }
        }
        let front = |x: f32, y: f32| case.point(eye, x * w, level(y), 0.0);
        let full = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        match art.cover {
            Some((id, _)) if !art.framed => add(surface(id, part(full), front, tint(Color32::WHITE, 1.0))),
            _ => add(surface(TextureId::default(), flat, front, tint(art.accent, 0.9))),
        }
        if mirrored {
            continue;
        }
        let on_front = |p: Vec2| case.point(eye, p.x, h - p.y, 0.0);
        let margin = w * 0.07;
        if let (Some((id, size)), true) = (art.cover, art.framed) {
            let (iw, ih) = (w - margin * 2.0, (w - margin * 2.0) * size.y / size.x);
            let top = (h - ih) * 0.62;
            add(surface(id, full, |x, y| on_front(vec2(margin + x * iw, top + y * ih)), tint(Color32::WHITE, 1.0)));
            if art.name.size().y < top - margin {
                add(text(&art.name, font, |p| on_front(p + vec2(margin, (top - art.name.size().y) / 2.0)), shade(Color32::WHITE, light).gamma_multiply(shown)));
            }
        } else if art.cover.is_none() {
            let top = ((h - art.name.size().y) / 2.0).max(margin);
            add(text(&art.name, font, |p| on_front(p + vec2(margin, top)), shade(Color32::WHITE, light).gamma_multiply(shown)));
        }
        if case.side_visible(eye, true) {
            // Van boven naar beneden op de rug, zoals op een echt hoesje.
            let inset = (d - art.spine.size().y) / 2.0;
            let on_spine = |p: Vec2| case.point(eye, 0.0, h - margin - p.x, inset + p.y);
            add(text(&art.spine, font, on_spine, shade(Color32::WHITE, 0.9 * light).gamma_multiply(shown)));
        }
        // Een dun schaduwlijntje verbergt de kartels van schuine randen.
        let soft = Stroke::new(1.0, Color32::from_black_alpha(110).gamma_multiply(shown));
        painter.add(Shape::closed_line(case.front(eye).to_vec(), soft));
        for left in [true, false] {
            if case.side_visible(eye, left) {
                let u = if left { 0.0 } else { w };
                let side = [(h, 0.0), (h, d), (0.0, d), (0.0, 0.0)].map(|(v, q)| case.point(eye, u, v, q));
                painter.add(Shape::line(side.to_vec(), soft));
            }
        }
    }
}

impl App {
    /// Tekent de rij; geeft aan of het voorste hoesje is aangeklikt.
    pub(super) fn carousel(&mut self, ui: &mut egui::Ui, games: &[Spot], mixed: bool) -> bool {
        let look = self.look;
        let (area, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let last = games.len().saturating_sub(1);
        // Ruimte voor de spiegeling en de naam onderaan.
        let height = (area.height() * 0.70).min(area.width() * 0.42);
        let step = height * 0.55;
        let glide = &mut self.browse.glide;
        let wheel = ui.input(|i| if response.hovered() { i.smooth_scroll_delta().x + i.smooth_scroll_delta().y } else { 0.0 });
        let moved = if response.dragged() { response.drag_delta().x } else { wheel };
        if moved != 0.0 {
            *glide = (*glide - moved / step).clamp(-0.3, last as f32 + 0.3);
            self.browse.column = (glide.round().max(0.0) as usize).min(last);
        } else if !response.dragged() {
            // Soepel naar de keuze; bij een grote sprong beginnen we vlakbij.
            let target = self.browse.column as f32;
            *glide = glide.clamp(target - SIDE, target + SIDE);
            let time = ui.input(|i| i.stable_dt).min(0.05);
            *glide += (target - *glide) * (1.0 - (-time * 11.0).exp());
            if (target - *glide).abs() < 0.002 {
                *glide = target;
            } else {
                ui.ctx().request_repaint();
            }
        }
        let glide = self.browse.glide;

        let eye = Eye { center: area.center().x, floor: area.top() + height * 1.06, height: height * 0.56, distance: height * 2.4 };
        let painter = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        let font = ui.ctx().fonts(|f| f.font_image_resolution());
        let from = (glide - SIDE).ceil().max(0.0) as usize;
        let to = ((glide + SIDE).floor().max(0.0) as usize).min(last);
        let mut order: Vec<usize> = (from..=to).collect();
        // Van achter naar voren.
        order.sort_by(|a, b| (*b as f32 - glide).abs().total_cmp(&(*a as f32 - glide).abs()));
        let pointer = response.interact_pointer_pos().or(response.hover_pos());
        let mut under = None;
        for i in order {
            let (system, number) = games[i];
            let system = &SYSTEMS[system];
            let Some(game) = self.shelves.get(system.id).and_then(|s| s.games.get(number)) else { continue };
            let cover = self.covers.get(system.id, game).map(|t| (t.id(), t.resolution_vec2()));
            let framed = system.id == "switch" && cover.is_some_and(|(_, s)| s.x > s.y * 0.9);
            let size = case_size(cover.map(|(_, s)| s), framed, height);
            let offset = i as f32 - glide;
            let case = place(offset, size, height);
            let [r, g, b] = system.color;
            let name = painter.layout(game.name.clone(), FontId::proportional(height * 0.062), Color32::WHITE, size.x * 0.86);
            let mut short = egui::text::LayoutJob::simple_singleline(game.name.clone(), FontId::proportional(height * 0.045), Color32::WHITE);
            short.wrap = egui::text::TextWrapping::truncate_at_width(size.y * 0.86);
            let spine = painter.layout_job(short);
            // Verder weg is donkerder, en aan het eind van de rij verdwijnen ze.
            let light = egui::lerp(1.0..=look.side_light(), offset.abs().min(1.0));
            let shown = ((SIDE - offset.abs()) / 2.5).clamp(0.0, 1.0);
            let art = Art { cover, framed, accent: Color32::from_rgb(r, g, b), name, spine, light, shown };
            draw(&painter, &case, eye, &art, font);
            if pointer.is_some_and(|p| Rect::from_points(&case.front(eye)).contains(p)) {
                under = Some(i);
            }
        }

        if let Some(game) = games.get(self.browse.column).and_then(|s| self.game(*s).map(|g| (s.0, g))) {
            let y = eye.floor + height * 0.2;
            painter.text(pos2(eye.center, y), Align2::CENTER_CENTER, &game.1.name, title_font(21.0), look.text);
            let place = format!("{} van {}", self.browse.column + 1, games.len());
            let below = if mixed { format!("{}  ·  {place}", SYSTEMS[game.0].name) } else { place };
            painter.text(pos2(eye.center, y + 24.0), Align2::CENTER_CENTER, below, FontId::proportional(15.0), look.muted);
        }
        if response.clicked() {
            match under {
                Some(i) if i == self.browse.column => return true,
                Some(i) => {
                    self.browse.column = i;
                    ui.ctx().request_repaint();
                }
                None => {}
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: Eye = Eye { center: 500.0, floor: 450.0, height: 220.0, distance: 960.0 };

    #[test]
    fn cases_face_the_middle_and_stay_in_order() {
        let case = |o: f32| place(o, vec2(280.0, 400.0), 400.0);
        // Het voorste hoesje is het grootst en laat zijn rug zien.
        let middle = case(0.0);
        assert!(middle.side_visible(EYE, true) && !middle.side_visible(EYE, false));
        let tall = |o: f32| Rect::from_points(&case(o).front(EYE)).height();
        assert!(tall(0.0) > tall(1.0) && tall(1.0) > tall(3.0));
        // Links zie je de rug, rechts de open kant, en ze schuiven gelijkmatig op.
        assert!(case(-2.0).side_visible(EYE, true) && case(2.0).side_visible(EYE, false));
        let centers: Vec<f32> = (-20..=20).map(|i| Rect::from_points(&case(i as f32 / 4.0).front(EYE)).center().x).collect();
        assert!(centers.windows(2).all(|w| w[0] < w[1]), "{centers:?}");
    }

    #[test]
    fn sizes_follow_the_cover() {
        assert_eq!(case_size(Some(vec2(500.0, 700.0)), false, 700.0), vec2(500.0, 700.0));
        let wide = case_size(Some(vec2(700.0, 500.0)), false, 400.0);
        assert!(wide.y < 400.0 && (wide.x / wide.y - 1.4).abs() < 0.01);
        assert_eq!(case_size(Some(vec2(256.0, 256.0)), true, 100.0).x, 66.0);
        assert!(case_size(Some(Vec2::ZERO), false, 100.0).is_finite());
    }
}
