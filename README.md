# Emulator

Eén programma voor al je eigen game-backups, bedoeld voor handhelds met Windows of Linux
(eerste doel: Lenovo Legion Go). Je gooit je games in een map per console en start ze met de
controller of het touchscreen.

Dit programma emuleert zelf niets. Het regelt de bibliotheek, de keys en het starten; het echte
werk doen bestaande emulators ("engines"), zoals Eden of Ryujinx voor Switch. Engines, games,
BIOS, firmware en keys worden **niet** meegeleverd: gebruik alleen wat je van je eigen hardware
en games hebt gemaakt.

## Mappen

Bij de eerste start wordt `Emulator` in je gebruikersmap gemaakt. Met **Map kiezen** neem je een
andere plek, bijvoorbeeld een SD-kaart.

```
Emulator/
  games/switch/      .nsp .xci .nro   (submappen mogen)
  games/ps1/ ...     één map per console
  bios/switch/       prod.keys (en title.keys)
  bios/              BIOS voor RetroArch-consoles
  engines/eden/      uitgepakte Eden (Windows) of de AppImage (Linux)
```

Engines worden gezocht in `engines/`, in `PATH` en (op Linux) bij Flatpak.

## Switch instellen

1. Zet Eden, Citron of Ryujinx in `engines/`.
2. Zet je eigen `prod.keys` in `bios/switch/`; die wordt bij het starten naar de engine gekopieerd.
3. Installeer je firmware en eventuele updates/DLC één keer in de engine zelf.
4. Kies **Vernieuwen** en start je game.

Updates en DLC worden herkend aan het title-ID in de bestandsnaam (`[0100…]`) en niet als losse
game getoond. Loopt een game slecht, wissel dan met **X** van engine; dat wordt per game onthouden.

## Haperingen

- Bij Eden en Citron worden één keer *asynchronous shaders* en de *shader cache* aangezet. Het
  oude bestand blijft bewaard als `qt-config.ini.origineel`. Asynchroon laden kan heel even
  ontbrekende beelden geven in plaats van een hapering. Uitzetten: `tune = false`. Dit gebeurt pas
  als de engine zelf al eens gestart is.
- Op Windows krijgt de game een hogere prioriteit, en dit programma doet niets zolang je speelt.
- Hoe soepel een game loopt hangt verder af van de engine, de game, de GPU-driver en het
  ingestelde vermogen (TDP).

## Bediening

| Controller | Toetsenbord | |
|---|---|---|
| D-pad / linkerstick | pijltjes | kiezen |
| LB / RB | PageUp / PageDown | andere console |
| A | Enter | spelen |
| X | E | andere engine voor deze game |
| Y | F5 | vernieuwen |
| Start | Escape | afsluiten |

## Instellingen

`%APPDATA%\digifalk-emulator\config.toml` of `~/.config/digifalk-emulator/config.toml`. Dit bestand
ontstaat zodra je iets wijzigt; je kunt het ook zelf maken. Als een engine zijn opstartopties
wijzigt, pas je die hier aan:

```toml
root = 'D:\Emulator'
fullscreen = true
tune = true

[engines.eden]
path = 'D:\Eden\eden.exe'
args = ["-f", "-g", "{rom}"]
```

`emulator --list` toont welke games gevonden zijn, het startcommando en wat er nog mist.
(Op Windows alleen zichtbaar in een ontwikkelbuild.)

## Zelf bouwen

Nodig: Rust, en op Linux `libudev-dev` en `pkg-config`.

```bash
cargo test && cargo build --release
```

Een console of engine toevoegen is één regel in `src/systems.rs` of `src/engine.rs`.
