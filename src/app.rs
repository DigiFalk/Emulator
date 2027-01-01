mod browse;
mod buttons;
mod carousel;
mod look;
mod overlay;
mod settings;

use crate::config::Config;
use crate::covers::Covers;
use crate::device::{self, Device, Measured};
use crate::firmware;
use crate::engine::{self, Installed};
use crate::gamepad::{self, Action};
use crate::launch;
use crate::library::{self, Game, Place, Shelves};
use crate::network::{self, Advice};
use crate::nx::display::{HEIGHT, WIDTH};
use crate::nx::input::button;
use crate::pacer::Pacer;
use crate::storage;
use crate::systems::System;
use crate::upscale::Upscaler;
use eframe::egui::{self, vec2, Align, Color32, FontId, Key, Layout, RichText};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use browse::Browse;
use buttons::{button as pad_button, Mark};
use look::{title_font, Decor, Look, DARK};
use settings::Settings;
use std::time::{Duration, Instant};


/// Zo lang mag een beeld zwart zijn voordat we het verslag aanbieden; laden kan ook even duren.
const DARK_TIME: Duration = Duration::from_secs(8);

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
    /// Zie `launch::Session::report`.
    report: Arc<Mutex<String>>,
    copied: bool,
    /// Wanneer het verslag voor het laatst tijdens het spelen gekopieerd is.
    noted: Option<Instant>,
    /// Sinds wanneer het beeld helemaal zwart is.
    black: Option<Instant>,
    picture: Option<egui::TextureHandle>,
    pacer: Pacer,
    /// Om de cover op het laadscherm te tonen.
    system: &'static str,
    game: Game,
    /// Sinds wanneer het programma zelf draait.
    running: Option<Instant>,
    /// Waar het beeld op het scherm staat, voor aanraking.
    area: egui::Rect,
    /// Het knoppenoverzicht staat open en het spel wacht.
    help: bool,
    /// Het netwerk hapert: wil de speler de game op zijn eigen schijf?
    ask: bool,
    /// Kopie die gemaakt wordt terwijl het spel stilstaat; daarna leest het daaruit verder.
    moving: Option<storage::Copy>,
    move_failed: Option<String>,
    /// Na het overzicht krijgt het spel pas weer knoppen als alles is losgelaten.
    release: bool,
    /// Stond de knop voor het overzicht net ook al ingedrukt?
    held: u64,
    /// De knop op het scherm voor het overzicht; aanraken is dan niet voor het spel.
    hint: egui::Rect,
    /// Hetzelfde voor de knop die het verslag kopieert.
    note: egui::Rect,
}

fn copy_progress(ui: &mut egui::Ui, copy: &storage::Copy) {
    let [done, total] = [&copy.done, &copy.total].map(|v| v.load(Ordering::Relaxed) as f64);
    const GB: f64 = 1e9;
    ui.add_space(8.0);
    ui.add(egui::ProgressBar::new((done / total.max(1.0)) as f32).text(format!("{:.2} van {:.2} GB", done / GB, total / GB)));
    ui.add_space(8.0);
}

impl Own {
    /// Is er al zo lang niets te zien dat er waarschijnlijk iets mis is?
    fn dark(&self) -> bool {
        self.session.is_some() && self.black.is_some_and(|t| t.elapsed() > DARK_TIME) && !self.report.lock().unwrap().is_empty()
    }

    fn show_help(&mut self, on: bool) {
        self.help = on;
        self.hold();
    }

    fn stop_moving(&self) {
        if let Some(copy) = &self.moving {
            copy.stop.store(true, Ordering::Relaxed);
        }
    }

    fn show_ask(&mut self, on: bool) {
        self.ask = on;
        if let (false, Some(watch)) = (on, self.session.as_ref().and_then(|s| s.watch.as_ref())) {
            watch.play_on(Instant::now());
        }
        self.hold();
    }

    /// Is de kopie klaar, dan gaat het spel verder waar het was.
    fn poll_move(&mut self, ctx: &egui::Context) {
        let Some(copy) = self.moving.take_if(|c| c.result.is_finished()) else {
            if self.moving.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            return;
        };
        let stopped = copy.stop.load(Ordering::Relaxed);
        match copy.result.join().unwrap_or_else(|_| Err("Interne fout bij het kopiëren".into())) {
            Ok(path) => {
                if let Some(watch) = self.session.as_ref().and_then(|s| s.watch.as_ref()) {
                    watch.move_to(path);
                }
                self.show_ask(false);
            }
            Err(_) if stopped => self.show_ask(false),
            Err(e) => self.move_failed = Some(e),
        }
    }

    /// Het spel staat stil zolang er iets overheen staat.
    fn hold(&mut self) {
        self.release = true;
        if let Some(session) = &self.session {
            session.pause.store(self.help || self.ask, Ordering::Relaxed);
        }
    }
}

/// Game die eerst van het netwerk of uit de cloud komt.
struct Copying {
    system: &'static System,
    game: Game,
    copy: storage::Copy,
    /// Waarom dit nodig is.
    why: String,
}

/// Game op het netwerk waarvan we meten of hij rechtstreeks te spelen is.
struct Testing {
    system: &'static System,
    game: Game,
    test: network::Test,
}

/// Samen ingedrukt: terug naar de spellenlijst.
const LEAVE: u64 = button::PLUS | button::MINUS;

/// Samen ingedrukt: het knoppenoverzicht.
const HELP: u64 = button::STICK_L | button::STICK_R;

/// Zo lang blijft het laadscherm staan als het programma nog niets laat zien.
const FIRST_PICTURE: Duration = Duration::from_secs(20);

const MAX_TEXT: usize = 64 * 1024;

pub struct App {
    config: Config,
    config_path: PathBuf,
    shelves: Shelves,
    /// Vondsten per map; een trage netwerkschijf houdt de andere mappen niet op.
    found: BTreeMap<PathBuf, Shelves>,
    scan: Option<Receiver<(PathBuf, Shelves)>>,
    testing: Option<Testing>,
    copying: Option<Copying>,
    settings: Option<Settings>,
    importing: Option<firmware::Import>,
    /// Wat er mis is met de gekozen game; het bestand lezen we daarvoor maar één keer.
    problem: Option<(PathBuf, Option<String>)>,
    installed: Installed,
    browse: Browse,
    covers: Covers,
    decor: Decor,
    look: &'static Look,
    scroll_to_selection: bool,
    running: Option<Running>,
    session: Option<Own>,
    message: Option<String>,
    confirm_quit: bool,
    /// Tot dit moment horen knoppen nog bij het spel dat net is gesloten.
    ignore_until: Option<Instant>,
    controllers: Arc<gamepad::Shared>,
    pad: Receiver<Action>,
    device: Device,
    upscaler: Upscaler,
    gl: Option<Arc<eframe::glow::Context>>,
    /// Meting die nog loopt; de videochip is dan al klaar.
    measuring: Option<(Measured, Receiver<u32>)>,
}

/// Venstertje midden in beeld; de rest wordt donkerder.
fn dialog(ctx: &egui::Context, name: &'static str, look: &Look, add: impl FnOnce(&mut egui::Ui)) {
    let frame = egui::Frame::new().fill(look.bg).corner_radius(14).inner_margin(24);
    egui::Modal::new(egui::Id::unique(name)).frame(frame).show(ctx, add);
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, config: Config, config_path: PathBuf) -> Self {
        let decor = Decor::new(&cc.egui_ctx);
        cc.egui_ctx.set_theme(config.look.preference());
        cc.egui_ctx.all_styles_mut(|s| {
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(17.0));
            s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(17.0));
            s.spacing.button_padding = vec2(14.0, 9.0);
        });
        let controllers = Arc::new(gamepad::Shared::default());
        *controllers.layouts.lock().unwrap() = config.buttons.clone();
        let ctx = cc.egui_ctx.clone();
        let pad = gamepad::listen(controllers.clone(), move || ctx.request_repaint());
        let covers = Covers::new(&config, cc.egui_ctx.clone());
        let mut app = Self {
            config,
            config_path,
            shelves: Shelves::new(),
            found: BTreeMap::new(),
            scan: None,
            testing: None,
            copying: None,
            settings: None,
            importing: None,
            problem: None,
            installed: Installed::new(),
            browse: Browse::default(),
            covers,
            decor,
            look: &DARK,
            scroll_to_selection: false,
            running: None,
            session: None,
            message: None,
            confirm_quit: false,
            ignore_until: None,
            controllers,
            pad,
            device: device::detect(),
            upscaler: Upscaler::default(),
            gl: cc.gl.clone(),
            measuring: None,
        };
        app.rescan(&cc.egui_ctx);
        // De eerste keer, en na een verbouwing, laten we zien wat dit apparaat aankan.
        let key = app.device.key(&app.gpu_name());
        if app.config.device.as_ref().is_none_or(|d| d.key != key) {
            app.measure(&cc.egui_ctx);
            app.show_device();
        }
        app
    }

    fn gpu_name(&self) -> String {
        self.gl.as_ref().map_or(String::new(), |gl| device::gpu_name(gl))
    }

    /// Meet dit apparaat: eerst de videochip (dat moet hier), daarna de processor op de achtergrond.
    fn measure(&mut self, ctx: &egui::Context) {
        if self.measuring.is_some() {
            return;
        }
        let (gpu, gl, gflops) = self.gl.as_ref().map_or((String::new(), 0, 0), |gl| device::gpu_speed(gl));
        let measured = Measured { key: self.device.key(&gpu), gpu, gl, cpu: 0, gflops };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(device::cpu_speed());
            ctx.request_repaint();
        });
        self.measuring = Some((measured, rx));
    }

    fn poll_measure(&mut self) {
        let Some(cpu) = self.measuring.as_ref().and_then(|(_, rx)| rx.try_recv().ok()) else { return };
        self.config.device = self.measuring.take().map(|(m, _)| Measured { cpu, ..m });
        self.save();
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
        self.covers.retry();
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
            let chosen = self.selected().map(|(_, g)| g.path);
            self.shelves = library::merge(self.found.values().cloned());
            self.select_path(chosen);
        }
    }

    fn game_problem(&mut self, system: &System, game: &Game) -> Option<String> {
        if self.problem.as_ref().is_none_or(|(path, _)| *path != game.path) {
            let choice = launch::choose(&self.config, system, game, &self.installed);
            self.problem = Some((game.path.clone(), launch::problem(&self.config, system, game, choice.as_ref(), &self.installed)));
        }
        self.problem.as_ref().and_then(|(_, p)| p.clone())
    }

    fn save(&mut self) {
        if let Err(e) = self.config.save(&self.config_path) {
            self.message = Some(format!("Instellingen opslaan mislukt: {e}"));
        }
    }

    fn launch(&mut self, ctx: &egui::Context) {
        let Some((system, game)) = self.selected() else { return };
        if storage::online_only(&game.path) {
            return self.copy(system, game, "Deze game staat nog helemaal in de cloud en moet eerst binnenkomen.".into());
        }
        match game.place {
            Place::Here => {
                let path = game.path.clone();
                self.start(system, game, &path, ctx);
            }
            Place::Remote => {
                let test = network::start_test(system.id, game.path.clone(), Config::cache_dir());
                self.testing = Some(Testing { system, game, test });
            }
            Place::CopyFirst => self.copy(system, game, "Je hebt voor deze map ingesteld dat games eerst gekopieerd worden.".into()),
        }
    }

    fn copy(&mut self, system: &'static System, game: Game, why: String) {
        let copy = storage::start_copy(game.path.clone(), Config::cache_dir(), self.config.cache_gb << 30);
        self.copying = Some(Copying { system, game, copy, why });
    }

    fn poll_test(&mut self, ctx: &egui::Context) {
        let Some(Testing { system, game, test }) = self.testing.take_if(|t| t.test.result.is_finished()) else {
            if self.testing.is_some() {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            return;
        };
        let advice = test.result.join().unwrap_or_else(|_| Err("Interne fout bij het testen van het netwerk".into()));
        match advice {
            Ok(Advice::Direct) => {
                let path = game.path.clone();
                self.start(system, game, &path, ctx);
            }
            Ok(Advice::Copied(path)) => self.start(system, game, &path, ctx),
            Ok(Advice::Copy(why)) => self.copy(system, game, why),
            Err(e) => self.message = Some(e),
        }
    }

    /// Het netwerk hapert en de speler kiest voor een kopie. Het spel blijft zolang stilstaan.
    fn move_here(&mut self) {
        let Some(own) = &mut self.session else { return };
        own.move_failed = None;
        own.moving = Some(storage::start_copy(own.game.path.clone(), Config::cache_dir(), self.config.cache_gb << 30));
    }

    fn poll_copy(&mut self, ctx: &egui::Context) {
        let Some(Copying { system, game, copy, .. }) = self.copying.take_if(|c| c.copy.result.is_finished()) else {
            if self.copying.is_some() {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            return;
        };
        let stopped = copy.stop.load(Ordering::Relaxed);
        match copy.result.join() {
            _ if stopped => {}
            Ok(Ok(path)) => self.start(system, game, &path, ctx),
            Ok(Err(e)) => self.message = Some(e),
            Err(_) => self.message = Some("Interne fout bij het kopiëren".into()),
        }
    }

    /// `path` is het bestand zelf of de kopie op de eigen schijf.
    fn start(&mut self, system: &'static System, game: Game, path: &Path, ctx: &egui::Context) {
        let original = game.path.clone();
        if launch::own_core(system) {
            let ctx = ctx.clone();
            let wake = move || ctx.request_repaint();
            let retro = system.id != "switch";
            let fps = if retro { launch::RETRO_FPS } else { self.config.fps };
            let session = if retro {
                let save = launch::SaveFile::new(&self.config, system, &original);
                launch::start_retro(path, save, self.config.volume, wake)
            } else {
                let network = game.place == Place::Remote && path == original;
                launch::start_own(path, launch::SwitchFiles::new(&self.config), network, fps, wake)
            };
            self.remember(original);
            self.session = Some(Own {
                name: game.name.clone(),
                report: session.report.clone(),
                copied: false,
                noted: None,
                black: None,
                session: Some(session),
                text: String::new(),
                status: "Bezig…".into(),
                picture: None,
                pacer: Pacer::new(fps),
                system: system.id,
                game,
                running: None,
                area: egui::Rect::NOTHING,
                help: false,
                ask: false,
                moving: None,
                move_failed: None,
                release: false,
                held: 0,
                hint: egui::Rect::NOTHING,
                note: egui::Rect::NOTHING,
            });
            return;
        }
        let Some(choice) = launch::choose(&self.config, system, &game, &self.installed) else {
            self.message = Some(engine::missing_text(system, &self.installed));
            return;
        };
        match launch::start(&self.config, &choice, path) {
            Ok(child) => {
                self.remember(original);
                self.controllers.paused.store(true, Ordering::Relaxed);
                self.running = Some(Running { child, name: game.name, since: Instant::now() });
            }
            Err(e) => self.message = Some(format!("Starten mislukt: {e}")),
        }
    }

    fn switch_engine(&mut self) {
        let Some((system, game)) = self.selected() else { return };
        let all = engine::choices(system, &self.installed);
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

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        if let Some(testing) = self.testing.take_if(|_| action == Action::Back) {
            testing.test.stop.store(true, Ordering::Relaxed);
            return;
        }
        if self.testing.is_some() {
            return;
        }
        if let Some(copying) = &self.copying {
            if action == Action::Back {
                copying.copy.stop.store(true, Ordering::Relaxed);
            }
            return;
        }
        if let Some(import) = &self.importing {
            if action == Action::Back {
                import.stop.store(true, Ordering::Relaxed);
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
        if let Some(own) = self.session.as_mut().filter(|own| own.ask) {
            // Doorspelen zit onder de knop die je in een spel het vaakst indrukt, zodat je het
            // spel nooit per ongeluk sluit.
            match action {
                Action::Back if own.moving.is_some() => own.stop_moving(),
                _ if own.moving.is_some() => {}
                Action::Accept | Action::Back => own.show_ask(false),
                Action::SwitchEngine => self.move_here(),
                _ => {}
            }
            return;
        }
        if let Some(own) = &self.session {
            // Tijdens het spelen zijn alle knoppen voor het spel; afsluiten gaat in `play`.
            match action {
                Action::Back if own.session.is_none() => self.close_session(),
                Action::SwitchEngine if own.picture.is_none() || own.session.is_none() || own.help || own.dark() => self.copy_report(ctx),
                _ => {}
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
        match action {
            _ if self.act_letters(action) => {}
            Action::Up | Action::Down | Action::Left | Action::Right | Action::PrevSystem | Action::NextSystem => self.act_browse(action),
            Action::Accept => self.launch(ctx),
            Action::Rescan => self.rescan(ctx),
            Action::SwitchEngine => self.switch_engine(),
            Action::Menu => self.confirm_quit = true,
            Action::Settings => self.open_settings(),
            Action::Search => self.open_letters(),
            Action::Back => self.search(String::new()),
            Action::Captured(_) => {}
        }
        self.scroll_to_selection = true;
    }

    /// Staat het overzicht open, zonder iets erbovenop?
    fn browsing(&self) -> bool {
        let busy = self.testing.is_some() || self.copying.is_some() || self.importing.is_some() || self.running.is_some() || self.session.is_some();
        !busy && !self.confirm_quit && self.message.is_none() && self.settings.is_none() && self.ignore_until.is_none_or(|t| Instant::now() >= t)
    }

    fn close_session(&mut self) {
        self.ignore_until = Some(Instant::now() + Duration::from_millis(300));
        let own = self.session.take();
        own.iter().for_each(Own::stop_moving);
        if let Some(session) = own.and_then(|own| own.session) {
            session.stop.store(true, Ordering::Relaxed);
            // Een spel dat op het netwerk wacht kan het venster lang ophouden. Afwachten hoeft daar
            // niet: een Switch-spel schrijft zijn voortgang meteen weg.
            if session.watch.is_none() {
                let _ = session.result.join();
            }
        }
    }

    /// Geeft knoppen en aanraking door aan het lopende programma en haalt het nieuwste beeld op.
    fn play(&mut self, ctx: &egui::Context) {
        let mut pad = *self.controllers.pad.lock().unwrap();
        let keys = settings::game_keys(&self.config);
        let Some(own) = &mut self.session else { return };
        own.poll_move(ctx);
        if own.session.is_none() {
            return;
        }
        let (mut leave, mut toggle, mut note) = (false, false, false);
        ctx.input(|i| {
            pad.buttons |= keys.iter().filter(|(k, _)| i.key_down(*k)).fold(0, |all, (_, b)| all | b);
            leave = i.key_pressed(Key::Escape);
            toggle = i.key_pressed(Key::F1);
            note = i.key_pressed(Key::F2);
            pad.touch = i.pointer.primary_down().then(|| i.pointer.interact_pos()).flatten().filter(|p| own.area.contains(*p) && !own.hint.contains(*p) && !own.note.contains(*p)).map(|p| {
                let at = (p - own.area.min) / own.area.size();
                [(at.x * WIDTH as f32) as u32, (at.y * HEIGHT as f32) as u32]
            });
        });
        let pressed = pad.buttons;
        let fresh = pressed & !own.held;
        toggle |= pressed & HELP == HELP && fresh & HELP != 0;
        // In het overzicht is teruggaan genoeg om verder te spelen.
        if own.help && (leave || fresh & (button::A | button::B) != 0) {
            (toggle, leave) = (true, false);
        }
        own.held = pressed;
        if !own.help && !own.ask && own.session.as_ref().and_then(|s| s.watch.as_ref()).is_some_and(|w| w.trouble(Instant::now())) {
            own.show_ask(true);
        }
        toggle &= !own.ask;
        if toggle {
            own.show_help(!own.help);
        }
        let Some(session) = &own.session else { return };
        own.release &= pressed != 0 || pad.touch.is_some();
        *session.pad.lock().unwrap() = if own.help || own.ask || own.release { Default::default() } else { pad };
        if own.running.is_none() && session.progress.load(Ordering::Relaxed) == launch::RUNNING {
            own.running = Some(Instant::now());
        }
        let frame = {
            let mut frames = session.frames.lock().unwrap();
            let count = own.pacer.step(Instant::now(), frames.len());
            session.drift.store(own.pacer.drift(), Ordering::Relaxed);
            let newest = frames.drain(..count).next_back();
            newest
        };
        if let Some(frame) = frame {
            let black = frame.pixels.as_chunks::<4>().0.iter().all(|p| p[..3] == [0; 3]);
            own.black = if black { own.black.or_else(|| Some(Instant::now())) } else { None };
            let image = egui::ColorImage::from_rgba_premultiplied([frame.width, frame.height], &frame.pixels);
            match &mut own.picture {
                Some(picture) => picture.set(image, egui::TextureOptions::LINEAR),
                None => own.picture = Some(ctx.load_texture("spel", image, egui::TextureOptions::LINEAR)),
            }
        }
        if leave || pressed & LEAVE == LEAVE {
            self.close_session();
        } else if note {
            self.copy_report(ctx);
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
            let points = ui.ctx().pixels_per_point();
            let scale = if own.system == "switch" { scale } else { crate::upscale::whole_scale(scale * points) / points };
            own.area = egui::Rect::from_center_size(full.center(), size * scale);
            // Precies op de schermpunten, anders worden de randen grijs.
            let corner = (own.area.min.to_vec2() * points).round() / points;
            own.area = egui::Rect::from_min_size(corner.to_pos2(), own.area.size());
            if own.system == "switch" {
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                ui.painter().image(picture.id(), own.area, uv, Color32::WHITE);
            } else {
                self.upscaler.paint(ui, picture.id(), size, own.area, self.config.upscale);
            }
            return;
        }
        let wait = own.running.is_none_or(|t| t.elapsed() < FIRST_PICTURE);
        if own.session.is_some() && own.text.is_empty() && wait {
            return self.loading_view(ui);
        }
        egui::Frame::new().inner_margin(24).show(ui, |ui| self.session_text(ui));
    }

    /// Terwijl de kern alles klaarzet: de cover, de naam en hoe ver hij is.
    fn loading_view(&mut self, ui: &mut egui::Ui) {
        self.covers.poll(ui.ctx());
        let look = self.look;
        self.decor.paint(ui, look);
        let Some(own) = &self.session else { return };
        let Some(session) = &own.session else { return };
        let (part, step) = match own.running {
            None => (session.progress.load(Ordering::Relaxed).min(1000) as f32 / 1000.0, "Code vooraf vertalen"),
            Some(_) => (1.0, "Wachten op de eerste beelden"),
        };
        let full = ui.max_rect();
        let space = vec2(full.width() * 0.6, full.height() * 0.5);
        let mut y = full.top() + full.height() * 0.12;
        if let Some(cover) = self.covers.get(own.system, &own.game) {
            let size = cover.resolution_vec2();
            let size = size * (space.x / size.x).min(space.y / size.y);
            let rect = egui::Rect::from_min_size(egui::pos2(full.center().x - size.x / 2.0, y), size);
            let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            ui.painter().image(cover.id(), rect, uv, Color32::WHITE);
            y = rect.bottom();
        } else {
            y = y.max(full.center().y - 60.0);
        }
        let center = |y: f32| egui::pos2(full.center().x, y);
        let galley = ui.painter().layout(own.name.clone(), title_font(30.0), look.title, full.width() * 0.8);
        let bar = egui::Rect::from_center_size(center(y + 30.0 + galley.size().y + 30.0), vec2(full.width().min(900.0) * 0.5, 6.0));
        ui.painter().galley(center(y + 30.0) - vec2(galley.size().x / 2.0, 0.0), galley, look.title);
        ui.painter().rect_filled(bar, 3, look.lift);
        let filled = egui::Rect::from_min_size(bar.min, vec2(bar.width() * part, bar.height()));
        ui.painter().rect_filled(filled, 3, look.gold);
        ui.painter().text(bar.center_bottom() + vec2(0.0, 24.0), egui::Align2::CENTER_CENTER, step, FontId::proportional(17.0), look.muted);
    }

    fn session_text(&mut self, ui: &mut egui::Ui) {
        // Om een spel heen is het altijd zwart.
        let look = &DARK;
        *ui.visuals_mut() = look.visuals();
        let Some(own) = &self.session else { return };
        ui.label(RichText::new(&own.name).size(26.0).strong());
        ui.label(RichText::new(&own.status).color(if own.session.is_some() { look.muted } else { look.warn }));
        ui.add_space(10.0);
        let report = own.report.lock().unwrap().clone();
        let mut copy = false;
        if !report.is_empty() {
            if own.session.is_some() {
                ui.label(RichText::new("Het spel draait, maar maakt nog geen beeld. In dit verslag staat waar het op wacht.").color(look.muted));
            }
            ui.horizontal(|ui| {
                copy = pad_button(ui, "Verslag kopiëren", &self.hint(buttons::WEST), look).clicked();
                if own.copied {
                    ui.label(RichText::new("Gekopieerd. Je kunt het nu plakken.").color(look.muted));
                }
            });
            ui.add_space(6.0);
        }
        let close = if own.session.is_some() {
            let marks = self.hint(buttons::SELECT).into_iter().filter(|m| !matches!(m, Mark::Key(_))).chain(self.hint(buttons::START));
            pad_button(ui, "Stoppen", &marks.collect::<Vec<_>>(), look).clicked()
        } else {
            pad_button(ui, "Terug", &self.hint(buttons::EAST), look).clicked()
        };
        ui.add_space(10.0);
        egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(report.is_empty()).show(ui, |ui| {
            ui.label(RichText::new(&own.text).monospace().size(16.0));
            ui.label(RichText::new(&report).monospace().size(13.0).color(look.muted));
        });
        if copy {
            self.copy_report(ui.ctx());
        }
        if close {
            self.close_session();
        }
    }

    /// Het verslag gaat alleen naar het klembord; versturen doet de gebruiker zelf.
    fn copy_report(&mut self, ctx: &egui::Context) {
        let Some(own) = &mut self.session else { return };
        let text = own.report.lock().unwrap().clone();
        if !text.is_empty() {
            ctx.copy_text(text);
            own.copied = true;
            own.noted = Some(Instant::now());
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

    /// De knop op plek `i` van de controller, of de toets als er geen controller is.
    fn hint(&self, i: usize) -> Vec<Mark> {
        vec![Mark::of(self.controllers.active.lock().unwrap().as_ref().map(|info| info.kind), i)]
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        let look = self.look;
        ui.horizontal_centered(|ui| {
            use buttons::*;
            let list = [
                (&[SOUTH][..], "Spelen"),
                (&[LT], "Zoeken"),
                (&[WEST], "Andere engine"),
                (&[NORTH], "Vernieuwen"),
                (&[LB, RB], "Platform"),
            ];
            let settings = [(&[SOUTH][..], "Kiezen"), (&[EAST], "Terug")];
            ui.spacing_mut().item_spacing.x = 6.0;
            for (places, text) in if self.settings.is_some() { &settings[..] } else { &list[..] } {
                places.iter().flat_map(|i| self.hint(*i)).for_each(|mark| mark.show(ui, 24.0, look));
                ui.label(RichText::new(*text).color(look.muted));
                ui.add_space(8.0);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if pad_button(ui, "Afsluiten", &self.hint(START), look).clicked() {
                    self.confirm_quit = true;
                }
                if pad_button(ui, "Instellingen", &self.hint(SELECT), look).clicked() {
                    self.open_settings();
                }
                let full = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
                if ui.button(if full { "Venster" } else { "Volledig scherm" }).clicked() {
                    self.toggle_fullscreen(&ui.ctx().clone());
                }
                if self.scan.is_some() {
                    ui.label(RichText::new("Zoeken…").color(look.muted));
                }
            });
        });
    }

    /// Tijdens het spelen: het netwerk houdt het niet bij, wat wil de speler?
    fn ask_to_copy(&mut self, ctx: &egui::Context) {
        let Some(own) = self.session.as_ref().filter(|own| own.ask && own.session.is_some()) else { return };
        let look = self.look;
        if let Some(copy) = &own.moving {
            let no = self.hint(buttons::EAST);
            dialog(ctx, "verplaatsen", look, |ui| {
                ui.set_width(480.0);
                ui.label(RichText::new("Het spel staat op pauze").size(20.0));
                ui.label(RichText::new(format!("{} wordt op je eigen schijf gezet. Daarna ga je verder waar je was.", own.name)).color(look.muted));
                copy_progress(ui, copy);
                if pad_button(ui, "Stoppen en doorspelen", &no, look).clicked() {
                    own.stop_moving();
                }
            });
            return;
        }
        let failed = own.move_failed.clone();
        let (play, copy) = (self.hint(buttons::SOUTH), self.hint(buttons::WEST));
        let (mut go_on, mut here) = (false, false);
        dialog(ctx, "haperen", look, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new("Het netwerk hapert").size(22.0).strong());
            ui.add_space(4.0);
            ui.label("Het spel moet te lang op het netwerk wachten, bijvoorbeeld door zwakke wifi. Je kunt het op je eigen schijf zetten; dan speelt het zonder netwerk.");
            ui.label(RichText::new("Het spel blijft op pauze tijdens het kopiëren en gaat daarna verder waar je was.").color(look.muted));
            if let Some(e) = failed {
                ui.label(RichText::new(e).color(look.warn));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                go_on = pad_button(ui, "Verder spelen", &play, look).clicked();
                here = pad_button(ui, "Op eigen schijf zetten", &copy, look).clicked();
            });
        });
        if here {
            self.move_here();
        } else if let Some(own) = self.session.as_mut().filter(|_| go_on) {
            own.show_ask(false);
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        let look = self.look;
        let (yes, no) = (self.hint(buttons::SOUTH), self.hint(buttons::EAST));
        if let Some(import) = &self.importing {
            let (done, total) = (import.done.load(Ordering::Relaxed) as f32, import.total.load(Ordering::Relaxed) as f32);
            dialog(ctx, "import", look, |ui| {
                ui.set_width(480.0);
                ui.label(RichText::new("Firmware wordt toegevoegd en gecontroleerd").size(20.0));
                ui.add_space(8.0);
                ui.add(egui::ProgressBar::new(done / total.max(1.0)));
                ui.add_space(8.0);
                if pad_button(ui, "Stoppen", &no, look).clicked() {
                    import.stop.store(true, Ordering::Relaxed);
                }
            });
        } else if let Some(Testing { game, test, .. }) = &self.testing {
            let mut stop = false;
            dialog(ctx, "test", look, |ui| {
                ui.set_width(480.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Netwerk wordt getest").size(20.0));
                });
                ui.label(RichText::new(format!("Is het snel genoeg, dan start {} rechtstreeks vanaf het netwerk.", game.name)).color(look.muted));
                ui.add_space(8.0);
                stop = pad_button(ui, "Stoppen", &no, look).clicked();
            });
            if stop {
                test.stop.store(true, Ordering::Relaxed);
                self.testing = None;
            }
        } else if let Some(Copying { game, copy, why, .. }) = &self.copying {
            dialog(ctx, "copy", look, |ui| {
                ui.set_width(480.0);
                ui.label(RichText::new(format!("{} wordt klaargezet", game.name)).size(20.0));
                ui.label(RichText::new(why).color(look.muted));
                ui.label(RichText::new("Kopiëren hoeft maar één keer. Het spel start vanzelf als het klaar is.").color(look.muted));
                copy_progress(ui, copy);
                if pad_button(ui, "Stoppen", &no, look).clicked() {
                    copy.stop.store(true, Ordering::Relaxed);
                }
            });
        } else if self.confirm_quit {
            dialog(ctx, "quit", look, |ui| {
                ui.label(RichText::new("Programma afsluiten?").size(20.0));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if pad_button(ui, "Afsluiten", &yes, look).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if pad_button(ui, "Terug", &no, look).clicked() {
                        self.confirm_quit = false;
                    }
                });
            });
        } else if let Some(text) = self.message.clone() {
            dialog(ctx, "message", look, |ui| {
                ui.set_max_width(520.0);
                ui.label(text);
                ui.add_space(10.0);
                if pad_button(ui, "Oké", &yes, look).clicked() {
                    self.message = None;
                }
            });
        }
    }
}

impl eframe::App for App {
    /// Ook wie het venster midden in een spel sluit houdt zijn opgeslagen voortgang.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.close_session();
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_scan();
        self.poll_measure();
        self.poll_test(ctx);
        self.poll_copy(ctx);
        self.poll_game(ctx);
        self.play(ctx);
        self.poll_session();
        if let Some(own) = self.session.as_ref().filter(|s| s.session.is_some()) {
            // Elke verversing van het scherm meedoen. Wacht het scherm niet op ons, dan zelf wachten.
            if own.pacer.refresh() < Duration::from_millis(3) {
                ctx.request_repaint_after(Duration::from_millis(3));
            } else {
                ctx.request_repaint();
            }
        }
        self.poll_import(ctx);
        let mut actions: Vec<Action> = self.pad.try_iter().collect();
        if ctx.input(|i| i.key_pressed(Key::F11) || i.modifiers.alt && i.key_pressed(Key::Enter)) {
            self.toggle_fullscreen(ctx);
        }
        let taken = self.capture_key(ctx) || self.type_search(ctx);
        const KEYS: [(Key, Action); 12] = [
            (Key::F2, Action::Settings),
            (Key::ArrowUp, Action::Up),
            (Key::ArrowDown, Action::Down),
            (Key::ArrowLeft, Action::Left),
            (Key::ArrowRight, Action::Right),
            (Key::PageUp, Action::PrevSystem),
            (Key::PageDown, Action::NextSystem),
            (Key::Enter, Action::Accept),
            (Key::Backspace, Action::Back),
            (Key::F5, Action::Rescan),
            (Key::F3, Action::SwitchEngine),
            (Key::Escape, Action::Menu),
        ];
        ctx.input(|i| actions.extend(KEYS.iter().filter(|_| !taken && !i.modifiers.alt).filter(|(k, _)| i.key_pressed(*k)).map(|(_, a)| *a)));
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
        self.look = Look::of(ui.ctx().theme());
        let look = self.look;
        if let Some(running) = &self.running {
            let text = format!("{} wordt gespeeld", running.name);
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(text).size(24.0)));
            });
            return;
        }
        if self.session.is_some() {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                self.session_view(ui);
                self.overlay_hint(ui);
            });
            self.overlay(ui.ctx());
            self.ask_to_copy(ui.ctx());
            return;
        }
        self.decor.paint(ui, look);
        let side = egui::Frame::new().fill(look.side).inner_margin(egui::Margin { left: 24, right: 24, top: 10, bottom: 14 });
        egui::Panel::bottom("footer").exact_size(70.0).show_separator_line(false).frame(side).show(ui, |ui| self.footer(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(24)).show(ui, |ui| match self.settings {
            Some(_) => self.settings_view(ui),
            None => self.browse_view(ui),
        });
        self.dialogs(&ui.ctx().clone());
    }
}
