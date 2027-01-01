//! Geeft het Windows-programma een pictogram en gegevens over naam, maker en versie.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let made = winresource::WindowsResource::new()
        .set_icon("assets/icon.ico")
        .set("ProductName", "Holy Retro Grail")
        .set("FileDescription", "Holy Retro Grail")
        .set("CompanyName", "DigiFalk")
        .set("LegalCopyright", "DigiFalk")
        .set("OriginalFilename", "emulator.exe")
        .compile();
    if let Err(e) = made {
        panic!("gegevens voor Windows toevoegen mislukt: {e}");
    }
}
