# Holy Retro Grail (HRG)

Eén programma voor al je eigen game-backups, bedoeld voor handhelds met Windows of Linux
(eerste doel: Lenovo Legion Go). Je zet je games in een map per console; het programma herkent ze
en kiest zelf wat nodig is.

**Stand van zaken:** voor Switch bouwen we een eigen kern, vanaf nul. Die draait nu eenvoudige
zelfgemaakte programma's (`.nro`) met beeld en knoppen. Eigen spellen (`.nsp`, `.xci`) opent hij met je eigen
keys, maar **van commerciële games is alleen het begin van Super Mario Odyssey geprobeerd**. Game Boy, Game Boy
Color en Game Boy Advance hebben ook een eigen kern, met geluid en opgeslagen spellen. De andere consoles
gebruiken voorlopig losse emulators ("engines"), tot ze een eigen kern hebben.

## Installeren

Elke bouw levert twee installers op, te vinden bij de laatste geslaagde run onder **Actions** op GitHub:

- **Windows:** `HolyRetroGrail-Windows` bevat `HolyRetroGrail-installer.exe`. Geen beheerdersrechten nodig. De
  installer is niet ondertekend, dus Windows waarschuwt de eerste keer.
- **Linux (ook SteamOS en Bazzite):** `HolyRetroGrail-Linux` bevat `HolyRetroGrail-linux.tar.gz`. Pak uit en start
  `emulator/install.sh`. Verwijderen kan met `install.sh --remove`.

Games, saves en instellingen blijven bij bijwerken en verwijderen staan.

## Wat er niet in zit

Er zit niets van Nintendo of een andere fabrikant in dit project, en dat blijft zo: geen firmware,
keys, BIOS of games. Die komen altijd van de gebruiker zelf, van eigen hardware en eigen games.
`.gitignore` houdt zulke bestanden uit de repository. Deel ze ook niet in meldingen of logs.

## De eigen Switch-kern (`src/nx`)

| Onderdeel | Stand |
|---|---|
| Processor (ARMv8: vertaler naar x86-code, met interpreter als maatstaf) | werkt; ontbreekt: crypto, verzadigend rekenen (deels), halve precisie, andere afrondingsmodi |
| Geheugen en lader (NRO, NSO) | werkt |
| Systeemaanroepen en threads | wat eenvoudige homebrew nodig heeft |
| Diensten (bestanden, invoer, scherm, klok, opgeslagen voortgang, gebruiker) | wat een spel bij het opstarten nodig heeft; lettertypen komen uit je firmware; wat ontbreekt staat in het logboek |
| Beeld dat het programma zelf tekent | werkt; het testprogramma (1280x720, elk beeldpunt door de processor) haalt 57 beelden per seconde op een servercore van 2,6 GHz, met de interpreter 5 |
| Vast beeldritme: standaard 30 beelden per seconde, altijd even lang in beeld (`src/pacer.rs`) | werkt |
| Laadscherm: code vooraf vertalen en beelden op voorraad | werkt |
| Grafische chip naar Vulkan (`src/nx/gpu`) | de basis werkt: opdrachten, shaders, rekenshaders, texturen (ook ASTC), 3D-beelden, dieptebuffer en doorschijnendheid. Ontbreekt: geometrie- en tessellatieshaders, MSAA |
| Shaders vooraf omzetten in het laadscherm | nog niet; wat nieuw is wordt naast het spel gemaakt en op schijf bewaard |
| Filmpjes die als videobestand in een spel zitten | nog niet: het beeld blijft zwart |
| Aan de tv of in de hand | spellen tekenen standaard zoals aan de tv (scherper); met `HRG_GEDOKT=0` zoals in de hand (lichter) |
| Geluid | los geluid en de mengtafel met stemmen, filters en verdelers werken. Nog niet: effecten die het spel zelf uitrekent, galm, echo, begrenzer en gecomprimeerde spraak (Opus) |
| Processorkernen tegelijk laten draaien (nu doet één kern van de pc het werk van alle Switch-kernen) | nog niet |
| Laden van .nsp/.xci met eigen keys | werkt, getest met één echt spel. Kan nog niet: updates en DLC, 32-bits spellen, pakketten met weggelaten of gecomprimeerde delen |

De processor wordt per instructie vergeleken met qemu (Cortex-A57, het type in de Switch). De
testbestanden komen uit `tests/nx/build.py`; het homebrew-programma `demo.nro` uit
`tests/nx/homebrew`. De grafische chip wordt getest met `cube.nro`, een kubus die met deko3d getekend wordt;
daarvoor is een videochip met Vulkan 1.3 nodig. Een NRO draaien zonder venster:

```bash
cargo run --release --example nxrun -- tests/nx/data/program-O2.nro
```

## De eigen Game Boy-kernen (`src/retro`)

Zet je backups (`.gb`, `.gbc`, `.gba`, ook in een `.zip`) in `games/gb` of `games/gba`. Er is geen BIOS of
ander bestand nodig. Ze lopen op hun eigen tempo van 60 beelden per seconde, los van de instelling voor Switch.

- **Opslaan** gaat vanzelf, naar `saves/<console>/<naam van de game>.sav`. Staat daar nog niets, dan begint het
  programma met een `.sav` of `.srm` naast de game. Die laat het zelf ongemoeid.
- **Opschalen** staat standaard aan: het beeld vult het scherm in de juiste verhouding en lange schuine
  lijnen worden glad getrokken. Letters en figuurtjes blijven zoals ze getekend zijn. Uitzetten kan bij
  **Instellingen > Opschalen**; dan zie je overal de originele beeldpunten.
- **Geluid** zet je zachter of uit bij **Instellingen > Geluid**.
- **Nog niet:** linkkabel, en cassettes met een zonne-, kantel- of trilsensor.

De kernen halen de testprogramma's van Julian Smolka (processor, geheugen, opslag) en Matt Currie (beeld, per
beeldpunt gelijk aan het echte apparaat); die staan met hun MIT-licentie in `tests/retro`. Een spel draaien
zonder venster: `cargo run --release --example retrorun -- <spel> <aantal beelden> uit.ppm`.

## Mappen

Bij de eerste start wordt `Emulator` in je gebruikersmap gemaakt. Met **Map kiezen** neem je een
andere plek, bijvoorbeeld een SD-kaart.

```
Emulator/
  games/switch/      .nsp .xci .nro   (submappen mogen)
  games/ps1/ ...     één map per console
  bios/              BIOS voor RetroArch-consoles
  saves/             opgeslagen spellen van onze eigen kernen
  engines/           losse emulators voor de andere consoles
  switch/            eigen keys (keys/prod.keys) en firmware (firmware/)
  switch-sd/         de geheugenkaart voor Switch-homebrew
```

Onder **Instellingen** voeg je meer mappen toe: een andere schijf, een netwerkschijf (ook
`\\nas\games`) of de map van OneDrive, Google Drive, Dropbox en dergelijke. Zo'n map heeft submappen
per console, of is zelf de map van één console.

Staat een game op het netwerk, dan meet HRG bij het starten eerst een paar seconden de snelheid. Is die
hoog genoeg voor de console (Switch: 25 MB per seconde), dan speelt hij rechtstreeks vanaf het netwerk.
Is het te traag of valt het steeds stil, dan zegt hij waarom en kopieert hij de game eerst naar de eigen
schijf. Kleine games, zoals die van de Game Boy, gaan bij het starten in één keer het geheugen in en
spelen altijd rechtstreeks. Hapert het netwerk tijdens een Switch-spel, dan stopt het spel even en kies je:
verder spelen of de game alsnog op de eigen schijf zetten. Na het kopiëren gaat het spel verder waar
het was. Bij losse engines kan HRG dat laatste niet zien.

We bewaren 50 GB aan kopieën (`cache_gb`); de langst niet gespeelde gaan het eerst weg. Inloggen bij een
clouddienst doet het programma niet zelf: de app van die dienst moet de map tonen.

Alle games staan in één overzicht met tegels, met bovenaan een filter per platform. Het programma kiest
zelf de kern of emulator die bij de game hoort. Losse bestanden direct in `games/` worden ook herkend
als maar één console dat soort bestand gebruikt.

Standaard staan de games als 3D-hoesjes op een rij; bladeren kan met stick, pijltjes, muiswiel of door te
vegen. Liever tegels? **Instellingen > Weergave van games**.

Bij de eerste start meet het programma het apparaat (processor, videochip, geheugen) en toont per console
of die goed te spelen is, alleen lichte games aankan of niet haalbaar is, met de reden. Later staat dat
onder **Instellingen > Dit apparaat**, met merk en type van de handheld, of Laptop of Desktop. De Lenovo
Legion Go is de maatstaf (100%); dat cijfer en de grenzen zijn schattingen (`src/device.rs`).

Engines worden gezocht in `engines/`, in `PATH` en (op Linux) bij Flatpak.

## Keys en firmware van je Switch

Onder **Instellingen > Switch: keys en firmware** kies je je eigen `prod.keys` en daarna je firmware, als
zipbestand of als map met `.nca`-bestanden. Het programma controleert of ze bij elkaar passen en toont
de versie. Alles blijft op je apparaat. De kern opent er je spellen mee, maar de meeste zullen nog niet ver komen.

## Uitstraling

Wit of zwart marmer met gouden accenten; kies bij **Instellingen > Uitstraling**. Standaard volgt het
programma de lichte of donkere stand van je apparaat. Het titellettertype is Cinzel (SIL Open Font License,
`assets/Cinzel-OFL.txt`).

## Covers

Het programma zoekt in deze volgorde:

1. een eigen plaatje met dezelfde naam als de game, ernaast of in `covers/<console>/` (.png, .jpg, .webp);
2. bij Switch het pictogram dat in de game zelf zit (voor .nsp en .xci zijn je eigen keys nodig);
3. internet: [GameTDB](https://www.gametdb.com) voor Wii, GameCube en DS op spelcode, en de
   [verzameling van libretro](https://github.com/libretro-thumbnails/libretro-thumbnails) op naam.

Covers van internet worden één keer opgehaald en bewaard op je apparaat; ze zitten niet in dit project en
de rechten liggen bij de uitgevers. Die diensten zien welke covers je ophaalt. Uitzetten kan bij
**Instellingen > Covers van internet**.

## Bediening

| Controller | Toetsenbord | |
|---|---|---|
| D-pad / linkerstick | pijltjes | kiezen |
| LB / RB | PageUp / PageDown | ander platform |
| A | Enter | spelen |
| B | Backspace | terug; bij zoeken de laatste letter wissen |
| X | F3 | andere engine voor deze game |
| LT | gewoon typen | zoeken: alleen games die met die letters beginnen |
| Y | F5 | vernieuwen |
| Select | F2 | instellingen |
| Start | Escape | afsluiten |
| | F11 of Alt+Enter | volledig scherm of venster met taakbalk |

De controllers van de handheld en losse controllers worden vanzelf gevonden. Onder **Instellingen >
Controllerknoppen** en **Instellingen > Toetsenbord** kies je per Switch-knop een andere knop of toets;
voor controllers wordt dat per type onthouden.

Overal zie je de knoppen zoals ze op je eigen controller staan: ✕ ○ □ △ en L1/R1 op een PlayStation-controller,
A/B/X/Y en LB/RB op een Xbox-controller en de meeste handhelds, + en − op een Switch-controller. Zonder
controller zie je de toetsen. Doet een ander programma (Steam, DS4Windows) alsof je controller een
Xbox-controller is, dan ziet HRG die ook zo.

Tijdens het spelen open je met **L3 + R3** (beide sticks indrukken), F1 of de knop rechtsboven het
knoppenoverzicht: welke knop hoort bij welke knop van de console. Het spel staat dan stil.

Verder zijn tijdens het spelen alle knoppen voor het spel. **Select + Start** (of Escape) brengt je terug
naar de lijst. Standaardtoetsen: X, Z, S, A = A, B, X, Y; Q, W = L, R; 1, 2 = ZL, ZR; Enter = plus;
Backspace = min. Voor de Game Boys is plus Start en min Select.

## Instellingen

`%APPDATA%\digifalk-emulator\config.toml` of `~/.config/digifalk-emulator/config.toml`. Dit bestand
ontstaat zodra je iets wijzigt; je kunt het ook zelf maken. Als een engine zijn opstartopties
wijzigt, pas je die hier aan:

```toml
root = 'D:\Emulator'
fullscreen = true
cache_gb = 50

[[folders]]
path = 'Z:\games'

[engines.cemu]
path = 'D:\Cemu\Cemu.exe'
args = ["-f", "-g", "{rom}"]
```

`emulator --list` toont welke games gevonden zijn, het startcommando en wat er nog mist.
(Op Windows alleen zichtbaar in een ontwikkelbuild.)

## Zelf bouwen

Nodig: Rust, en op Linux `libudev-dev`, `libasound2-dev` en `pkg-config`.

```bash
cargo test && cargo build --release
```

Een console of engine toevoegen is één regel in `src/systems.rs` of `src/engine.rs`.
