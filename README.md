# Emulator

Eén programma voor al je eigen game-backups, bedoeld voor handhelds met Windows of Linux
(eerste doel: Lenovo Legion Go). Je zet je games in een map per console; het programma herkent ze
en kiest zelf wat nodig is.

**Stand van zaken:** voor Switch bouwen we een eigen kern, vanaf nul. Die draait nu alleen kleine
testprogramma's, **nog geen commerciële games**. De andere consoles gebruiken voorlopig losse
emulators ("engines"), tot ze een eigen kern hebben.

## Wat er niet in zit

Er zit niets van Nintendo of een andere fabrikant in dit project, en dat blijft zo: geen firmware,
keys, BIOS of games. Die komen altijd van de gebruiker zelf, van eigen hardware en eigen games.
`.gitignore` houdt zulke bestanden uit de repository. Deel ze ook niet in meldingen of logs.

## De eigen Switch-kern (`src/nx`)

| Onderdeel | Stand |
|---|---|
| Processor (ARMv8, interpreter) | werkt; ontbreekt: crypto, verzadigend rekenen (deels), halve precisie, andere afrondingsmodi |
| Geheugen en NRO-lader | werkt |
| Systeemaanroepen | 7 van de ruim 100 |
| Threads en services (bestanden, invoer, scherm) | nog niet |
| Grafische chip naar Vulkan | nog niet |
| Geluid | nog niet |
| Vertaler naar x86-code (nodig voor speelbare snelheid) | nog niet |
| Laden van .nsp/.xci met eigen keys | nog niet |

De processor wordt per instructie vergeleken met qemu (Cortex-A57, het type in de Switch). De
testbestanden komen uit `tests/nx/build.py`. Een NRO draaien zonder venster:

```bash
cargo run --release --example nxrun -- tests/nx/data/program-O2.nro
```

## Mappen

Bij de eerste start wordt `Emulator` in je gebruikersmap gemaakt. Met **Map kiezen** neem je een
andere plek, bijvoorbeeld een SD-kaart.

```
Emulator/
  games/switch/      .nsp .xci .nro   (submappen mogen)
  games/ps1/ ...     één map per console
  bios/              BIOS voor RetroArch-consoles
  engines/           losse emulators voor de andere consoles
```

Engines worden gezocht in `engines/`, in `PATH` en (op Linux) bij Flatpak.

## Bediening

| Controller | Toetsenbord | |
|---|---|---|
| D-pad / linkerstick | pijltjes | kiezen |
| LB / RB | PageUp / PageDown | andere console |
| A | Enter | spelen |
| B | Backspace | terug |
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

[engines.cemu]
path = 'D:\Cemu\Cemu.exe'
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
