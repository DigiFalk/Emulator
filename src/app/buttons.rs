//! Icoontjes van de knoppen op de controller die je gebruikt; zonder controller de toetsen.

use super::look::Look;
use crate::gamepad::Kind;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind};

/// Plekken op de controller, in de volgorde van `gamepad::BUTTONS`.
pub const EAST: usize = 0;
pub const SOUTH: usize = 1;
pub const NORTH: usize = 2;
pub const WEST: usize = 3;
pub const LB: usize = 4;
pub const RB: usize = 5;
pub const LT: usize = 6;
pub const START: usize = 8;
pub const SELECT: usize = 9;
const UP: usize = 12;

const CAP: Color32 = Color32::from_rgb(40, 40, 44);
const EDGE: Color32 = Color32::from_rgb(92, 92, 98);
const INK: Color32 = Color32::from_rgb(240, 240, 242);
const GREEN: Color32 = Color32::from_rgb(106, 200, 92);
const RED: Color32 = Color32::from_rgb(240, 92, 86);
const BLUE: Color32 = Color32::from_rgb(92, 160, 248);
const YELLOW: Color32 = Color32::from_rgb(244, 196, 64);
const TEAL: Color32 = Color32::from_rgb(72, 204, 168);
const PINK: Color32 = Color32::from_rgb(232, 142, 198);

/// Wat er op een knop staat.
#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Letter(&'static str, Color32),
    /// ○ ✕ △ □, in de volgorde van de plekken.
    Symbol(usize, Color32),
    Text(String),
    /// Twee vensters en drie streepjes, zoals op een Xbox-controller.
    View,
    Menu,
    /// D-pad: omhoog, omlaag, links, rechts.
    Pad(usize),
    /// Toets op het toetsenbord.
    Key(String),
}

impl Mark {
    /// De knop op plek `i`; `kind` is leeg als er geen controller is, dan is het de toets in het menu.
    pub fn of(kind: Option<Kind>, i: usize) -> Self {
        let Some(kind) = kind else {
            let key = ["Backspace", "Enter", "F5", "F3", "PgUp", "PgDn", "A–Z", "", "Esc", "F2"];
            return Mark::Key(key.get(i).copied().unwrap_or_default().into());
        };
        let sony = matches!(kind, Kind::DualSense | Kind::DualShock4 | Kind::DualShock3);
        match i {
            0..4 if sony => Mark::Symbol(i, [RED, BLUE, TEAL, PINK][i]),
            0..4 if kind == Kind::Xbox => Mark::Letter(["B", "A", "Y", "X"][i], [RED, GREEN, YELLOW, BLUE][i]),
            0..4 if kind == Kind::Switch => Mark::Letter(["A", "B", "X", "Y"][i], INK),
            0..4 => Mark::Letter(["B", "A", "Y", "X"][i], INK),
            4..8 => Mark::Text(match kind {
                Kind::Xbox => ["LB", "RB", "LT", "RT"][i - 4],
                Kind::Switch => ["L", "R", "ZL", "ZR"][i - 4],
                _ => ["L1", "R1", "L2", "R2"][i - 4],
            }.into()),
            START | SELECT => match (kind, i == START) {
                (Kind::Xbox | Kind::Deck, true) => Mark::Menu,
                (Kind::Xbox | Kind::Deck, false) => Mark::View,
                (Kind::Switch, true) => Mark::Letter("+", INK),
                (Kind::Switch, false) => Mark::Letter("−", INK),
                (Kind::DualShock3, true) => Mark::Text("Start".into()),
                (Kind::DualShock3, false) => Mark::Text("Select".into()),
                (_, true) => Mark::Text("Options".into()),
                (Kind::DualShock4, false) => Mark::Text("Share".into()),
                (_, false) => Mark::Text("Create".into()),
            },
            10 => Mark::Text("L3".into()),
            11 => Mark::Text("R3".into()),
            _ => Mark::Pad(i.saturating_sub(UP)),
        }
    }

    fn label(&self, painter: &Painter, height: f32, color: Color32) -> Option<std::sync::Arc<egui::Galley>> {
        let (Mark::Text(text) | Mark::Key(text)) = self else { return None };
        Some(painter.layout_no_wrap(text.clone(), FontId::proportional(height * 0.56), color))
    }

    pub fn width(&self, painter: &Painter, height: f32) -> f32 {
        self.label(painter, height, INK).map_or(height, |text| (text.size().x + height * 0.6).max(height))
    }

    /// Tekent de knop met `at` als midden van de linkerkant. Geeft de breedte.
    pub fn paint(&self, painter: &Painter, at: Pos2, height: f32, look: &Look) -> f32 {
        let width = self.width(painter, height);
        let area = Rect::from_min_size(at - vec2(0.0, height / 2.0), vec2(width, height));
        let (center, unit) = (area.center(), height / 20.0);
        let line = Stroke::new((1.7 * unit).max(1.0), INK);
        let edge = Stroke::new(1.0, EDGE);
        match self {
            Mark::Text(_) | Mark::Key(_) => {
                let (fill, edge, ink, round) = match self {
                    Mark::Key(_) => (look.card, Stroke::new(1.0, look.muted), look.text, 4),
                    _ => (CAP, edge, INK, (height * 0.3) as u8),
                };
                painter.rect(area.shrink2(vec2(0.0, unit)), CornerRadius::same(round), fill, edge, StrokeKind::Inside);
                if let Some(text) = self.label(painter, height, ink) {
                    painter.galley(center - text.size() / 2.0, text, ink);
                }
            }
            Mark::Pad(way) => {
                let arm = 3.2 * unit;
                for shape in [vec2(arm, 9.0 * unit), vec2(9.0 * unit, arm)] {
                    painter.rect_filled(Rect::from_center_size(center, shape * 2.0), CornerRadius::same(2), EDGE);
                }
                let out = [vec2(0.0, -1.0), vec2(0.0, 1.0), vec2(-1.0, 0.0), vec2(1.0, 0.0)][*way % 4];
                painter.rect_filled(Rect::from_center_size(center + out * 6.0 * unit, vec2(6.0, 6.0) * unit), CornerRadius::same(2), look.gold);
            }
            _ => {
                painter.circle(center, height / 2.0 - 0.5, CAP, edge);
                let at = |x: f32, y: f32| center + vec2(x, y) * unit;
                match self {
                    Mark::Letter(text, color) => {
                        painter.text(center, Align2::CENTER_CENTER, text, FontId::proportional(height * 0.68), *color);
                    }
                    Mark::Symbol(n, color) => {
                        let line = Stroke::new(line.width, *color);
                        match n {
                            0 => _ = painter.circle_stroke(center, 5.0 * unit, line),
                            1 => {
                                painter.line_segment([at(-4.2, -4.2), at(4.2, 4.2)], line);
                                painter.line_segment([at(-4.2, 4.2), at(4.2, -4.2)], line);
                            }
                            2 => _ = painter.add(Shape::closed_line(vec![at(0.0, -5.8), at(5.2, 3.4), at(-5.2, 3.4)], line)),
                            _ => _ = painter.add(Shape::closed_line(vec![at(-4.2, -4.2), at(4.2, -4.2), at(4.2, 4.2), at(-4.2, 4.2)], line)),
                        }
                    }
                    Mark::View => {
                        for (x, y) in [(-5.0, -4.5), (-1.5, -1.5)] {
                            painter.rect(Rect::from_min_size(at(x, y), vec2(6.5, 6.0) * unit), CornerRadius::same(1), CAP, Stroke::new(1.3 * unit, INK), StrokeKind::Middle);
                        }
                    }
                    _ => {
                        for y in [-3.6, 0.0, 3.6] {
                            painter.line_segment([at(-4.6, y), at(4.6, y)], line);
                        }
                    }
                }
            }
        }
        width
    }

    pub fn show(&self, ui: &mut egui::Ui, height: f32, look: &Look) {
        let (area, _) = ui.allocate_exact_size(vec2(self.width(ui.painter(), height), height), Sense::hover());
        self.paint(ui.painter(), pos2(area.left(), area.center().y), height, look);
    }
}

/// Een gewone knop met achter de tekst de controllerknoppen die hetzelfde doen.
pub fn button(ui: &mut egui::Ui, text: &str, marks: &[Mark], look: &Look) -> Response {
    const HEIGHT: f32 = 22.0;
    const GAP: f32 = 6.0;
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(text.into(), font, Color32::PLACEHOLDER);
    let icons: f32 = marks.iter().map(|m| m.width(ui.painter(), HEIGHT) + GAP).sum();
    let pad = ui.spacing().button_padding;
    let (area, response) = ui.allocate_exact_size(vec2(text.size().x + icons, text.size().y.max(HEIGHT)) + pad * 2.0, Sense::click());
    let style = ui.style().interact(&response);
    ui.painter().rect_filled(area, style.corner_radius, style.weak_bg_fill);
    let mut x = area.left() + pad.x;
    let width = text.size().x;
    ui.painter().galley(pos2(x, area.center().y - text.size().y / 2.0), text, style.text_color());
    x += width + GAP;
    for mark in marks {
        x += mark.paint(ui.painter(), pos2(x, area.center().y), HEIGHT, look) + GAP;
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_controller_gets_its_own_names() {
        let text = |kind, i| match Mark::of(Some(kind), i) {
            Mark::Text(text) => text,
            Mark::Letter(text, _) => text.into(),
            other => format!("{other:?}"),
        };
        assert_eq!([LB, LT, START, SELECT].map(|i| text(Kind::DualSense, i)), ["L1", "L2", "Options", "Create"]);
        assert_eq!([LB, LT, START, SELECT].map(|i| text(Kind::Xbox, i)), ["LB", "LT", "Menu", "View"]);
        assert_eq!([EAST, SOUTH, NORTH, WEST].map(|i| text(Kind::Switch, i)), ["A", "B", "X", "Y"]);
        assert_eq!([EAST, SOUTH, NORTH, WEST].map(|i| text(Kind::Xbox, i)), ["B", "A", "Y", "X"]);
        assert!(matches!(Mark::of(Some(Kind::DualShock4), SOUTH), Mark::Symbol(1, _)));
        assert_eq!(Mark::of(Some(Kind::Deck), 15), Mark::Pad(3));
        assert_eq!(Mark::of(None, SOUTH), Mark::Key("Enter".into()));
    }
}
