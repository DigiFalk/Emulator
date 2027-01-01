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

Getest op Windows met een Radeon RX 5500 XT en een DualSense. Intro en menu zijn goed, ook het geluid.
In het filmpje aan het begin van het verhaal:

1. **Geluid hapert erg.** Alles draait op één thread: processor, videochip, mengtafel. Is de videochip
   lang bezig, dan krijgt het geluid geen beurt. Laatst gemeten, twee versies terug: 12 beelden per seconde,
   videochip 84% van de tijd, waarvan 25% wachten op de videokaart.
2. **Beeld is vaak rood**, soms goed. Daarna verbeterd en nog niet met het spel getest: beelden die
   elkaars geheugen hergebruiken raakten inhoud kwijt (`images.rs`, test `overlap.nro`). Of dit de oorzaak
   van het rood is, is niet bewezen.

Volgende stappen, in deze volgorde:

1. Nieuw verslag tijdens het filmpje bekijken: `Ontbreekt nog`, `beelden omgezet`, tijd van de videochip.
2. De videochip in stukjes van ongeveer 1 ms laten werken (`Channel::submit` hervatbaar maken), met geluid
   en andere threads ertussen. De thread die de opdrachten gaf wacht tot ze klaar zijn, zodat de volgorde
   gelijk blijft. Ook het wachten op de uitkomst van rekenprogramma's (`Painter::compute`) hoort zo te gaan.
3. Is het rood er nog: de tussenbeelden van één beeld als plaatjes wegschrijven en kijken waar het rood begint.
4. Ontbrekend: geluidseffect dat het spel zelf uitrekent (aux), galm, Opus, geometrieshaders.
5. Tekenprogramma's al in het laadscherm maken. Ze worden al bewaard op schijf, maar pas gemaakt als het spel ze gebruikt.
