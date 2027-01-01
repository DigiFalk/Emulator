//! Het overzicht van alle games: rijen met tegels, met een filter per platform.

use super::look::DARK;
use super::{title_font, App};
use crate::device;
use crate::engine;
use crate::gamepad::Action;
use crate::launch;
use crate::library::Game;
use crate::systems::{System, SYSTEMS};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke};
use std::path::PathBuf;

const COVER: egui::Vec2 = egui::Vec2::new(156.0, 208.0);
const TILE: egui::Vec2 = egui::Vec2::new(156.0, 236.0);
const GAP: f32 = 14.0;
const MAX_RECENT: usize = 12;

/// Plek van een game: console en nummer in de lijst van die console.
pub(super) type Spot = (usize, usize);

/// Eén rij tegels, met een kopje als er een nieuw onderdeel begint.
struct Line {
    title: Option<String>,
    games: Vec<Spot>,
    /// Consoles staan door elkaar: toon bij elke game van welke die is.
    mixed: bool,
}

/// Wat er is gekozen in het overzicht.
#[derive(Default)]
pub struct Browse {
    /// Nummer in `SYSTEMS`; leeg toont alles.
    filter: Option<usize>,
    line: usize,
    pub(super) column: usize,
    /// Waar de 3D-rij nu staat; loopt soepel naar `column`.
    pub(super) glide: f32,
    /// Hoeveel tegels er naast elkaar passen; volgt de breedte van het venster.
    columns: usize,
}

impl App {
    fn games_of(&self, system: usize) -> &[Game] {
        self.shelves.get(SYSTEMS[system].id).map_or(&[], |s| &s.games)
    }

    pub(super) fn game(&self, (system, game): Spot) -> Option<&Game> {
        self.games_of(system).get(game)
    }

    /// Consoles waar games voor zijn; alleen die staan in het filter.
    fn platforms(&self) -> Vec<usize> {
        (0..SYSTEMS.len()).filter(|i| !self.games_of(*i).is_empty()).collect()
    }

    fn lines(&self) -> Vec<Line> {
        if let Some(system) = self.browse.filter {
            let all: Vec<Spot> = (0..self.games_of(system).len()).map(|g| (system, g)).collect();
            if self.config.carousel {
                return vec![Line { title: Some(SYSTEMS[system].name.into()), games: all, mixed: false }];
            }
            return all.chunks(self.browse.columns.max(1)).map(|c| Line { title: None, games: c.to_vec(), mixed: false }).collect();
        }
        let platforms = self.platforms();
        let recent: Vec<Spot> = self
            .config
            .recent
            .iter()
            .filter_map(|path| platforms.iter().find_map(|s| Some((*s, self.games_of(*s).iter().position(|g| g.path == *path)?))))
            .collect();
        let recent = (!recent.is_empty()).then(|| Line { title: Some("Verder spelen".into()), games: recent, mixed: true });
        let rows = platforms.iter().map(|s| {
            let count = self.games_of(*s).len();
            Line { title: Some(format!("{}  ·  {count}", SYSTEMS[*s].name)), games: (0..count).map(|g| (*s, g)).collect(), mixed: false }
        });
        recent.into_iter().chain(rows).collect()
    }

    pub(super) fn selected(&self) -> Option<(&'static System, Game)> {
        let lines = self.lines();
        let line = lines.get(self.browse.line.min(lines.len().saturating_sub(1)))?;
        let spot = *line.games.get(self.browse.column.min(line.games.len() - 1))?;
        Some((&SYSTEMS[spot.0], self.game(spot)?.clone()))
    }

    /// Zet de keuze terug op dezelfde game nadat de lijst veranderd is.
    pub(super) fn select_path(&mut self, path: Option<PathBuf>) {
        if self.browse.filter.is_some_and(|f| self.games_of(f).is_empty()) {
            self.set_filter(None);
        }
        let Some(path) = path else { return };
        let lines = self.lines();
        let find = |i: usize| {
            let column = lines.get(i)?.games.iter().position(|s| self.game(*s).is_some_and(|g| g.path == path))?;
            Some((i, column))
        };
        // Liefst op dezelfde rij; een game kan ook bij "Verder spelen" staan.
        let place = find(self.browse.line).or_else(|| (0..lines.len()).rev().find_map(find));
        if let Some((line, column)) = place {
            (self.browse.line, self.browse.column) = (line, column);
        }
    }

    fn set_filter(&mut self, filter: Option<usize>) {
        (self.browse.filter, self.browse.line, self.browse.column) = (filter, 0, 0);
        self.scroll_to_selection = true;
    }

    /// Volgende of vorige filter; "Alles" staat vooraan.
    fn step_filter(&mut self, step: isize) {
        let all: Vec<Option<usize>> = std::iter::once(None).chain(self.platforms().into_iter().map(Some)).collect();
        let now = all.iter().position(|f| *f == self.browse.filter).unwrap_or(0) as isize;
        self.set_filter(all[(now + step).rem_euclid(all.len() as isize) as usize]);
    }

    pub(super) fn remember(&mut self, path: PathBuf) {
        let chosen = Some(path.clone());
        self.config.recent.retain(|p| *p != path);
        self.config.recent.insert(0, path);
        self.config.recent.truncate(MAX_RECENT);
        self.save();
        self.select_path(chosen);
    }

    pub(super) fn act_browse(&mut self, action: Action) {
        let sizes: Vec<usize> = self.lines().iter().map(|l| l.games.len()).collect();
        if sizes.is_empty() {
            return;
        }
        let b = &mut self.browse;
        b.line = b.line.min(sizes.len() - 1);
        b.column = b.column.min(sizes[b.line] - 1);
        match action {
            Action::Up => b.line = b.line.saturating_sub(1),
            Action::Down => b.line = (b.line + 1).min(sizes.len() - 1),
            Action::Left => b.column = b.column.saturating_sub(1),
            Action::Right => b.column += 1,
            Action::PrevSystem => self.step_filter(-1),
            Action::NextSystem => self.step_filter(1),
            _ => return,
        }
        self.browse.column = self.browse.column.min(sizes.get(self.browse.line).map_or(0, |n| n - 1));
        self.scroll_to_selection = true;
    }

    pub(super) fn browse_view(&mut self, ui: &mut egui::Ui) {
        self.covers.poll(ui.ctx());
        self.filter_bar(ui);
        if self.shelves.values().all(|s| s.games.is_empty()) {
            self.empty_view(ui);
            return;
        }
        self.details(ui);
        self.browse.columns = (((ui.available_width() - 14.0 + GAP) / (TILE.x + GAP)) as usize).max(1);
        let lines = self.lines();
        self.browse.line = self.browse.line.min(lines.len() - 1);
        self.browse.column = self.browse.column.min(lines[self.browse.line].games.len() - 1);
        let chosen = (self.browse.line, self.browse.column);
        if self.config.carousel {
            self.carousel_view(ui, &lines);
            return;
        }
        let mut clicked = None;
        egui::ScrollArea::vertical().id_salt(("games", self.browse.filter)).auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(GAP, GAP);
            for (l, line) in lines.iter().enumerate() {
                if let Some(title) = &line.title {
                    ui.label(RichText::new(title).font(title_font(19.0)).color(self.look.title));
                }
                let row = egui::ScrollArea::horizontal()
                    .id_salt(("rij", l))
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (c, spot) in line.games.iter().enumerate() {
                                if self.tile(ui, *spot, (l, c) == chosen, line.mixed) {
                                    clicked = Some((l, c));
                                }
                            }
                        });
                    });
                // De rij zelf schuift alleen opzij; omhoog en omlaag doen we hier.
                if l == chosen.0 && self.scroll_to_selection {
                    ui.scroll_to_rect(row.inner_rect, Some(egui::Align::Center));
                }
            }
        });
        self.scroll_to_selection = false;
        if let Some((line, column)) = clicked {
            (self.browse.line, self.browse.column) = (line, column);
            self.launch(ui.ctx());
        }
    }

    /// Eén rij hoesjes tegelijk, met de namen van de rij erboven en eronder.
    fn carousel_view(&mut self, ui: &mut egui::Ui, lines: &[Line]) {
        let look = self.look;
        self.scroll_to_selection = false;
        let now = self.browse.line;
        let mut go = None;
        let mut row = |ui: &mut egui::Ui, i: Option<usize>, arrow: f32| {
            let title = i.and_then(|i| lines.get(i)).and_then(|l| l.title.as_deref());
            // Ook zonder buur dezelfde hoogte, zodat de hoesjes niet verspringen.
            let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
            let Some(title) = title else { return };
            let text = ui.painter().text(rect.center(), Align2::CENTER_CENTER, title, FontId::proportional(15.0), look.muted);
            let (tip, base) = (arrow * 5.0, arrow * -4.0);
            let points = [(-6.0, base), (6.0, base), (0.0, tip)].map(|(x, y)| text.left_center() + vec2(x - 16.0, y));
            ui.painter().add(egui::Shape::convex_polygon(points.to_vec(), look.gold, Stroke::NONE));
            if response.clicked() {
                go = i;
            }
        };
        row(ui, now.checked_sub(1), -1.0);
        let title = lines[now].title.as_deref().unwrap_or_default();
        ui.vertical_centered(|ui| ui.label(RichText::new(title).font(title_font(20.0)).color(look.title)));
        let space = ui.available_size() - vec2(0.0, 30.0);
        let start = ui.allocate_ui(space, |ui| self.carousel(ui, &lines[now].games, lines[now].mixed)).inner;
        row(ui, Some(now + 1), 1.0);
        if let Some(line) = go {
            (self.browse.line, self.browse.column) = (line, 0);
        } else if start {
            self.launch(ui.ctx());
        }
    }

    /// Tekent één game; geeft aan of erop geklikt is.
    fn tile(&mut self, ui: &mut egui::Ui, spot: Spot, chosen: bool, label: bool) -> bool {
        let look = self.look;
        let (rect, response) = ui.allocate_exact_size(TILE, Sense::click());
        if chosen && self.scroll_to_selection {
            response.scroll_to_me(Some(egui::Align::Center));
        }
        if !ui.is_rect_visible(rect) {
            return false;
        }
        let system = &SYSTEMS[spot.0];
        let Some(game) = self.shelves.get(system.id).and_then(|s| s.games.get(spot.1)) else { return false };
        let cover = self.covers.get(system.id, game).map(|t| (t.id(), t.resolution_vec2()));
        let [r, g, b] = system.color;
        let accent = Color32::from_rgb(r, g, b);
        let round = CornerRadius::same(10);
        let picture = Rect::from_min_size(rect.min, COVER);
        let painter = ui.painter().with_clip_rect(ui.clip_rect());
        match cover {
            Some((id, size)) => {
                // Vult de tegel; wat uitsteekt valt weg, behalve bij vierkante of liggende plaatjes.
                painter.rect_filled(picture, round, look.card);
                let fill = size.y >= size.x * 1.15;
                let ratio = COVER / size;
                let scale = if fill { ratio.x.max(ratio.y) } else { ratio.x.min(ratio.y) };
                let shown = (size * scale).min(COVER);
                let part = shown / (size * scale) / 2.0;
                let uv = Rect::from_min_max(pos2(0.5 - part.x, 0.5 - part.y), pos2(0.5 + part.x, 0.5 + part.y));
                painter.image(id, Rect::from_center_size(picture.center(), shown), uv, Color32::WHITE);
            }
            None => {
                painter.rect_filled(picture, round, accent.lerp_to_gamma(DARK.bg, 0.45));
                let font = FontId::proportional(20.0);
                let text = painter.layout(game.name.clone(), font, Color32::WHITE, COVER.x - 24.0);
                let clip = painter.with_clip_rect(picture.shrink(10.0).intersect(ui.clip_rect()));
                let top = (picture.center().y - text.size().y / 2.0).max(picture.top() + 40.0);
                clip.galley(pos2(picture.left() + 12.0, top), text, Color32::WHITE);
            }
        }
        if label {
            let badge = painter.layout_no_wrap(system.name.into(), FontId::proportional(12.0), Color32::WHITE);
            let tag = Rect::from_min_size(picture.min + vec2(8.0, 8.0), badge.size() + vec2(12.0, 6.0));
            painter.rect_filled(tag, CornerRadius::same(6), Color32::from_black_alpha(190));
            painter.galley(tag.min + vec2(6.0, 3.0), badge, Color32::WHITE);
        }
        if chosen || response.hovered() {
            // Een gouden balkje eronder wijst de keuze aan.
            let bar = Rect::from_center_size(picture.center_bottom() + vec2(0.0, 5.0), vec2(COVER.x - 16.0, 4.0));
            painter.rect_filled(bar, CornerRadius::same(2), if chosen { look.gold } else { look.lift });
        }
        let below = Rect::from_min_max(pos2(rect.left(), picture.bottom()), rect.max);
        let name = painter.with_clip_rect(below.intersect(ui.clip_rect()));
        name.text(below.left_center() + vec2(0.0, 4.0), Align2::LEFT_CENTER, &game.name, FontId::proportional(15.0), if chosen { look.text } else { look.muted });
        response.clicked()
    }

    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let look = self.look;
        let mut choice = None;
        egui::ScrollArea::horizontal()
            .id_salt("filter")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::Image::new(&self.decor.grail).fit_to_exact_size(vec2(36.0, 36.0)));
                    ui.label(RichText::new(crate::NAME).font(title_font(25.0)).color(look.title));
                    ui.add_space(16.0);
                    for filter in std::iter::once(None).chain(self.platforms().into_iter().map(Some)) {
                        let on = filter == self.browse.filter;
                        let name = filter.map_or("Alles", |s| SYSTEMS[s].name);
                        let text = RichText::new(name).color(if on { look.on_gold } else { look.text });
                        let button = ui.add(egui::Button::new(text).fill(if on { look.gold } else { look.card }).corner_radius(18));
                        if on && self.scroll_to_selection {
                            button.scroll_to_me(None);
                        }
                        if button.clicked() {
                            choice = Some(filter);
                        }
                    }
                });
            });
        if let Some(filter) = choice {
            self.set_filter(filter);
        }
    }

    /// Wat er gebeurt als je de gekozen game start.
    fn details(&mut self, ui: &mut egui::Ui) {
        let look = self.look;
        ui.add_space(8.0);
        // Vaste hoogte, zodat de tegels niet verspringen tijdens het bladeren.
        let area = vec2(ui.available_width(), 84.0);
        let Some((system, game)) = self.selected() else { return };
        let choice = launch::choose(&self.config, system, &game, &self.installed);
        // Kan dit apparaat de console niet aan, dan is dat belangrijker dan wat er verder mist.
        let verdict = self.config.device.as_ref().map(|m| device::judge(&self.device, m, system));
        let too_slow = verdict.filter(|v| v.level == device::Level::Impossible).map(|v| format!("Op dit apparaat {}", v.text()));
        let problem = too_slow.or_else(|| self.game_problem(system, &game));
        ui.allocate_ui(area, |ui| {
            ui.set_min_size(area);
            ui.add(egui::Label::new(RichText::new(&game.name).size(28.0).strong()).truncate());
            let runs = match choice.as_ref().and_then(|c| engine::get(c.engine)) {
                _ if system.id == "switch" => "eigen kern, in ontwikkeling".into(),
                _ if launch::own_core(system) => "eigen kern".into(),
                Some(engine) => format!("speelt met {}", engine.name),
                None => "nog geen emulator gevonden".into(),
            };
            let copy = if game.copy_first { "  ·  wordt eerst gekopieerd" } else { "" };
            let mut info = format!("{}  ·  {runs}{copy}", system.name);
            if let Some(shelf) = self.shelves.get(system.id).filter(|_| self.browse.filter.is_some()) {
                if !shelf.addons.is_empty() {
                    info += &format!("  ·  {} updates/DLC gevonden", shelf.addons.len());
                }
                if shelf.compressed > 0 {
                    info += &format!("  ·  {} gecomprimeerde bestanden (.nsz/.xcz) overgeslagen", shelf.compressed);
                }
            }
            ui.add(egui::Label::new(RichText::new(info).color(look.muted)).truncate());
            if let Some(problem) = problem {
                let line = problem.replace('\n', " ");
                ui.add(egui::Label::new(RichText::new(line).color(look.warn)).truncate());
            }
        });
        ui.add_space(4.0);
    }

    fn empty_view(&mut self, ui: &mut egui::Ui) {
        let look = self.look;
        ui.add_space(ui.available_height() * 0.25);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(if self.scan.is_some() { "Games zoeken…" } else { "Nog geen games" }).size(24.0).strong());
            ui.label(RichText::new("Zet je eigen back-ups in de map van de juiste console en kies Vernieuwen:").color(look.muted));
            ui.label(self.config.games_dir().display().to_string());
            ui.label(RichText::new("Een andere schijf, netwerkmap of cloudmap voeg je toe bij Instellingen.").color(look.muted));
            ui.add_space(10.0);
            if ui.button("Vernieuwen").clicked() {
                self.rescan(&ui.ctx().clone());
            }
        });
    }
}
