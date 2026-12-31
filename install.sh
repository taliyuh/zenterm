#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

cargo build --release --package zenterm-app

mkdir -p "$HOME/.local/bin" \
         "$HOME/.local/share/applications" \
         "$HOME/.local/share/icons/hicolor/scalable/apps"

install -m 755 "$ROOT_DIR/target/release/zenterm" "$HOME/.local/bin/zenterm"
install -m 644 "$ROOT_DIR/assets/dev.zenterm.Terminal.desktop" \
  "$HOME/.local/share/applications/dev.zenterm.Terminal.desktop"
# The full path, so the menu entry also works where ~/.local/bin is not in the PATH.
sed -i "s|^Exec=zenterm|Exec=$HOME/.local/bin/zenterm|" \
  "$HOME/.local/share/applications/dev.zenterm.Terminal.desktop"
install -m 644 "$ROOT_DIR/assets/dev.zenterm.Terminal.svg" \
  "$HOME/.local/share/icons/hicolor/scalable/apps/dev.zenterm.Terminal.svg"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" || true
fi

echo "Installed zenterm to $HOME/.local/bin/zenterm"
