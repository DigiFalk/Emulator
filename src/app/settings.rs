//! Het instellingenmenu. Alles is met controller, toetsenbord en aanraking te bedienen.

use super::buttons::{self, button as pad_button, Mark};
use super::{title_font, App};
use crate::config::{Config, Folder};
use crate::device::{self, Level};
use crate::firmware::Status;
use crate::gamepad::{Action, BUTTONS};
use eframe::egui::{self, vec2, Align, Align2, CornerRadius, FontId, Key, Layout, RichText, Sense};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

const CAPTURE_TIME: Duration = Duration::from_secs(8);

/// Standaardtoetsen, in de volgorde van `BUTTONS`.
const KEYBOARD: [Key; 16] = [
    Key::X,
    Key::Z,
    Key::S,
    Key::A,
    Key::Q,
    Key::W,
    Key::Num1,
    Key::Num2,
    Key::Enter,
    Key::Backspace,
    Key::F,
    Key::G,
    Key::ArrowUp,
    Key::ArrowDown,
    Key::ArrowLeft,
    Key::ArrowRight,
];

fn keyboard(config: &Config) -> [Key; 16] {
    std::array::from_fn(|i| config.keyboard.get(BUTTONS[i].1).and_then(|k| Key::from_name(k)).unwrap_or(KEYBOARD[i]))
}

/// Welke toets welke Switch-knop indrukt.
pub fn game_keys(config: &Config) -> [(Key, u64); 16] {
    let keys = keyboard(config);
    std::array::from_fn(|i| (keys[i], BUTTONS[i].0))
}

/// Zet `key` op een Switch-knop; had een andere knop die toets, dan ruilen ze.
fn assign_key(config: &mut Config, target: usize, key: Key) {
    let mut keys = keyboard(config);
    if let Some(other) = keys.iter().position(|k| *k == key) {
        keys[other] = keys[target];
    }
    keys[target] = key;
    config.keyboard = (0..16).filter(|i| keys[*i] != KEYBOARD[*i]).map(|i| (BUTTONS[i].1.into(), keys[i].name().into())).collect();
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Main,
    Device,
    Folders,
    Switch,
    Pad,
    Keyboard,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Main => "Instellingen",
            Page::Device => "Dit apparaat",
            Page::Folders => "Mappen met games",
            Page::Switch => "Switch: keys en firmware",
            Page::Pad => "Controllerknoppen",
            Page::Keyboard => "Toetsenbord",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Row {
    Open(Page),
    Fullscreen,
    Fps,
    Upscale,
    Volume,
    Look,
    View,
    Covers,
    Measure,
    /// Hoeveelste console uit het overzicht.
    Console(usize),
    Root,
    Folder(usize),
    AddFolder,
    Keys,
    FirmwareZip,
    FirmwareFolder,
    Button(usize),
    ResetButtons,
}

pub struct Settings {
    page: Page,
    row: usize,
    /// Uit zichzelf geopend bij de eerste start: terug gaat dan naar de games.
    first: bool,
    /// We wachten op een knop of toets voor deze Switch-knop, tot dit moment.
    waiting: Option<(usize, Instant)>,
    /// Wat er aan keys en firmware is; wordt op de achtergrond bekeken.
    status: Option<Status>,
    checking: Option<Receiver<Status>>,
}

impl App {
    pub(super) fn open_settings(&mut self) {
        self.settings = Some(Settings { page: Page::Main, row: 0, first: false, waiting: None, status: None, checking: None });
        self.scroll_to_selection = true;
    }

    pub(super) fn show_device(&mut self) {
        self.open_settings();
        if let Some(settings) = &mut self.settings {
            (settings.page, settings.first) = (Page::Device, true);
        }
    }

    fn rows(&self, page: Page) -> Vec<Row> {
        match page {
            Page::Main => vec![Row::Open(Page::Device), Row::Fullscreen, Row::Fps, Row::Upscale, Row::Volume, Row::Look, Row::View, Row::Covers, Row::Open(Page::Folders), Row::Open(Page::Switch), Row::Open(Page::Pad), Row::Open(Page::Keyboard)],
            Page::Device if self.measuring.is_some() || self.config.device.is_none() => Vec::new(),
            Page::Device => (0..crate::systems::SYSTEMS.len()).map(Row::Console).chain([Row::Measure]).collect(),
            Page::Folders => {
                let folders = (0..self.config.folders.len()).map(Row::Folder);
                std::iter::once(Row::Root).chain(folders).chain([Row::AddFolder]).collect()
            }
            Page::Switch => vec![Row::Keys, Row::FirmwareZip, Row::FirmwareFolder],
            Page::Pad if self.controllers.active.lock().unwrap().is_none() => Vec::new(),
            Page::Pad | Page::Keyboard => (0..BUTTONS.len()).map(Row::Button).chain([Row::ResetButtons]).collect(),
        }
    }

    /// Eén stap terug: van een onderdeel naar het menu, van het menu naar de games.
    fn settings_back(&mut self) {
        let menu = self.rows(Page::Main);
        match &mut self.settings {
            Some(settings) if settings.page != Page::Main && !settings.first => {
                settings.row = menu.iter().position(|r| *r == Row::Open(settings.page)).unwrap_or(0);
                settings.page = Page::Main;
            }
            _ => self.settings = None,
        }
        self.scroll_to_selection = true;
    }

    pub(super) fn act_settings(&mut self, action: Action, ctx: &egui::Context) {
        let Some((page, waiting)) = self.settings.as_ref().map(|s| (s.page, s.waiting)) else { return };
        if let Some((target, _)) = waiting {
            if let (Action::Captured(code), Page::Pad) = (action, page) {
                self.stop_waiting();
                self.set_button(target, Some(code));
            }
            return;
        }
        let rows = self.rows(page);
        let Some(settings) = &mut self.settings else { return };
        settings.row = settings.row.min(rows.len().saturating_sub(1));
        let row = rows.get(settings.row).copied();
        match (action, row) {
            (Action::Up, _) => settings.row = settings.row.saturating_sub(1),
            (Action::Down, _) => settings.row = (settings.row + 1).min(rows.len().saturating_sub(1)),
            (Action::Accept, Some(row)) => self.change(row, ctx),
            (Action::SwitchEngine, Some(row)) => self.remove(row, ctx),
            (Action::Back | Action::Settings | Action::Menu, _) => self.settings_back(),
            _ => {}
        }
        self.scroll_to_selection = true;
    }

    fn change(&mut self, row: Row, ctx: &egui::Context) {
        match row {
            Row::Open(page) => {
                if let Some(settings) = &mut self.settings {
                    (settings.page, settings.row) = (page, 0);
                }
                if page == Page::Switch {
                    self.check_switch_files(ctx);
                }
            }
            Row::Measure => self.measure(ctx),
            Row::Console(_) => {}
            Row::Fullscreen => self.toggle_fullscreen(ctx),
            Row::Fps => {
                self.config.fps = if self.config.fps >= 60 { 30 } else { 60 };
                self.save();
            }
            Row::Upscale => {
                self.config.upscale ^= true;
                self.save();
            }
            Row::Volume => {
                self.config.volume = if self.config.volume == 0 { 100 } else { self.config.volume.saturating_sub(20) };
                self.save();
            }
            Row::Look => {
                self.config.look = self.config.look.next();
                ctx.set_theme(self.config.look.preference());
                self.save();
            }
            Row::View => {
                let chosen = self.selected().map(|(_, g)| g.path);
                self.config.carousel ^= true;
                self.select_path(chosen);
                self.save();
            }
            Row::Covers => {
                self.config.online_covers ^= true;
                self.covers.online.store(self.config.online_covers, Ordering::Relaxed);
                self.covers.retry();
                self.save();
            }
            Row::Root => self.pick_root(ctx),
            Row::Folder(i) => {
                let copy = &mut self.config.folders[i].copy_first;
                *copy = match copy {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                self.save();
                self.rescan(ctx);
            }
            Row::AddFolder => {
                let Some(path) = rfd::FileDialog::new().set_title("Map met games").pick_folder() else { return };
                if self.config.game_folders().iter().all(|f| f.path != path) {
                    self.config.folders.push(Folder { path, copy_first: None });
                    self.save();
                    self.rescan(ctx);
                }
            }
            Row::Keys => {
                let dialog = rfd::FileDialog::new().set_title("Kies je eigen prod.keys").add_filter("Keys", &["keys", "txt"]);
                if let Some(path) = dialog.pick_file() {
                    self.message = Some(self.config.switch_store().import_keys(&path).unwrap_or_else(|e| e));
                    self.check_switch_files(ctx);
                }
            }
            Row::FirmwareZip => {
                let dialog = rfd::FileDialog::new().set_title("Kies het zipbestand met je firmware").add_filter("Zip", &["zip"]);
                if let Some(path) = dialog.pick_file() {
                    self.import_firmware(path);
                }
            }
            Row::FirmwareFolder => {
                if let Some(path) = rfd::FileDialog::new().set_title("Kies de map met je firmware").pick_folder() {
                    self.import_firmware(path);
                }
            }
            Row::Button(i) => {
                if let Some(settings) = &mut self.settings {
                    settings.waiting = Some((i, Instant::now() + CAPTURE_TIME));
                    self.controllers.capture.store(settings.page == Page::Pad, Ordering::Relaxed);
                }
            }
            Row::ResetButtons => {
                if self.settings.as_ref().is_some_and(|s| s.page == Page::Keyboard) {
                    self.config.keyboard.clear();
                    self.save();
                } else {
                    self.set_button(0, None);
                }
            }
        }
    }

    /// Haalt een map uit de lijst; de bestanden zelf blijven staan.
    fn remove(&mut self, row: Row, ctx: &egui::Context) {
        if let Row::Folder(i) = row {
            self.config.folders.remove(i);
            self.save();
            self.rescan(ctx);
        }
    }

    fn stop_waiting(&mut self) {
        if let Some(settings) = &mut self.settings {
            settings.waiting = None;
        }
        self.controllers.capture.store(false, Ordering::Relaxed);
    }

    /// Past de indeling van de laatst gebruikte controller aan; zonder code terug naar standaard.
    fn set_button(&mut self, target: usize, code: Option<u32>) {
        let Some(info) = self.controllers.active.lock().unwrap().clone() else { return };
        let mut layout = self.config.buttons.remove(&info.key).unwrap_or_default();
        match code {
            Some(code) => info.assign(&mut layout, target, code),
            None => layout.clear(),
        }
        if !layout.is_empty() {
            self.config.buttons.insert(info.key, layout);
        }
        *self.controllers.layouts.lock().unwrap() = self.config.buttons.clone();
        self.save();
    }

    /// Vangt de toets op waar het toetsenbordscherm om vroeg. Geeft aan of de toetsen van dit
    /// moment daarvoor bedoeld waren, zodat ze niet ook nog iets in het menu doen.
    pub(super) fn capture_key(&mut self, ctx: &egui::Context) -> bool {
        let Some((target, _)) = self.settings.as_ref().filter(|s| s.page == Page::Keyboard).and_then(|s| s.waiting) else { return false };
        let pressed = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, repeat: false, .. } => Some(*key),
                _ => None,
            })
        });
        match pressed {
            // Escape sluit een spel af, F1 toont de knoppen, F2 kopieert het verslag en F11 wisselt het beeld; die blijven vrij.
            Some(Key::Escape | Key::F1 | Key::F2 | Key::F11) => self.stop_waiting(),
            Some(key) => {
                self.stop_waiting();
                assign_key(&mut self.config, target, key);
                self.save();
            }
            None => {}
        }
        true
    }

    /// Wisselt tussen volledig scherm en een venster met titelbalk, waarbij de taakbalk zichtbaar is.
    pub(super) fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        let full = !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(full));
        if !full {
            ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        self.config.fullscreen = full;
        self.save();
    }

    fn check_switch_files(&mut self, ctx: &egui::Context) {
        let Some(settings) = &mut self.settings else { return };
        let (tx, rx) = channel();
        let (store, ctx) = (self.config.switch_store(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(store.status());
            ctx.request_repaint();
        });
        settings.checking = Some(rx);
    }

    fn import_firmware(&mut self, path: PathBuf) {
        self.importing = Some(self.config.switch_store().import_firmware(path));
    }

    pub(super) fn poll_import(&mut self, ctx: &egui::Context) {
        if let Some(import) = self.importing.take_if(|i| i.result.is_finished()) {
            let result = import.result.join().unwrap_or_else(|_| Err("Interne fout bij het toevoegen".into()));
            self.message = Some(result.unwrap_or_else(|e| e));
            self.check_switch_files(ctx);
        } else if self.importing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(settings) = &mut self.settings {
            if let Some(status) = settings.checking.as_ref().and_then(|rx| rx.try_recv().ok()) {
                settings.status = Some(status);
                settings.checking = None;
            }
        }
    }

    fn help(&self, page: Page) -> String {
        match page {
            Page::Main => String::new(),
            Page::Device => {
                let text = self.device.summary(self.config.device.as_ref().filter(|_| self.measuring.is_none()));
                if self.measuring.is_some() { format!("{text}\nEven meten hoe snel dit apparaat is…") } else { text }
            }
            Page::Folders => "Eigen schijf, SD-kaart, netwerk of cloud. Games op een snel netwerk speelt HRG rechtstreeks. Kies een map om dat aan te passen.".into(),
            Page::Switch => "Gebruik keys en firmware van je eigen Switch. Alles blijft op dit apparaat.\n\
                Let op: onze kern kan je eigen spellen openen, maar de meeste zullen nog niet ver komen."
                .into(),
            Page::Pad => match &*self.controllers.active.lock().unwrap() {
                Some(info) => format!("{}: kies een Switch-knop en druk daarna op de knop die je wilt gebruiken.", info.name),
                None => "Geen controller gevonden. Sluit er een aan of druk op een knop.".into(),
            },
            Page::Keyboard => "Kies een Switch-knop en druk daarna op de toets die je wilt gebruiken.".into(),
        }
    }

    pub(super) fn settings_view(&mut self, ui: &mut egui::Ui) {
        if self.settings.as_ref().and_then(|s| s.waiting).is_some_and(|(_, until)| Instant::now() >= until) {
            self.stop_waiting();
        }
        let Some(page) = self.settings.as_ref().map(|s| s.page) else { return };
        let (rows, help) = (self.rows(page), self.help(page));
        let (back, remove) = (self.hint(buttons::EAST), self.hint(buttons::WEST));
        let Some(settings) = &mut self.settings else { return };
        settings.row = settings.row.min(rows.len().saturating_sub(1));
        let look = self.look;
        let (selected, waiting) = (settings.row, settings.waiting);
        let info = self.controllers.active.lock().unwrap().clone();
        let codes = info.as_ref().map(|i| i.codes(self.config.buttons.get(&i.key)));
        let keys = keyboard(&self.config);
        let full = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let consoles = self.config.device.as_ref().map(|m| device::overview(&self.device, m)).unwrap_or_default();
        let state = |pick: fn(&Status) -> &Result<String, String>| match &settings.status {
            Some(status) => match pick(status) {
                Ok(text) => text.clone(),
                Err(text) => text.clone(),
            },
            None => "controleren…".into(),
        };
        let (mut clicked, mut removed, mut close) = (None, None, false);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let title = if page == Page::Device { &self.device.name } else { page.title() };
            ui.label(RichText::new(title).font(title_font(26.0)).color(look.title));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| close = pad_button(ui, "Terug", &back, look).clicked());
        });
        if !help.is_empty() {
            ui.label(RichText::new(help).color(look.muted));
        }
        ui.add_space(8.0);
        egui::ScrollArea::vertical().id_salt(page.title()).auto_shrink(false).show(ui, |ui| {
            for (i, row) in rows.iter().enumerate() {
                let (title, value): (String, String) = match *row {
                    Row::Open(Page::Device) => (Page::Device.title().into(), format!("{}  ›", self.device.name)),
                    Row::Measure => ("Opnieuw meten".into(), String::new()),
                    Row::Console(c) => consoles.get(c).map_or_else(Default::default, |(s, v)| (s.name.into(), v.text())),
                    Row::Open(page) => (page.title().into(), "›".into()),
                    Row::Fullscreen => ("Beeld (F11)".into(), if full { "volledig scherm" } else { "venster met taakbalk" }.into()),
                    Row::Fps => ("Beelden per seconde (Switch)".into(), if self.config.fps >= 60 { "hooguit 60" } else { "30, in een vast ritme" }.into()),
                    Row::Upscale => ("Opschalen (oude consoles)".into(), if self.config.upscale { "aan: gladde schuine lijnen" } else { "uit: originele beeldpunten" }.into()),
                    Row::Volume => ("Geluid (oude consoles)".into(), if self.config.volume == 0 { "uit".into() } else { format!("{}%", self.config.volume) }),
                    Row::Look => ("Uitstraling".into(), self.config.look.name().into()),
                    Row::View => ("Weergave van games".into(), if self.config.carousel { "3D-hoesjes" } else { "tegels" }.into()),
                    Row::Covers => ("Covers van internet".into(), if self.config.online_covers { "aan" } else { "uit" }.into()),
                    Row::Root => ("Hoofdmap".into(), self.config.root.display().to_string()),
                    Row::Folder(f) => {
                        let folder = &self.config.folders[f];
                        let copy = match folder.copy_first {
                            None => "eerst kopiëren: alleen als het netwerk te traag is",
                            Some(true) => "eerst kopiëren: altijd",
                            Some(false) => "eerst kopiëren: nooit",
                        };
                        (folder.path.display().to_string(), copy.into())
                    }
                    Row::AddFolder => ("+ Map toevoegen".into(), String::new()),
                    Row::Keys => ("Keys (prod.keys) kiezen".into(), state(|s| &s.keys)),
                    Row::FirmwareZip => ("Firmware kiezen: zipbestand".into(), state(|s| &s.firmware)),
                    Row::FirmwareFolder => ("Firmware kiezen: map".into(), String::new()),
                    Row::Button(b) => {
                        let value = match (waiting, page) {
                            (Some((w, _)), Page::Keyboard) if w == b => "druk nu op een toets…".into(),
                            (Some((w, _)), _) if w == b => "druk nu op een knop…".into(),
                            (_, Page::Keyboard) => keys[b].name().into(),
                            _ => info.as_ref().zip(codes).map_or(String::new(), |(info, codes)| info.describe(codes[b])),
                        };
                        (BUTTONS[b].1.into(), value)
                    }
                    Row::ResetButtons => ("Standaard terugzetten".into(), String::new()),
                };
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width() - 14.0, 44.0), Sense::click());
                let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                painter.rect_filled(rect, CornerRadius::same(8), if i == selected || response.hovered() { look.lift } else { look.card });
                if i == selected {
                    let bar = egui::Rect::from_min_size(rect.min + vec2(0.0, 8.0), vec2(4.0, rect.height() - 16.0));
                    painter.rect_filled(bar, CornerRadius::same(2), look.gold);
                }
                let mut right = rect.right_center() - vec2(14.0, 0.0);
                if matches!(row, Row::Folder(_)) {
                    let button = egui::Rect::from_center_size(rect.right_center() - vec2(89.0, 0.0), vec2(170.0, 40.0));
                    let inside = egui::UiBuilder::new().max_rect(button).layout(Layout::right_to_left(Align::Center));
                    if pad_button(&mut ui.new_child(inside), "Weghalen", &remove, look).clicked() {
                        removed = Some(*row);
                    }
                    right.x = button.left() - 14.0;
                }
                if let (Row::Button(b), Page::Pad, None) = (row, page, waiting) {
                    let place = info.as_ref().zip(codes).and_then(|(info, codes)| Some((info.kind, info.place(codes[*b]?)?)));
                    if let Some((kind, place)) = place {
                        let mark = Mark::of(Some(kind), place);
                        right.x -= mark.width(&painter, 28.0);
                        mark.paint(&painter, right, 28.0, look);
                        right.x -= 12.0;
                    }
                }
                let name = painter.text(rect.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, title, FontId::proportional(17.0), look.text);
                let color = match row {
                    Row::Console(c) => match consoles.get(*c).map(|(_, v)| v.level) {
                        Some(Level::Good) => look.title,
                        Some(Level::Impossible) => look.warn,
                        _ => look.muted,
                    },
                    _ => look.muted,
                };
                // Past een reden niet naast de naam, dan korten we hem in.
                let mut job = egui::text::LayoutJob::simple_singleline(value, FontId::proportional(16.0), color);
                job.wrap = egui::text::TextWrapping::truncate_at_width((right.x - name.right() - 20.0).max(0.0));
                let value = painter.layout_job(job);
                painter.galley(right - vec2(value.size().x, value.size().y / 2.0), value, color);
                if i == selected && self.scroll_to_selection {
                    response.scroll_to_me(Some(Align::Center));
                }
                if response.clicked() {
                    clicked = Some((i, *row));
                }
            }
        });
        self.scroll_to_selection = false;
        if waiting.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
            return;
        }
        let ctx = ui.ctx().clone();
        if let Some(row) = removed {
            self.remove(row, &ctx);
        } else if let Some((i, row)) = clicked {
            settings.row = i;
            self.change(row, &ctx);
        }
        if close {
            self.settings_back();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_swap_and_defaults_are_not_saved() {
        let mut config = Config::default();
        assign_key(&mut config, 0, Key::Z); // A op de toets van B
        assert_eq!(keyboard(&config)[..2], [Key::Z, Key::X]);
        assign_key(&mut config, 0, Key::Space);
        assert_eq!(keyboard(&config)[..2], [Key::Space, Key::X]);
        let text = toml::to_string(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        assign_key(&mut config, 0, Key::X);
        assign_key(&mut config, 1, Key::Z);
        assert!(config.keyboard.is_empty(), "{:?}", config.keyboard);
    }
}
