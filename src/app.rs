use crate::config::Config;
use crate::engine::{self, Installed};
use crate::gamepad::{self, Action};
use crate::launch;
use crate::library::{self, Game, Shelf};
use crate::systems::{System, SYSTEMS};
use eframe::egui::{self, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, RichText, Sense, Stroke};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::{Duration, Instant};

const BG: Color32 = Color32::from_rgb(16, 18, 24);
const SIDE: Color32 = Color32::from_rgb(22, 25, 33);
const CARD: Color32 = Color32::from_rgb(30, 34, 44);
const TEXT: Color32 = Color32::from_rgb(236, 239, 244);
const MUTED: Color32 = Color32::from_rgb(158, 167, 184);
const WARN: Color32 = Color32::from_rgb(255, 196, 87);
const ROW: f32 = 64.0;

struct Running {
    child: Child,
    name: String,
    since: Instant,
}

/// Programma in onze eigen kern, met wat het heeft geschreven.
struct Own {
    name: String,
    session: Option<launch::Session>,
    text: String,
    status: String,
}

const MAX_TEXT: usize = 64 * 1024;

pub struct App {
    config: Config,
    config_path: PathBuf,
    shelves: BTreeMap<&'static str, Shelf>,
    installed: Installed,
    system: usize,
    game: usize,
    scroll_to_selection: bool,
    running: Option<Running>,
    session: Option<Own>,
    message: Option<String>,
    confirm_quit: bool,
    paused: Arc<AtomicBool>,
    pad: Receiver<Action>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, config: Config, config_path: PathBuf) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG;
        visuals.override_text_color = Some(TEXT);
        cc.egui_ctx.set_visuals(visuals);
        cc.egui_ctx.all_styles_mut(|s| {
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(17.0));
            s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(17.0));
            s.spacing.button_padding = vec2(14.0, 9.0);
        });
        let paused = Arc::new(AtomicBool::new(false));
        let ctx = cc.egui_ctx.clone();
        let pad = gamepad::listen(paused.clone(), move || ctx.request_repaint());
        let mut app = Self {
            config,
            config_path,
            shelves: BTreeMap::new(),
            installed: Installed::new(),
            system: 0,
            game: 0,
            scroll_to_selection: false,
            running: None,
            session: None,
            message: None,
            confirm_quit: false,
            paused,
            pad,
        };
        app.rescan();
        app
    }

    fn rescan(&mut self) {
        if let Err(e) = self.config.create_folders() {
            self.message = Some(format!("Kan mappen niet maken in {}: {e}", self.config.root.display()));
        }
        self.shelves = library::scan(&self.config.games_dir());
        self.installed = engine::detect(&self.config);
        self.game = self.game.min(self.games().len().saturating_sub(1));
    }

    fn current(&self) -> &'static System {
        &SYSTEMS[self.system]
    }

    fn games(&self) -> &[Game] {
        self.shelves.get(self.current().id).map_or(&[], |s| &s.games)
    }

    fn select_system(&mut self, index: usize) {
        self.system = index;
        self.game = 0;
        self.scroll_to_selection = true;
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save(&self.config_path) {
            self.message = Some(format!("Instellingen opslaan mislukt: {e}"));
        }
    }

    fn launch(&mut self, ctx: &egui::Context) {
        let system = self.current();
        let Some(game) = self.games().get(self.game).cloned() else { return };
        if launch::own_core(system) {
            let ctx = ctx.clone();
            match launch::start_own(&game.path, move || ctx.request_repaint()) {
                Ok(session) => {
                    self.session = Some(Own { name: game.name, session: Some(session), text: String::new(), status: "Bezig…".into() });
                }
                Err(e) => self.message = Some(e),
            }
            return;
        }
        let Some(choice) = launch::choose(&self.config, system, &game, &self.installed) else {
            self.message = Some(engine::missing_text(system, &self.installed));
            return;
        };
        match launch::start(&self.config, &choice, &game.path) {
            Ok(child) => {
                self.paused.store(true, Ordering::Relaxed);
                self.running = Some(Running { child, name: game.name, since: Instant::now() });
            }
            Err(e) => self.message = Some(format!("Starten mislukt: {e}")),
        }
    }

    fn switch_engine(&mut self) {
        let system = self.current();
        let all = engine::choices(system, &self.installed);
        let Some(game) = self.games().get(self.game).cloned() else { return };
        if all.len() < 2 {
            self.message = Some("Er is maar één engine beschikbaar voor deze console".into());
            return;
        }
        let now = launch::choose(&self.config, system, &game, &self.installed);
        let index = all.iter().position(|c| Some(c) == now.as_ref()).unwrap_or(0);
        let next = all[(index + 1) % all.len()].engine;
        self.config.game_engine.insert(game.path.to_string_lossy().into_owned(), next.into());
        self.save();
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        if self.confirm_quit {
            match action {
                Action::Accept => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Action::Back | Action::Menu => self.confirm_quit = false,
                _ => {}
            }
            return;
        }
        if self.session.is_some() {
            if action == Action::Back {
                self.close_session();
            }
            return;
        }
        if self.message.is_some() {
            if matches!(action, Action::Accept | Action::Back) {
                self.message = None;
            }
            return;
        }
        let count = self.games().len();
        match action {
            Action::Up => self.game = self.game.saturating_sub(1),
            Action::Down => self.game = (self.game + 1).min(count.saturating_sub(1)),
            Action::PrevSystem => self.select_system((self.system + SYSTEMS.len() - 1) % SYSTEMS.len()),
            Action::NextSystem => self.select_system((self.system + 1) % SYSTEMS.len()),
            Action::Accept => self.launch(ctx),
            Action::Rescan => self.rescan(),
            Action::SwitchEngine => self.switch_engine(),
            Action::Menu => self.confirm_quit = true,
            Action::Back => {}
        }
        self.scroll_to_selection = true;
    }

    fn close_session(&mut self) {
        if let Some(session) = self.session.take().and_then(|own| own.session) {
            session.stop.store(true, Ordering::Relaxed);
            let _ = session.result.join();
        }
    }

    fn poll_session(&mut self) {
        let Some(own) = &mut self.session else { return };
        let Some(session) = &own.session else { return };
        let finished = session.result.is_finished();
        own.text.extend(session.text.try_iter());
        if own.text.len() > MAX_TEXT {
            let from = own.text.ceil_char_boundary(own.text.len() - MAX_TEXT);
            own.text.drain(..from);
        }
        if finished {
            own.status = match own.session.take().map(|s| s.result.join()) {
                Some(Ok(Err(e))) => e,
                Some(Err(_)) => "Interne fout in de kern".into(),
                _ => "Klaar".into(),
            };
        }
    }

    fn session_view(&mut self, ui: &mut egui::Ui) {
        let Some(own) = &self.session else { return };
        ui.label(RichText::new(&own.name).size(26.0).strong());
        ui.label(RichText::new(&own.status).color(if own.session.is_some() { MUTED } else { WARN }));
        ui.add_space(10.0);
        let close = ui.button("Terug (B)").clicked();
        ui.add_space(10.0);
        egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            ui.label(RichText::new(&own.text).monospace().size(16.0));
        });
        if close {
            self.close_session();
        }
    }

    fn poll_game(&mut self, ctx: &egui::Context) {
        let Some(running) = &mut self.running else { return };
        match running.child.try_wait() {
            Ok(None) => ctx.request_repaint_after(Duration::from_millis(500)),
            result => {
                let quick = running.since.elapsed() < Duration::from_secs(10);
                match result {
                    Ok(Some(status)) if !status.success() && quick => {
                        self.message = Some(format!(
                            "{} stopte meteen ({status}).\nDetails staan in {}",
                            running.name,
                            launch::log_path().display()
                        ));
                    }
                    Err(e) => self.message = Some(format!("Kan de game niet volgen: {e}")),
                    _ => {}
                }
                self.running = None;
                self.paused.store(false, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    fn pick_root(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().set_directory(&self.config.root).pick_folder() {
            self.config.root = dir;
            self.save();
            self.rescan();
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.label(RichText::new("Emulator").size(26.0).strong());
        ui.add_space(10.0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, system) in SYSTEMS.iter().enumerate() {
                let count = self.shelves.get(system.id).map_or(0, |s| s.games.len());
                let selected = i == self.system;
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                let [r, g, b] = system.color;
                let painter = ui.painter();
                if selected || response.hovered() {
                    painter.rect_filled(rect, CornerRadius::same(8), CARD);
                }
                if selected {
                    let bar = egui::Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(4.0, 28.0));
                    painter.rect_filled(bar, CornerRadius::same(2), Color32::from_rgb(r, g, b));
                }
                let color = if selected || count > 0 { TEXT } else { MUTED };
                painter.text(rect.left_center() + vec2(16.0, 0.0), Align2::LEFT_CENTER, system.name, FontId::proportional(17.0), color);
                if count > 0 {
                    painter.text(rect.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, count, FontId::proportional(15.0), MUTED);
                }
                if selected && self.scroll_to_selection {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    self.select_system(i);
                }
            }
        });
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            for (key, text) in [("A", "Spelen"), ("X", "Andere engine"), ("Y", "Vernieuwen"), ("LB/RB", "Console"), ("Start", "Afsluiten")] {
                ui.label(RichText::new(key).strong());
                ui.label(RichText::new(text).color(MUTED));
                ui.add_space(12.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Afsluiten").clicked() {
                    self.confirm_quit = true;
                }
                if ui.button("Map kiezen").clicked() {
                    self.pick_root();
                }
            });
        });
    }

    fn main_area(&mut self, ui: &mut egui::Ui) {
        let system = self.current();
        let selected = self.games().get(self.game).cloned();
        let choice = match &selected {
            Some(game) => launch::choose(&self.config, system, game, &self.installed),
            None => engine::choices(system, &self.installed).into_iter().next(),
        };
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(system.name).size(26.0).strong());
            if launch::own_core(system) {
                ui.label(RichText::new("eigen kern, in ontwikkeling").color(MUTED));
            }
            if let Some(engine) = choice.as_ref().and_then(|c| engine::get(c.engine)) {
                ui.label(RichText::new(format!("via {}", engine.name)).color(MUTED));
            }
        });
        let problem = match &selected {
            Some(game) => launch::problem(system, game, choice.as_ref(), &self.installed),
            None if launch::own_core(system) => None,
            None => choice.is_none().then(|| engine::missing_text(system, &self.installed)),
        };
        if let Some(problem) = problem {
            ui.label(RichText::new(problem).color(WARN));
        }
        if let Some(shelf) = self.shelves.get(system.id) {
            if !shelf.addons.is_empty() {
                let text = format!("{} updates/DLC gevonden", shelf.addons.len());
                ui.label(RichText::new(text).color(MUTED));
            }
            if shelf.compressed > 0 {
                let text = format!("{} gecomprimeerde bestanden (.nsz/.xcz) overgeslagen", shelf.compressed);
                ui.label(RichText::new(text).color(WARN));
            }
        }
        ui.add_space(10.0);

        if self.games().is_empty() {
            ui.add_space(ui.available_height() * 0.25);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new("Nog geen games").size(22.0).strong());
                ui.label(RichText::new("Zet je eigen back-ups in deze map en kies Vernieuwen:").color(MUTED));
                ui.label(self.config.games_dir().join(system.id).display().to_string());
                ui.label(RichText::new(format!("Bestanden: .{}", system.extensions.join(", ."))).color(MUTED));
                if !system.needs.is_empty() {
                    ui.label(RichText::new(format!("Zelf aanleveren: {}", system.needs)).color(MUTED));
                }
                ui.add_space(10.0);
                if ui.button("Vernieuwen").clicked() {
                    self.rescan();
                }
            });
            return;
        }

        let count = self.games().len();
        let mut clicked = None;
        let mut area = egui::ScrollArea::vertical().auto_shrink(false).id_salt(system.id);
        if self.scroll_to_selection {
            // Houd de keuze in het midden; bij korte lijsten begrenst egui dit zelf.
            let offset = self.game as f32 * ROW - ui.available_height() / 2.0 + ROW / 2.0;
            area = area.vertical_scroll_offset(offset.clamp(0.0, (count as f32 * ROW - ui.available_height()).max(0.0)));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        area.show_rows(ui, ROW, count, |ui, rows| {
            for i in rows {
                let game = &self.games()[i];
                let (outer, response) = ui.allocate_exact_size(vec2(ui.available_width() - 14.0, ROW), Sense::click());
                let rect = outer.shrink2(vec2(2.0, 4.0));
                let [r, g, b] = system.color;
                let accent = Color32::from_rgb(r, g, b);
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(10), if response.hovered() { CARD.gamma_multiply(1.3) } else { CARD });
                if i == self.game {
                    painter.rect_stroke(rect, CornerRadius::same(10), Stroke::new(3.0, accent), egui::StrokeKind::Inside);
                }
                let badge = egui::Rect::from_center_size(rect.left_center() + vec2(32.0, 0.0), vec2(36.0, 36.0));
                painter.rect_filled(badge, CornerRadius::same(8), accent);
                let initial = game.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                painter.text(badge.center(), Align2::CENTER_CENTER, initial, FontId::proportional(20.0), Color32::WHITE);
                let clip = rect.shrink2(vec2(10.0, 0.0));
                painter.with_clip_rect(clip.intersect(ui.clip_rect())).text(
                    rect.left_center() + vec2(66.0, 0.0),
                    Align2::LEFT_CENTER,
                    &game.name,
                    FontId::proportional(19.0),
                    TEXT,
                );
                if response.clicked() {
                    clicked = Some(i);
                }
            }
        });
        self.scroll_to_selection = false;
        if let Some(i) = clicked {
            // Eerste tik kiest, tweede tik start: voorkomt per ongeluk starten op een touchscreen.
            if self.game == i {
                self.launch(ui.ctx());
            } else {
                self.game = i;
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.confirm_quit {
            egui::Modal::new(egui::Id::unique("quit")).show(ctx, |ui| {
                ui.label(RichText::new("Programma afsluiten?").size(20.0));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Afsluiten (A)").clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if ui.button("Terug (B)").clicked() {
                        self.confirm_quit = false;
                    }
                });
            });
        } else if let Some(text) = self.message.clone() {
            egui::Modal::new(egui::Id::unique("message")).show(ctx, |ui| {
                ui.set_max_width(520.0);
                ui.label(text);
                ui.add_space(10.0);
                if ui.button("Oké (A)").clicked() {
                    self.message = None;
                }
            });
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_game(ctx);
        self.poll_session();
        if self.session.as_ref().is_some_and(|s| s.session.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut actions: Vec<Action> = self.pad.try_iter().collect();
        const KEYS: [(Key, Action); 11] = [
            (Key::ArrowUp, Action::Up),
            (Key::ArrowDown, Action::Down),
            (Key::ArrowLeft, Action::PrevSystem),
            (Key::ArrowRight, Action::NextSystem),
            (Key::PageUp, Action::PrevSystem),
            (Key::PageDown, Action::NextSystem),
            (Key::Enter, Action::Accept),
            (Key::Backspace, Action::Back),
            (Key::F5, Action::Rescan),
            (Key::E, Action::SwitchEngine),
            (Key::Escape, Action::Menu),
        ];
        ctx.input(|i| actions.extend(KEYS.iter().filter(|(k, _)| i.key_pressed(*k)).map(|(_, a)| *a)));
        for action in actions {
            if self.running.is_none() {
                self.act(action, ctx);
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(running) = &self.running {
            let text = format!("{} wordt gespeeld", running.name);
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(text).size(24.0)));
            });
            return;
        }
        if self.session.is_some() {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(24)).show(ui, |ui| self.session_view(ui));
            return;
        }
        let side = egui::Frame::new().fill(SIDE).inner_margin(12);
        egui::Panel::bottom("footer").exact_size(56.0).frame(side).show(ui, |ui| self.footer(ui));
        egui::Panel::left("systems").exact_size(240.0).resizable(false).frame(side).show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(16)).show(ui, |ui| self.main_area(ui));
        self.dialogs(&ui.ctx().clone());
    }
}
