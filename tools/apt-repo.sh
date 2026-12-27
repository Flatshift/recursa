#!/bin/sh
# Build a signed apt repository, and the recursa.sources file that adds it to a system with the public key inside.
# Usage: tools/apt-repo.sh <folder with .deb files> <output folder> [address]
# Signs with the only key in the GnuPG home. Needs apt-ftparchive (apt-utils) and gpg.
set -eu
url="${3:-https://flatshift.github.io/recursa/}"
release=$(mktemp)
trap 'rm -f "$release"' EXIT

mkdir -p "$2/pool"
cp "$1"/*.deb "$2/pool"
cd "$2"
for arch in amd64 arm64; do
  dir="dists/stable/main/binary-$arch"
  mkdir -p "$dir"
  apt-ftparchive --arch "$arch" packages pool >"$dir/Packages"
  gzip -9nk "$dir/Packages"
done
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=Recursa \
  -o APT::FTPArchive::Release::Label=Recursa \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Architectures="amd64 arm64" \
  -o APT::FTPArchive::Release::Components=main \
  release dists/stable >"$release"
gpg --batch --clearsign --output dists/stable/InRelease "$release"

key=$(gpg --batch --armor --export)
[ -n "$key" ]
{
  printf 'Types: deb\nURIs: %s\nSuites: stable\nComponents: main\nSigned-By:\n' "$url"
  echo "$key" | sed 's/^$/./; s/^/ /'
} >recursa.sources
