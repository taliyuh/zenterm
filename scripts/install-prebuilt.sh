#!/usr/bin/env bash
# Installs the zenterm that sits next to this script. No root needed.
# usage: ./install.sh [prefix]    default prefix: ~/.local
set -euo pipefail

PREFIX=$(realpath -m -- "${1:-$HOME/.local}")
cd "$(dirname "${BASH_SOURCE[0]}")"
APP=dev.zenterm.Terminal

if missing=$(ldd bin/zenterm 2>&1 | grep 'not found'); then
  echo "zenterm needs GTK 4.20, libadwaita 1.8 and glibc 2.43 or newer. Missing here:" >&2
  echo "$missing" >&2
  exit 1
fi

install -Dm755 bin/zenterm "$PREFIX/bin/zenterm"
install -Dm644 "share/applications/$APP.desktop" "$PREFIX/share/applications/$APP.desktop"
# The full path, so the menu entry also works where $PREFIX/bin is not in the PATH.
sed -i "s|^Exec=zenterm|Exec=$PREFIX/bin/zenterm|" "$PREFIX/share/applications/$APP.desktop"
install -Dm644 "share/icons/hicolor/scalable/apps/$APP.svg" \
  "$PREFIX/share/icons/hicolor/scalable/apps/$APP.svg"

if command -v update-desktop-database >/dev/null; then
  update-desktop-database "$PREFIX/share/applications" || true
fi

echo "Installed zenterm to $PREFIX/bin/zenterm"
case ":$PATH:" in
  *":$PREFIX/bin:"*) ;;
  *) echo "Note: $PREFIX/bin is not in your PATH yet." ;;
esac
