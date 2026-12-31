#!/usr/bin/env bash
# Builds the release files into target/dist:
#   zenterm_<version>_<arch>.deb       for Ubuntu 26.04 and newer
#   zenterm-<version>-<arch>.tar.gz    for other distributions, with its own install.sh
#   SHA256SUMS
# usage: scripts/package.sh
#   ZENTERM_BIN=path       package this binary instead of building one
#   ZENTERM_APT_KEY=path   ship this public key instead of the one in assets
# Needs dpkg-dev on top of the build dependencies in the README.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
ROOT=$PWD
OUT=$ROOT/target/dist
APP=dev.zenterm.Terminal
MAINTAINER="taliyuh <taliyuh@users.noreply.github.com>"
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
ARCH=$(dpkg --print-architecture)
MACHINE=$(uname -m)
APT_KEY=${ZENTERM_APT_KEY:-assets/zenterm-archive-keyring.gpg}

# apt takes only a binary public key under this name. The first byte tells it from
# an armored one, and from a private one, which must never be shipped.
case "$(od -An -tx1 -N1 "$APT_KEY")" in
  " 98" | " 99" | " c6") ;;
  *) echo "$APT_KEY is not a binary public key (gpg --export)" >&2; exit 1 ;;
esac

if [ -z "${ZENTERM_BIN:-}" ]; then
  cargo build --release --locked --package zenterm-app
  ZENTERM_BIN=target/release/zenterm
fi

rm -rf "$OUT"
mkdir -p "$OUT"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
umask 022

# --- .deb ---------------------------------------------------------------
DEB=$WORK/deb
install -Dm755 "$ZENTERM_BIN" "$DEB/usr/bin/zenterm"
install -Dm644 "assets/$APP.desktop" "$DEB/usr/share/applications/$APP.desktop"
install -Dm644 "assets/$APP.svg" "$DEB/usr/share/icons/hicolor/scalable/apps/$APP.svg"
install -Dm644 LICENSE "$DEB/usr/share/doc/zenterm/copyright"
# With these two, apt finds later versions by itself (scripts/apt-repo.sh).
install -Dm644 assets/debian/zenterm.sources "$DEB/etc/apt/sources.list.d/zenterm.sources"
install -Dm644 "$APT_KEY" "$DEB/usr/share/keyrings/zenterm-archive-keyring.gpg"
printf 'zenterm (%s) stable; urgency=medium\n\n  * Changes: https://github.com/taliyuh/zenterm/releases\n\n -- %s  %s\n' \
  "$VERSION" "$MAINTAINER" "$(LC_ALL=C date -R)" | gzip -9n >"$DEB/usr/share/doc/zenterm/changelog.gz"

# dpkg-shlibdeps reads the linked libraries from the binary and turns them into
# package names with the lowest version that has every symbol zenterm uses.
mkdir -p "$WORK/debian"
printf 'Source: zenterm\nPackage: zenterm\nArchitecture: any\n' >"$WORK/debian/control"
DEPENDS=$(cd "$WORK" && dpkg-shlibdeps -O "$DEB/usr/bin/zenterm" 2>/dev/null |
  sed -n 's/^shlibs:Depends=//p')
[ -n "$DEPENDS" ] || { echo "dpkg-shlibdeps found no dependencies" >&2; exit 1; }

mkdir -p "$DEB/DEBIAN"
install -m755 assets/debian/preinst assets/debian/postrm "$DEB/DEBIAN/"
echo /etc/apt/sources.list.d/zenterm.sources >"$DEB/DEBIAN/conffiles"
cat >"$DEB/DEBIAN/control" <<CONTROL
Package: zenterm
Version: $VERSION
Architecture: $ARCH
Maintainer: $MAINTAINER
Installed-Size: $(du -sk --exclude=DEBIAN "$DEB" | cut -f1)
Depends: $DEPENDS, libegl1, libfontconfig1
Recommends: fonts-firacode
Section: x11
Priority: optional
Homepage: https://github.com/taliyuh/zenterm
Description: calm terminal that helps you type less
 zenterm suggests the rest of a command while you type, searches everything
 you have run, splits the window into panes you can drag around, and shows
 at a glance when a shell runs in a container, over SSH or as root.
 .
 It is written in Rust with GTK 4 and libadwaita, and draws text on the GPU.
CONTROL
dpkg-deb --root-owner-group --build "$DEB" "$OUT/zenterm_${VERSION}_${ARCH}.deb" >/dev/null

# --- tarball ------------------------------------------------------------
NAME=zenterm-$VERSION-$MACHINE
TAR=$WORK/$NAME
install -Dm755 "$ZENTERM_BIN" "$TAR/bin/zenterm"
install -Dm644 "assets/$APP.desktop" "$TAR/share/applications/$APP.desktop"
install -Dm644 "assets/$APP.svg" "$TAR/share/icons/hicolor/scalable/apps/$APP.svg"
install -Dm644 LICENSE "$TAR/LICENSE"
install -Dm755 scripts/install-prebuilt.sh "$TAR/install.sh"
tar -C "$WORK" --owner=0 --group=0 --sort=name -czf "$OUT/$NAME.tar.gz" "$NAME"

(cd "$OUT" && sha256sum -- * >SHA256SUMS && cat SHA256SUMS)
