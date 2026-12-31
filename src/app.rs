use crate::config::{Config, Folder};
use crate::engine::{self, Installed};
use crate::gamepad::{self, Action, BUTTONS};
use crate::launch;
use crate::library::{self, Game, Shelves};
use crate::nx::display::{HEIGHT, WIDTH};
use crate::nx::input::button;
use crate::storage;
use crate::systems::{System, SYSTEMS};
use eframe::egui::{self, vec2, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, RichText, Sense, Stroke};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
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
    picture: Option<egui::TextureHandle>,
    /// Waar het beeld op het scherm staat, voor aanraking.
    area: egui::Rect,
}

/// Game die eerst van het netwerk of uit de cloud komt.
struct Copying {
    game: Game,
    copy: storage::Copy,
}

/// Regel in het instellingenscherm.
#[derive(Clone, Copy, PartialEq)]
enum Row {
    Root,
    Folder(usize),
    AddFolder,
    Button(usize),
    ResetButtons,
}

struct Settings {
    row: usize,
    /// We wachten op een knop voor deze Switch-knop, tot dit moment.
    waiting: Option<(usize, Instant)>,
}

/// Toetsen voor wie zonder controller speelt.
const GAME_KEYS: [(Key, u64); 16] = [
    (Key::X, button::A),
    (Key::Z, button::B),
    (Key::S, button::X),
    (Key::A, button::Y),
    (Key::Q, button::L),
    (Key::W, button::R),
    (Key::Num1, button::ZL),
    (Key::Num2, button::ZR),
    (Key::Enter, button::PLUS),
    (Key::Backspace, button::MINUS),
    (Key::F, button::STICK_L),
    (Key::G, button::STICK_R),
    (Key::ArrowLeft, button::LEFT),
    (Key::ArrowUp, button::UP),
    (Key::ArrowRight, button::RIGHT),
    (Key::ArrowDown, button::DOWN),
];
/// Samen ingedrukt: terug naar de spellenlijst.
const LEAVE: u64 = button::PLUS | button::MINUS;

const CAPTURE_TIME: Duration = Duration::from_secs(8);
const MAX_TEXT: usize = 64 * 1024;

pub struct App {
    config: Config,
    config_path: PathBuf,
    shelves: Shelves,
    /// Vondsten per map; een trage netwerkschijf houdt de andere mappen niet op.
    found: BTreeMap<PathBuf, Shelves>,
    scan: Option<Receiver<(PathBuf, Shelves)>>,
    copying: Option<Copying>,
    settings: Option<Settings>,
    /// Wat er mis is met de gekozen game; het bestand lezen we daarvoor maar één keer.
    problem: Option<(PathBuf, Option<String>)>,
    installed: Installed,
    system: usize,
    game: usize,
    scroll_to_selection: bool,
    running: Option<Running>,
    session: Option<Own>,
    message: Option<String>,
    confirm_quit: bool,
    /// Tot dit moment horen knoppen nog bij het spel dat net is gesloten.
    ignore_until: Option<Instant>,
    controllers: Arc<gamepad::Shared>,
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
        let controllers = Arc::new(gamepad::Shared::default());
        *controllers.layouts.lock().unwrap() = config.buttons.clone();
        let ctx = cc.egui_ctx.clone();
        let pad = gamepad::listen(controllers.clone(), move || ctx.request_repaint());
        let mut app = Self {
            config,
            config_path,
            shelves: Shelves::new(),
            found: BTreeMap::new(),
            scan: None,
            copying: None,
            settings: None,
            problem: None,
            installed: Installed::new(),
            system: 0,
            game: 0,
            scroll_to_selection: false,
            running: None,
            session: None,
            message: None,
            confirm_quit: false,
            ignore_until: None,
            controllers,
            pad,
        };
        app.rescan(&cc.egui_ctx);
        app
    }

    /// Zoekt op de achtergrond, één thread per map.
    fn rescan(&mut self, ctx: &egui::Context) {
        if let Err(e) = self.config.create_folders() {
            self.message = Some(format!("Kan mappen niet maken in {}: {e}", self.config.root.display()));
        }
        self.installed = engine::detect(&self.config);
        self.problem = None;
        let (tx, rx) = channel();
        let folders = self.config.game_folders();
        // Oude vondsten blijven staan tot dezelfde map opnieuw is doorzocht.
        self.found.retain(|path, _| folders.iter().any(|f| f.path == *path));
        for folder in folders {
            let (tx, ctx) = (tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send((folder.path.clone(), library::scan_folder(&folder)));
                drop(tx);
                ctx.request_repaint();
            });
        }
        self.scan = Some(rx);
    }

    fn poll_scan(&mut self) {
        let Some(scan) = &self.scan else { return };
        let mut news = false;
        loop {
            match scan.try_recv() {
                Ok((path, shelves)) => {
                    self.found.insert(path, shelves);
                    news = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.scan = None;
                    news = true;
                    break;
                }
            }
        }
        if news {
            let chosen = self.games().get(self.game).map(|g| g.path.clone());
            self.shelves = library::merge(self.found.values().cloned());
            let games = self.games();
            self.game = games.iter().position(|g| Some(&g.path) == chosen.as_ref()).unwrap_or(self.game.min(games.len().saturating_sub(1)));
        }
    }

    fn game_problem(&mut self, game: &Game) -> Option<String> {
        if self.problem.as_ref().is_none_or(|(path, _)| *path != game.path) {
            let system = self.current();
            let choice = launch::choose(&self.config, system, game, &self.installed);
            self.problem = Some((game.path.clone(), launch::problem(system, game, choice.as_ref(), &self.installed)));
        }
        self.problem.as_ref().and_then(|(_, p)| p.clone())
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
        let Some(game) = self.games().get(self.game).cloned() else { return };
        if game.copy_first || storage::online_only(&game.path) {
            let copy = storage::start_copy(game.path.clone(), Config::cache_dir(), self.config.cache_gb << 30);
            self.copying = Some(Copying { game, copy });
            return;
        }
        let path = game.path.clone();
        self.start(game, &path, ctx);
    }

    fn poll_copy(&mut self, ctx: &egui::Context) {
        let Some(Copying { game, copy }) = self.copying.take_if(|c| c.copy.result.is_finished()) else {
            if self.copying.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            return;
        };
        let stopped = copy.stop.load(Ordering::Relaxed);
        match copy.result.join() {
            _ if stopped => {}
            Ok(Ok(path)) => self.start(game, &path, ctx),
            Ok(Err(e)) => self.message = Some(e),
            Err(_) => self.message = Some("Interne fout bij het kopiëren".into()),
        }
    }

    /// `path` is het bestand zelf of de kopie op de eigen schijf.
    fn start(&mut self, game: Game, path: &Path, ctx: &egui::Context) {
        let system = self.current();
        if launch::own_core(system) {
            let ctx = ctx.clone();
            match launch::start_own(path, self.config.switch_sd_dir(), move || ctx.request_repaint()) {
                Ok(session) => {
                    self.session = Some(Own {
                        name: game.name,
                        session: Some(session),
                        text: String::new(),
                        status: "Bezig…".into(),
                        picture: None,
                        area: egui::Rect::NOTHING,
                    });
                }
                Err(e) => self.message = Some(e),
            }
            return;
        }
        let Some(choice) = launch::choose(&self.config, system, &game, &self.installed) else {
            self.message = Some(engine::missing_text(system, &self.installed));
            return;
        };
        match launch::start(&self.config, &choice, path) {
            Ok(child) => {
                self.controllers.paused.store(true, Ordering::Relaxed);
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
        self.problem = None;
        self.save();
    }

    fn rows(&self) -> Vec<Row> {
        let mut rows = vec![Row::Root];
        rows.extend((0..self.config.folders.len()).map(Row::Folder));
        rows.push(Row::AddFolder);
        if self.controllers.active.lock().unwrap().is_some() {
            rows.extend((0..BUTTONS.len()).map(Row::Button));
            rows.push(Row::ResetButtons);
        }
        rows
    }

    fn open_settings(&mut self) {
        self.settings = Some(Settings { row: 0, waiting: None });
        self.scroll_to_selection = true;
    }

    fn act_settings(&mut self, action: Action, ctx: &egui::Context) {
        let rows = self.rows();
        let Some(settings) = &mut self.settings else { return };
        settings.row = settings.row.min(rows.len() - 1);
        if let Some((target, _)) = settings.waiting {
            if let Action::Captured(code) = action {
                settings.waiting = None;
                self.set_button(target, Some(code));
            }
            return;
        }
        let row = rows[settings.row];
        match action {
            Action::Up => settings.row = settings.row.saturating_sub(1),
            Action::Down => settings.row = (settings.row + 1).min(rows.len() - 1),
            Action::Accept => self.change(row, ctx),
            Action::SwitchEngine => self.remove(row, ctx),
            Action::Back | Action::Settings | Action::Menu => self.settings = None,
            _ => {}
        }
        self.scroll_to_selection = true;
    }

    fn change(&mut self, row: Row, ctx: &egui::Context) {
        match row {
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
            Row::Button(i) => {
                if let Some(settings) = &mut self.settings {
                    settings.waiting = Some((i, Instant::now() + CAPTURE_TIME));
                    self.controllers.capture.store(true, Ordering::Relaxed);
                }
            }
            Row::ResetButtons => self.set_button(0, None),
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

    fn settings_view(&mut self, ui: &mut egui::Ui) {
        let rows = self.rows();
        let Some(settings) = &mut self.settings else { return };
        settings.row = settings.row.min(rows.len() - 1);
        if settings.waiting.is_some_and(|(_, until)| Instant::now() >= until) {
            settings.waiting = None;
            self.controllers.capture.store(false, Ordering::Relaxed);
        }
        let (selected, waiting) = (settings.row, settings.waiting);
        let info = self.controllers.active.lock().unwrap().clone();
        let codes = info.as_ref().map(|i| i.codes(self.config.buttons.get(&i.key)));
        let (mut clicked, mut removed, mut close) = (None, None, false);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Instellingen").size(26.0).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| close = ui.button("Terug (B)").clicked());
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, row) in rows.iter().enumerate() {
                if i == 0 {
                    ui.label(RichText::new("Mappen met games: eigen schijf, SD-kaart, netwerk of cloud").color(MUTED));
                }
                if *row == Row::Button(0) {
                    ui.add_space(14.0);
                    let name = info.as_ref().map_or("", |i| &i.name);
                    ui.label(RichText::new(format!("Knoppen in Switch-games: {name}")).color(MUTED));
                }
                let (title, value) = match row {
                    Row::Root => ("Hoofdmap".into(), self.config.root.display().to_string()),
                    Row::Folder(f) => {
                        let folder = &self.config.folders[*f];
                        let copy = match folder.copy_first {
                            None => "eerst kopiëren: automatisch",
                            Some(true) => "eerst kopiëren: altijd",
                            Some(false) => "eerst kopiëren: nooit",
                        };
                        (folder.path.display().to_string(), copy.into())
                    }
                    Row::AddFolder => ("+ Map toevoegen".into(), String::new()),
                    Row::Button(b) => {
                        let value = match (waiting, &info, &codes) {
                            (Some((w, _)), ..) if w == *b => "druk nu op een knop…".into(),
                            (_, Some(info), Some(codes)) => info.describe(codes[*b]),
                            _ => String::new(),
                        };
                        (BUTTONS[*b].1.into(), value)
                    }
                    Row::ResetButtons => ("Standaardknoppen terugzetten".into(), String::new()),
                };
                let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width() - 14.0, 44.0), Sense::click());
                let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
                painter.rect_filled(rect, CornerRadius::same(8), if response.hovered() { CARD.gamma_multiply(1.3) } else { CARD });
                if i == selected {
                    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(3.0, WARN), egui::StrokeKind::Inside);
                }
                let mut right = rect.right_center() - vec2(14.0, 0.0);
                if matches!(row, Row::Folder(_)) {
                    let button = egui::Rect::from_center_size(rect.right_center() - vec2(86.0, 0.0), vec2(152.0, 34.0));
                    if ui.put(button, egui::Button::new("Weghalen (X)")).clicked() {
                        removed = Some(*row);
                    }
                    right.x = button.left() - 14.0;
                }
                painter.text(rect.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, title, FontId::proportional(17.0), TEXT);
                painter.text(right, Align2::RIGHT_CENTER, value, FontId::proportional(16.0), MUTED);
                if i == selected && self.scroll_to_selection {
                    response.scroll_to_me(Some(Align::Center));
                }
                if response.clicked() {
                    clicked = Some((i, *row));
                }
            }
            if info.is_none() {
                ui.add_space(14.0);
                ui.label(RichText::new("Geen controller gevonden. Zodra er een is, kun je hier de knoppen aanpassen.").color(MUTED));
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
            if let Some(settings) = &mut self.settings {
                settings.row = i;
            }
            self.change(row, &ctx);
        }
        if close {
            self.settings = None;
        }
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        if let Some(copying) = &self.copying {
            if action == Action::Back {
                copying.copy.stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if self.confirm_quit {
            match action {
                Action::Accept => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Action::Back | Action::Menu => self.confirm_quit = false,
                _ => {}
            }
            return;
        }
        if let Some(own) = &self.session {
            // Tijdens het spelen zijn alle knoppen voor het spel; afsluiten gaat in `play`.
            if own.session.is_none() && action == Action::Back {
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
        if self.settings.is_some() {
            return self.act_settings(action, ctx);
        }
        let count = self.games().len();
        match action {
            Action::Up => self.game = self.game.saturating_sub(1),
            Action::Down => self.game = (self.game + 1).min(count.saturating_sub(1)),
            Action::PrevSystem => self.select_system((self.system + SYSTEMS.len() - 1) % SYSTEMS.len()),
            Action::NextSystem => self.select_system((self.system + 1) % SYSTEMS.len()),
            Action::Accept => self.launch(ctx),
            Action::Rescan => self.rescan(ctx),
            Action::SwitchEngine => self.switch_engine(),
            Action::Menu => self.confirm_quit = true,
            Action::Settings => self.open_settings(),
            Action::Back | Action::Captured(_) => {}
        }
        self.scroll_to_selection = true;
    }

    fn close_session(&mut self) {
        self.ignore_until = Some(Instant::now() + Duration::from_millis(300));
        if let Some(session) = self.session.take().and_then(|own| own.session) {
            session.stop.store(true, Ordering::Relaxed);
            let _ = session.result.join();
        }
    }

    /// Geeft knoppen en aanraking door aan het lopende programma en haalt het nieuwste beeld op.
    fn play(&mut self, ctx: &egui::Context) {
        let mut pad = *self.controllers.pad.lock().unwrap();
        let Some(own) = &mut self.session else { return };
        let Some(session) = &own.session else { return };
        let mut leave = false;
        ctx.input(|i| {
            pad.buttons |= GAME_KEYS.iter().filter(|(k, _)| i.key_down(*k)).map(|(_, b)| b).sum::<u64>();
            leave = i.key_pressed(Key::Escape);
            pad.touch = i.pointer.primary_down().then(|| i.pointer.interact_pos()).flatten().filter(|p| own.area.contains(*p)).map(|p| {
                let at = (p - own.area.min) / own.area.size();
                [(at.x * WIDTH as f32) as u32, (at.y * HEIGHT as f32) as u32]
            });
        });
        *session.pad.lock().unwrap() = pad;
        if let Some(frame) = session.frame.lock().unwrap().take() {
            let image = egui::ColorImage::from_rgba_premultiplied([frame.width, frame.height], &frame.pixels);
            match &mut own.picture {
                Some(picture) => picture.set(image, egui::TextureOptions::LINEAR),
                None => own.picture = Some(ctx.load_texture("spel", image, egui::TextureOptions::LINEAR)),
            }
        }
        if leave || pad.buttons & LEAVE == LEAVE {
            self.close_session();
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
        let Some(own) = &mut self.session else { return };
        if let (Some(picture), true) = (&own.picture, own.session.is_some()) {
            // Zo groot mogelijk met behoud van de verhouding.
            let size = picture.resolution_vec2();
            let full = ui.max_rect();
            let scale = (full.width() / size.x).min(full.height() / size.y);
            own.area = egui::Rect::from_center_size(full.center(), size * scale);
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(picture.id(), own.area, uv, Color32::WHITE);
            return;
        }
        egui::Frame::new().inner_margin(24).show(ui, |ui| self.session_text(ui));
    }

    fn session_text(&mut self, ui: &mut egui::Ui) {
        let Some(own) = &self.session else { return };
        ui.label(RichText::new(&own.name).size(26.0).strong());
        ui.label(RichText::new(&own.status).color(if own.session.is_some() { MUTED } else { WARN }));
        ui.add_space(10.0);
        let close = ui.button(if own.session.is_some() { "Stoppen (Select + Start)" } else { "Terug (B)" }).clicked();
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
                self.controllers.paused.store(false, Ordering::Relaxed);
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    fn pick_root(&mut self, ctx: &egui::Context) {
        if let Some(dir) = rfd::FileDialog::new().set_directory(&self.config.root).pick_folder() {
            self.config.root = dir;
            self.save();
            self.rescan(ctx);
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
            let list = [("A", "Spelen"), ("X", "Andere engine"), ("Y", "Vernieuwen"), ("LB/RB", "Console"), ("Select", "Instellingen"), ("Start", "Afsluiten")];
            let settings = [("A", "Wijzigen"), ("X", "Map weghalen"), ("B", "Terug")];
            for (key, text) in if self.settings.is_some() { &settings[..] } else { &list[..] } {
                ui.label(RichText::new(*key).strong());
                ui.label(RichText::new(*text).color(MUTED));
                ui.add_space(12.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Afsluiten").clicked() {
                    self.confirm_quit = true;
                }
                if ui.button("Instellingen").clicked() {
                    self.open_settings();
                }
                if self.scan.is_some() {
                    ui.label(RichText::new("Zoeken…").color(MUTED));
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
            Some(game) => self.game_problem(game),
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
                    self.rescan(&ui.ctx().clone());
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
        if let Some(Copying { game, copy }) = &self.copying {
            let (done, total) = (copy.done.load(Ordering::Relaxed) as f64, copy.total.load(Ordering::Relaxed) as f64);
            const GB: f64 = 1e9;
            egui::Modal::new(egui::Id::unique("copy")).show(ctx, |ui| {
                ui.set_width(480.0);
                ui.label(RichText::new(format!("{} wordt klaargezet", game.name)).size(20.0));
                ui.label(RichText::new("Dat hoeft alleen de eerste keer; daarna start hij meteen.").color(MUTED));
                ui.add_space(8.0);
                ui.add(egui::ProgressBar::new((done / total.max(1.0)) as f32).text(format!("{:.2} van {:.2} GB", done / GB, total / GB)));
                ui.add_space(8.0);
                if ui.button("Stoppen (B)").clicked() {
                    copy.stop.store(true, Ordering::Relaxed);
                }
            });
        } else if self.confirm_quit {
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
        self.poll_scan();
        self.poll_copy(ctx);
        self.poll_game(ctx);
        self.play(ctx);
        self.poll_session();
        if self.session.as_ref().is_some_and(|s| s.session.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(8));
        }
        let mut actions: Vec<Action> = self.pad.try_iter().collect();
        const KEYS: [(Key, Action); 12] = [
            (Key::F2, Action::Settings),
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
        if self.ignore_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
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
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| self.session_view(ui));
            return;
        }
        let side = egui::Frame::new().fill(SIDE).inner_margin(12);
        egui::Panel::bottom("footer").exact_size(56.0).frame(side).show(ui, |ui| self.footer(ui));
        egui::Panel::left("systems").exact_size(240.0).resizable(false).frame(side).show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(16)).show(ui, |ui| match self.settings {
            Some(_) => self.settings_view(ui),
            None => self.main_area(ui),
        });
        self.dialogs(&ui.ctx().clone());
    }
}
