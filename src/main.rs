#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use eframe::egui;
use emulator::{app::App, config::Config, engine, launch, library, systems};
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "Gebruik: emulator [opties]
  --root <map>      Gebruik deze map in plaats van de ingestelde
  --config <pad>    Gebruik dit instellingenbestand
  --windowed        Start in een venster
  --list            Toon gevonden games en wat er nog mist, zonder venster
  --help            Toon deze hulp";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            // Op Windows is er geen console om de fout in te lezen.
            #[cfg(windows)]
            rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title(emulator::NAME).set_description(&e).show();
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let (mut root, mut config_path, mut windowed, mut list) = (None, Config::default_path(), false, false);
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let mut path = || args.next().map(PathBuf::from).ok_or(format!("{} mist een pad", arg.to_string_lossy()));
        match arg.to_str() {
            Some("--root") => root = Some(std::path::absolute(path()?).map_err(|e| e.to_string())?),
            Some("--config") => config_path = path()?,
            Some("--windowed") => windowed = true,
            Some("--list") => list = true,
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            _ => return Err(format!("Onbekende optie: {}\n{HELP}", arg.to_string_lossy())),
        }
    }
    let mut config = Config::load(&config_path)?;
    if let Some(root) = root {
        config.root = root;
    }
    if list {
        print_list(&config);
        return Ok(());
    }
    let full = config.fullscreen && !windowed;
    let viewport = egui::ViewportBuilder::default()
        .with_title(emulator::NAME)
        .with_icon(eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).map_err(|e| e.to_string())?)
        .with_app_id("digifalk-emulator")
        // In een venster vullen we het scherm, maar blijven titelbalk en taakbalk zichtbaar.
        .with_maximized(!config.fullscreen && !windowed)
        .with_fullscreen(full);
    // Met een maat erbij blijft volledig scherm op Windows in die maat hangen, zonder titelbalk.
    let viewport = if full { viewport } else { viewport.with_inner_size([1280.0, 800.0]) };
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(emulator::NAME, options, Box::new(|cc| Ok(Box::new(App::new(cc, config, config_path)))))
        .map_err(|e| e.to_string())
}

fn print_list(config: &Config) {
    let installed = engine::detect(config);
    println!("Map: {}", config.root.display());
    for (id, shelf) in library::merge(config.game_folders().iter().map(library::scan_folder)) {
        let Some(system) = systems::get(id).filter(|_| !shelf.games.is_empty()) else { continue };
        println!("\n{}", system.name);
        for game in &shelf.games {
            let choice = launch::choose(config, system, game, &installed);
            println!("  {}", game.name);
            if let Some(choice) = &choice {
                println!("    {:?}", launch::command(config, choice, &game.path));
            }
            if let Some(problem) = launch::problem(config, system, game, choice.as_ref(), &installed) {
                println!("    ! {problem}");
            }
        }
    }
}
