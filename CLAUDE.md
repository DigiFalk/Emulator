# Holy Retro Grail: overdracht

Eén emulator voor alle consoles, met **eigen kernen vanaf nul** in Rust. Eerste doel: Switch-spellen vloeiend
op Windows- en Linux-handhelds (Lenovo Legion Go). Wat er al is staat in `README.md`.

## Afspraken met de gebruiker

- Antwoord in het Nederlands, zonder vakjargon en eerlijk: zeg wat getest is en wat niet.
- Nooit keys, firmware, BIOS of games in de repository, in logs of in berichten.
- Andere emulators mogen we bekijken om gedrag te begrijpen; er komt geen code van hen in dit project.
- Vaste 30 beelden per seconde, zonder haperend beeld of geluid, is belangrijker dan extra functies.
- Zeg nooit dat de virusscanner uit mag. Maak geen pull request tenzij erom gevraagd wordt.
- Commitberichten in het Nederlands. Werk op de branch `claude/practical-bohr-brypq9`.

## Controleren

```bash
cargo clippy --all-targets -- -D warnings
cargo test
```

- `HRG_VULKAN_CHECK=1` zet de Vulkan-controle aan (de Khronos-laag moet geïnstalleerd zijn).
- Snelheid meten (release), met een zware scène zonder spel:
  `HRG_NRO=tests/nx/data/zwaar.nro HRG_SEC=8 HRG_OUT=zwaar.png cargo test --release --test nx measure -- --ignored --nocapture`
- Elke push bouwt de installers via GitHub Actions; op Windows kijkt Defender ze na.
- Het verslag van het laatste spel staat in `laatste-game.log` in de map `digifalk-emulator` van de
  cachemap (Windows: `%LOCALAPPDATA%`). Tijdens een Switch-spel kopieert F2 het.
- De testprogramma's in `tests/nx/homebrew` zijn al gebouwd (`tests/nx/data`); opnieuw bouwen vraagt libnx, deko3d en uam.

## Stand bij Super Mario Odyssey (eigen back-up van de gebruiker)

Getest op Windows met een Radeon RX 5500 XT en een DualSense: intro, menu, het filmpje aan het begin en de
eerste minuut van het spel zelf. Dat is alles; verder in het spel is niets getest, en niets op een handheld of Linux.

Wat het haperen veroorzaakte, en wat eraan gedaan is:

- De videochip werkt in stukjes van 1 ms; geluid en andere threads komen ertussen. Wie geheugen wil weghalen
  terwijl hij bezig is wacht alleen zelf (`Gpu::postpone`).
- Spelbestanden worden op aparte threads gelezen en ontsleuteld (`fs::Reader`). Alleen de vrager wacht.
- Nieuwe tekenprogramma's worden naast het spel gemaakt (`pipelines.rs`). Een los voorwerp verschijnt dan iets later.
- Beelden gaan niet meer onnodig heen en weer tussen videokaart en geheugen (`Images::overwritten`).
- Tonen wacht niet meer op de videokaart (`Display::arrived`).

Zelf het spel laten spelen, zonder venster en geluid, met eigen tijdelijke voortgang:
`HRG_SPEL=Odyssey HRG_BEELDEN=<map> HRG_SEC=90 cargo test --release --test nx play -- --ignored --nocapture`.
Opdrachten staan in `<map>/knoppen` (`A 200`, `PLUS 150`, `links x y ms`, `wacht ms`, `foto naam`, `stop`).
`HRG_KOUD=16` doet alsof elk tekenprogramma nieuw is en 16 ms kost. Die map hoort buiten de repository.
In het verslag staat onder `Verloop` per 3 seconden de snelheid, de traagste stap en vervallen geluid.

Volgende stappen:

1. Filmpjes die als videobestand in het spel zitten (uitlegvakje rechtsonder is zwart): `video.rs`.
2. Ontbrekend geluid: effect dat het spel zelf uitrekent (aux), echo, galm, Opus.
3. Verder in het spel testen; geometrieshaders ontbreken nog.
4. Op de Legion Go meten.
