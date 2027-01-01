//! Overzicht tijdens het spelen: welke knop van jouw controller hoort bij welke knop van de console.

use super::buttons::{self, button, Mark};
use super::look::{title_font, DARK};
use super::{dialog, settings, App};
use crate::gamepad::BUTTONS;
use crate::launch;
use crate::systems;
use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Key, Rect, RichText, Sense};
use std::time::Duration;

/// De knoppen waarmee je het overzicht opent: beide sticks indrukken.
pub const STICKS: [usize; 2] = [10, 11];
/// Zo lang staat de hint in beeld na de start en na het bewegen van de muis.
const HINT: Duration = Duration::from_secs(6);
const ICON: f32 = 30.0;

fn key_name(key: Key) -> String {
    match key {
        Key::ArrowUp => "Pijl omhoog".into(),
        Key::ArrowDown => "Pijl omlaag".into(),
        Key::ArrowLeft => "Pijl links".into(),
        Key::ArrowRight => "Pijl rechts".into(),
        Key::Space => "Spatie".into(),
        _ => key.name().into(),
    }
}

impl App {
    /// De knop op de controller (leeg zonder controller) en de toets voor Switch-knop `i`.
    fn marks(&self, i: usize) -> (Option<Mark>, Mark) {
        let pad = self.controllers.active.lock().unwrap().as_ref().and_then(|info| {
            let code = info.codes(self.config.buttons.get(&info.key))[i]?;
            Some(info.place(code).map_or_else(|| Mark::Text(info.describe(Some(code))), |p| Mark::of(Some(info.kind), p)))
        });
        (pad, Mark::Key(key_name(settings::game_keys(&self.config)[i].0)))
    }

    /// Wat je indrukt om het overzicht te openen of te sluiten.
    fn help_marks(&self) -> Vec<Mark> {
        let pads: Option<Vec<Mark>> = STICKS.iter().map(|i| self.marks(*i).0).collect();
        pads.unwrap_or_else(|| vec![Mark::Key("F1".into())])
    }

    /// Kleine knop rechtsboven, die vanzelf weer verdwijnt.
    pub(super) fn overlay_hint(&mut self, ui: &mut egui::Ui) {
        let Some(own) = &mut self.session else { return };
        (own.hint, own.note) = (Rect::NOTHING, Rect::NOTHING);
        if own.dark() && !own.help {
            self.dark_notice(ui);
        } else {
            self.report_button(ui);
        }
        let Some(own) = &mut self.session else { return };
        let moved = ui.input(|i| i.pointer.time_since_last_movement()) < HINT.as_secs_f32() / 2.0;
        if own.help || !(moved || own.running.is_some_and(|t| t.elapsed() < HINT)) {
            return;
        }
        let marks = self.help_marks();
        let painter = ui.painter();
        let text = painter.layout_no_wrap("Knoppen".into(), FontId::proportional(16.0), DARK.text);
        let width = marks.iter().map(|m| m.width(painter, 22.0) + 6.0).sum::<f32>() + text.size().x + 26.0;
        let corner = ui.max_rect().right_top() + vec2(-width - 12.0, 12.0);
        let area = Rect::from_min_size(corner, vec2(width, 38.0));
        painter.rect_filled(area, CornerRadius::same(19), Color32::from_black_alpha(190));
        let mut x = area.left() + 12.0;
        for mark in &marks {
            x += mark.paint(painter, pos2(x, area.center().y), 22.0, &DARK) + 6.0;
        }
        painter.galley(pos2(x + 2.0, area.center().y - text.size().y / 2.0), text, DARK.text);
        let clicked = ui.interact(area, ui.scope_id().with("knoppenhint"), Sense::click()).clicked();
        if let Some(own) = &mut self.session {
            own.hint = area;
            if clicked {
                own.show_help(true);
            }
        }
    }

    /// Bij de Switch is nog niet alles af: het verslag is daarom altijd in één keer te kopiëren.
    fn report_button(&mut self, ui: &mut egui::Ui) {
        let Some(own) = self.session.as_mut().filter(|own| !own.help && own.system == "switch" && !own.report.lock().unwrap().is_empty()) else { return };
        let done = own.noted.is_some_and(|t| t.elapsed() < HINT);
        let text = if done { "Gekopieerd, je kunt het nu plakken" } else { "Verslag kopiëren" };
        let painter = ui.painter();
        let key = Mark::Key("F2".into());
        let text = painter.layout_no_wrap(text.into(), FontId::proportional(16.0), DARK.text);
        let area = Rect::from_min_size(ui.max_rect().left_top() + vec2(12.0, 12.0), vec2(key.width(painter, 22.0) + text.size().x + 32.0, 38.0));
        painter.rect_filled(area, CornerRadius::same(19), Color32::from_black_alpha(190));
        let x = area.left() + 12.0 + key.paint(painter, pos2(area.left() + 12.0, area.center().y), 22.0, &DARK);
        painter.galley(pos2(x + 8.0, area.center().y - text.size().y / 2.0), text, DARK.text);
        own.note = area;
        if ui.interact(area, ui.scope_id().with("verslagknop"), Sense::click()).clicked() {
            self.copy_report(ui.ctx());
        }
    }

    /// Blijft het beeld zwart, dan is het verslag meteen te kopiëren.
    fn dark_notice(&mut self, ui: &mut egui::Ui) {
        let marks = self.hint(buttons::WEST);
        let copied = self.session.as_ref().is_some_and(|own| own.copied);
        let area = Rect::from_min_size(ui.max_rect().left_top() + vec2(24.0, 64.0), vec2(620.0, 150.0));
        let mut copy = false;
        ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
            *ui.visuals_mut() = DARK.visuals();
            ui.label(RichText::new("Het spel draait, maar het beeld blijft zwart").size(20.0).color(DARK.text));
            ui.label(RichText::new("Dat kan laden zijn. Duurt het lang, dan staat in het verslag wat er nog ontbreekt.").color(DARK.muted));
            ui.add_space(8.0);
            copy = button(ui, "Verslag kopiëren", &marks, &DARK).clicked();
            if copied {
                ui.label(RichText::new("Gekopieerd. Je kunt het nu plakken.").color(DARK.muted));
            }
        });
        if copy {
            self.copy_report(ui.ctx());
        }
    }

    pub(super) fn overlay(&mut self, ctx: &egui::Context) {
        let Some(own) = self.session.as_ref().filter(|own| own.help && own.session.is_some()) else { return };
        let (system, look) = (own.system, self.look);
        let rows: Vec<_> = launch::console_buttons(system)
            .into_iter()
            .map(|(name, targets)| {
                let marks: Vec<_> = BUTTONS.iter().enumerate().filter(|(_, b)| b.0 & targets != 0).map(|(i, _)| self.marks(i)).collect();
                (name, marks)
            })
            .collect();
        let pad = self.controllers.active.lock().unwrap().as_ref().map(|i| i.name.clone());
        let close = self.help_marks();
        let (mut done, mut copy) = (false, false);
        let (report, copied) = (!own.report.lock().unwrap().is_empty(), own.copied);
        let west = self.hint(buttons::WEST);
        dialog(ctx, "knoppen", look, |ui| {
            let wide = (ctx.content_rect().width() - 80.0).min(820.0);
            ui.set_width(wide);
            let console = systems::get(system).map_or("", |s| s.name);
            ui.label(RichText::new(format!("Knoppen  ·  {console}")).font(title_font(24.0)).color(look.title));
            let source = pad.as_deref().unwrap_or("Geen controller gevonden");
            ui.label(RichText::new(format!("{source}  ·  het spel staat stil")).color(look.muted));
            ui.add_space(8.0);
            let half = rows.len().div_ceil(2);
            let (gap, height) = (12.0, 38.0);
            let column = (wide - gap) / 2.0;
            let (area, _) = ui.allocate_exact_size(vec2(wide, half as f32 * (height + 4.0)), Sense::hover());
            let painter = ui.painter();
            for (n, (name, marks)) in rows.iter().enumerate() {
                let corner = area.min + vec2((n / half) as f32 * (column + gap), (n % half) as f32 * (height + 4.0));
                let row = Rect::from_min_size(corner, vec2(column, height));
                painter.rect_filled(row, CornerRadius::same(8), look.card);
                painter.text(row.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, name, FontId::proportional(17.0), look.text);
                let mut x = row.left() + column * 0.42;
                for mark in marks.iter().filter_map(|(pad, _)| pad.as_ref()) {
                    x += mark.paint(painter, pos2(x, row.center().y), ICON, look) + 6.0;
                }
                let mut x = row.right() - 10.0;
                for (_, key) in marks.iter().rev() {
                    x -= key.width(painter, 24.0);
                    key.paint(painter, pos2(x, row.center().y), 24.0, look);
                    x -= 5.0;
                }
            }
            if system != "switch" {
                ui.label(RichText::new("De linkerstick werkt ook als D-pad.").color(look.muted));
            }
            ui.label(RichText::new("Andere knoppen kiezen: Instellingen > Controllerknoppen of Toetsenbord.").color(look.muted));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                done = button(ui, "Verder spelen", &close, look).clicked();
                if report {
                    copy = button(ui, if copied { "Verslag gekopieerd" } else { "Verslag kopiëren" }, &west, look).clicked();
                }
            });
        });
        if copy {
            self.copy_report(ctx);
        }
        if let Some(own) = self.session.as_mut().filter(|_| done) {
            own.show_help(false);
        }
    }
}
