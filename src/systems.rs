//! Tabel met alle consoles. Een console toevoegen = hier één regel toevoegen.

pub struct System {
    /// Naam van de map onder `games/` en `bios/`.
    pub id: &'static str,
    pub name: &'static str,
    /// Andere mapnamen die we ook herkennen (hoofdletters, spaties, - en _ tellen niet mee).
    pub aliases: &'static [&'static str],
    pub extensions: &'static [&'static str],
    /// Engines in volgorde van voorkeur; `retroarch:<core>` gebruikt een RetroArch-core.
    pub engines: &'static [&'static str],
    /// Wat de gebruiker zelf moet aanleveren.
    pub needs: &'static str,
    pub color: [u8; 3],
}

/// Deze console draait op onze eigen kern in `nx`.
pub const OWN_CORE: &str = "eigen";

macro_rules! sys {
    ($id:literal, $name:literal, $aliases:expr, $ext:expr, $eng:expr, $needs:literal, $color:expr) => {
        System { id: $id, name: $name, aliases: &$aliases, extensions: &$ext, engines: &$eng, needs: $needs, color: $color }
    };
}

pub const SYSTEMS: &[System] = &[
    sys!("switch", "Nintendo Switch", ["nintendoswitch", "ns", "nx"], ["nsp", "xci", "nro"],
        [OWN_CORE], "", [230, 57, 70]),
    sys!("wiiu", "Wii U", ["nintendowiiu"], ["wua", "wud", "wux", "rpx"], ["cemu"], "keys.txt in de Cemu-map (niet nodig voor .rpx)", [0, 150, 199]),
    sys!("wii", "Wii", ["nintendowii"], ["rvz", "wbfs", "iso", "wia"], ["dolphin"], "", [72, 202, 228]),
    sys!("gamecube", "GameCube", ["gc", "ngc", "nintendogamecube"], ["rvz", "iso", "gcm", "ciso", "gcz"], ["dolphin"], "", [106, 90, 205]),
    sys!("n64", "Nintendo 64", ["nintendo64"], ["z64", "n64", "v64"], ["retroarch:mupen64plus_next"], "", [46, 160, 67]),
    sys!("snes", "Super Nintendo", ["supernintendo", "sfc"], ["sfc", "smc"], ["retroarch:snes9x"], "", [140, 120, 200]),
    sys!("nes", "NES", ["nintendo", "famicom"], ["nes"], ["retroarch:mesen"], "", [200, 80, 60]),
    sys!("nds", "Nintendo DS", ["ds", "nintendods"], ["nds"], ["retroarch:melondsds"], "", [120, 144, 156]),
    sys!("gba", "Game Boy Advance", ["gameboyadvance"], ["gba"], ["retroarch:mgba"], "", [94, 96, 206]),
    sys!("gb", "Game Boy (Color)", ["gbc", "gameboy", "gameboycolor"], ["gb", "gbc"], ["retroarch:gambatte"], "", [138, 154, 91]),
    sys!("ps1", "PlayStation", ["psx", "playstation", "playstation1"], ["m3u", "cue", "chd", "pbp"],
        ["retroarch:swanstation", "retroarch:mednafen_psx_hw"], "BIOS (bijv. scph5501.bin) in bios/", [130, 140, 160]),
    sys!("ps2", "PlayStation 2", ["playstation2"], ["iso", "chd", "cso"], ["pcsx2"], "BIOS, in te stellen in PCSX2 zelf", [48, 99, 200]),
    sys!("psp", "PSP", ["playstationportable"], ["iso", "cso", "chd", "pbp"], ["ppsspp"], "", [90, 100, 120]),
    sys!("xbox", "Xbox", ["originalxbox"], ["iso"], ["xemu"], "BIOS en HDD-image, in te stellen in xemu zelf", [80, 170, 60]),
    sys!("dreamcast", "Dreamcast", ["dc", "segadreamcast"], ["gdi", "chd", "cdi"], ["retroarch:flycast"], "BIOS (dc/dc_boot.bin) in bios/", [240, 140, 40]),
    sys!("megadrive", "Mega Drive", ["genesis", "md", "segamegadrive", "segagenesis"], ["md", "gen", "smd"],
        ["retroarch:genesis_plus_gx"], "", [60, 110, 180]),
];

pub fn get(id: &str) -> Option<&'static System> {
    SYSTEMS.iter().find(|s| s.id == id)
}

pub fn from_folder(folder: &str) -> Option<&'static System> {
    let key: String = folder.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    SYSTEMS.iter().find(|s| s.id == key || s.aliases.contains(&key.as_str()))
}
