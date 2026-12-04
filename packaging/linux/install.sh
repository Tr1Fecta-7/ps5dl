#!/bin/sh
# Installs ps5dl for the current user: binary, app-menu entry and icon.
# Run from the unpacked folder:  ./install.sh      (./install.sh --uninstall to remove)
set -e
cd "$(dirname "$0")"
BIN="$HOME/.local/bin"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICONS="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/256x256/apps"
if [ "$1" = "--uninstall" ]; then
  rm -f "$BIN/ps5dl-gui" "$APPS/ps5dl.desktop" "$ICONS/ps5dl.png"
  echo "ps5dl removed."
  exit 0
fi
mkdir -p "$BIN" "$APPS" "$ICONS"
install -m 755 ps5dl-gui "$BIN/ps5dl-gui"
install -m 644 ps5dl.png "$ICONS/ps5dl.png"
sed "s|^Exec=.*|Exec=$BIN/ps5dl-gui|" ps5dl.desktop > "$APPS/ps5dl.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$APPS" || true
echo "Installed. Find ps5dl in your app menu, or run: $BIN/ps5dl-gui"
