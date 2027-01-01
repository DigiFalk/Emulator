#!/bin/sh
# Installeert Holy Retro Grail voor de huidige gebruiker. Geen root nodig, dus ook goed op SteamOS en Bazzite.
#   ./install.sh             installeren of bijwerken
#   ./install.sh --remove    verwijderen (games, saves en instellingen blijven staan)
set -e
here=$(cd "$(dirname "$0")" && pwd)
bin=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
program=$bin/digifalk-emulator
icon=$data/icons/hicolor/256x256/apps/digifalk-emulator.png
entry=$data/applications/digifalk-emulator.desktop

if [ "$1" = "--remove" ]; then
  rm -f "$program" "$icon" "$entry"
  echo "Holy Retro Grail is verwijderd. Je games, saves en instellingen staan er nog."
  exit
fi

mkdir -p "$bin" "$(dirname "$icon")" "$(dirname "$entry")"
# Eerst ernaast zetten, dan omwisselen: bijwerken kan dan ook als het programma nog openstaat.
cp "$here/emulator" "$program.new"
chmod 755 "$program.new"
mv -f "$program.new" "$program"
cp "$here/icon.png" "$icon"
cat > "$entry" <<END
[Desktop Entry]
Type=Application
Name=Holy Retro Grail
Comment=Eén programma voor al je game-backups
Exec="$program"
Icon=$icon
Categories=Game;Emulator;
Terminal=false
StartupWMClass=digifalk-emulator
END
command -v update-desktop-database > /dev/null && update-desktop-database "$(dirname "$entry")" 2> /dev/null || true

if missing=$(ldd "$program" 2> /dev/null | grep "not found"); then
  echo "Let op, op dit systeem ontbreekt nog:"
  echo "$missing"
fi
echo "Klaar. Holy Retro Grail staat in je programmalijst."
echo "In Steam (ook voor de spelmodus): Games > Niet-Steam-game toevoegen > Holy Retro Grail."
