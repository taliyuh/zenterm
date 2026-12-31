#!/usr/bin/env bash
# Builds the signed apt repository that installed copies of zenterm get their updates from.
# usage: APT_SIGNING_KEY=... scripts/apt-repo.sh <folder with .deb files> <new folder>
#   APT_SIGNING_KEY        the private key itself (gpg --export-secret-keys --armor), without a passphrase
#   ZENTERM_APT_KEY=path   check the signature with this public key instead of the one in assets
# Needs apt-utils and gnupg.
set -euo pipefail

die() { echo "apt-repo.sh: $*" >&2; exit 1; }

[ $# = 2 ] || die "usage: scripts/apt-repo.sh <folder with .deb files> <new folder>"
[ -n "${APT_SIGNING_KEY:-}" ] ||
  die "APT_SIGNING_KEY is empty. In GitHub, add it under Settings > Secrets and variables > Actions."
PUBLIC_KEY=$(realpath "${ZENTERM_APT_KEY:-$(dirname "${BASH_SOURCE[0]}")/../assets/zenterm-archive-keyring.gpg}")
[ -f "$PUBLIC_KEY" ] || die "there is no public key at $PUBLIC_KEY"

GNUPGHOME=$(mktemp -d)
export GNUPGHOME
trap 'gpgconf --kill gpg-agent; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --import <<<"$APT_SIGNING_KEY" || die "APT_SIGNING_KEY is not a usable private key"

# --- packages -----------------------------------------------------------
umask 022
mkdir "$2"
mkdir "$2/pool"
cp "$1"/*.deb "$2/pool/"
cd "$2"
BINARY=dists/stable/main/binary-amd64
mkdir -p "$BINARY"
apt-ftparchive --arch amd64 packages pool >"$BINARY/Packages"
[ -s "$BINARY/Packages" ] || die "found no amd64 packages in $1"
gzip -9nk "$BINARY/Packages"

# --- signature ----------------------------------------------------------
cd dists/stable
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=zenterm \
  -o APT::FTPArchive::Release::Label=zenterm \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Components=main \
  -o APT::FTPArchive::Release::Architectures=amd64 \
  release . >"$GNUPGHOME/Release"
mv "$GNUPGHOME/Release" Release # written elsewhere first, or it would list itself
sign() { gpg --batch --digest-algo SHA512 "$@" Release || die "cannot sign. Does the key have a passphrase?"; }
sign --clearsign --output InRelease
sign --armor --detach-sign --output Release.gpg

# The .deb files carry the public key, so a repository signed with another one would lock everybody out.
gpgv --quiet --keyring "$PUBLIC_KEY" InRelease && gpgv --quiet --keyring "$PUBLIC_KEY" Release.gpg Release ||
  die "APT_SIGNING_KEY does not belong to $PUBLIC_KEY"

grep -E '^(Package|Version):' "$OLDPWD/$BINARY/Packages"
