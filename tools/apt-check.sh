#!/bin/sh
# Install Recursa with apt in clean Debian and Ubuntu containers, from a repository signed with a throwaway key.
# Usage: tools/apt-check.sh <folder with this machine's .deb>. Needs Docker, Python, gpg and apt-utils.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"

if [ "${2:-}" != inside ]; then
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  mkdir "$tmp/old" "$tmp/www"
  # The same package under a lower version, to update from.
  dpkg-deb -R "$1"/recursa_*.deb "$tmp/unpacked"
  sed -i 's/^Version: .*/Version: 0.0.1/' "$tmp/unpacked/DEBIAN/control"
  dpkg-deb --root-owner-group -b "$tmp/unpacked" "$tmp/old/recursa_0.0.1_$(dpkg --print-architecture).deb"
  for key in good bad; do
    export GNUPGHOME="$tmp/$key"
    mkdir -m 700 "$GNUPGHOME"
    gpg --batch --quiet --passphrase '' --quick-gen-key "Recursa test ($key)" ed25519 sign 1d
    "$here/apt-repo.sh" "$1" "$tmp/www/$key" "http://127.0.0.1:8098/$key"
  done
  GNUPGHOME="$tmp/good" "$here/apt-repo.sh" "$tmp/old" "$tmp/www/old" http://127.0.0.1:8098/old
  python3 -I -m http.server 8098 --bind 127.0.0.1 --directory "$tmp/www" 2>/dev/null &
  trap 'kill $!; rm -rf "$tmp"' EXIT
  for image in debian:12-slim debian:13-slim ubuntu:22.04 ubuntu:24.04; do
    echo "== $image"
    docker run --rm --network host -v "$here:/tools:ro" -v "$tmp/www/old/recursa.sources:/recursa.sources:ro" \
      "$image" sh /tools/apt-check.sh - inside
  done
  exit
fi

export DEBIAN_FRONTEND=noninteractive
sources=/etc/apt/sources.list.d/recursa.sources
version() { dpkg-query -W -f '${Version}' recursa; }

# The right key, but a repository that another key signed.
sed 's,:8098/old,:8098/bad,' /recursa.sources >"$sources"
apt-get update || true
if apt-get install -y recursa; then
  echo "installed from a repository signed with another key"
  exit 1
fi

cp /recursa.sources "$sources"
apt-get update -qq
apt-get install -y -qq recursa >/dev/null
[ "$(version)" = 0.0.1 ]
useradd -m user
su user -c 'recursa -V && recursa trace 1.1.1.1'

sed -i 's,:8098/old,:8098/good,' "$sources"
apt-get update -qq
apt-get upgrade -y -qq >/dev/null
[ "$(version)" != 0.0.1 ]
su user -c 'recursa trace 1.1.1.1 && recursa run --resolvers cloudflare --samples 5 --latency-only'

apt-get remove -y -qq recursa >/dev/null
[ ! -e /usr/bin/recursa ]
