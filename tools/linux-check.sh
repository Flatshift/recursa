#!/bin/sh
# Install the Linux binary with tools/install.sh in a clean container of each distribution, and run it.
# Usage: tools/linux-check.sh <folder with recursa-linux-<arch>.tar.gz>. Needs Docker and Python.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"

if [ "${2:-}" != inside ]; then
  www=$(mktemp -d)
  cp "$1"/recursa-linux-*.tar.gz "$www"
  (cd "$www" && sha256sum -- *.tar.gz >SHA256SUMS)
  mkdir "$www/bad"
  cp "$www"/*.tar.gz "$www/bad"
  sed 's/^......../00000000/' "$www/SHA256SUMS" >"$www/bad/SHA256SUMS"
  python3 -I -m http.server 8099 --bind 127.0.0.1 --directory "$www" 2>/dev/null &
  trap 'kill $!; rm -rf "$www"' EXIT
  for image in debian:12-slim fedora:latest alpine:latest; do
    echo "== $image"
    docker run --rm --network host -v "$here:/tools:ro" "$image" sh /tools/linux-check.sh - inside
  done
  exit
fi

# Debian's image has no downloader, Fedora's has curl, and Alpine's has only BusyBox's wget. Debian stays without
# ca-certificates, as minimal systems are, so this also checks that Recursa starts there.
if command -v apt-get >/dev/null; then
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends curl libcap2-bin iproute2 >/dev/null
  [ ! -e /etc/ssl/certs/ca-certificates.crt ]
fi
# Fedora's image has no su.
if command -v dnf >/dev/null; then dnf install -y -q util-linux >/dev/null; fi
bin="$HOME/.local/bin/recursa"

if RECURSA_FROM=http://127.0.0.1:8099/bad sh /tools/install.sh; then
  echo "installed a file that fails its checksum"
  exit 1
fi
[ ! -e "$bin" ]
export RECURSA_FROM=http://127.0.0.1:8099
sh /tools/install.sh
"$bin" calibrate
"$bin" run --resolvers cloudflare --samples 5 --latency-only

# Update while it runs, then load the interface from the copy that was running.
"$bin" --no-open --port 7353 2>/tmp/log &
pid=$!
sleep 3
sh /tools/install.sh
get() { if command -v curl >/dev/null; then curl -fsS "$1"; else wget -qO- "$1"; fi; }
get http://127.0.0.1:7353/ | grep -qi '<title>recursa'
kill "$pid"
cat /tmp/log

# Tracing is refused without the permission, and offered once the printed command has run.
if command -v setcap >/dev/null; then
  useradd -m user
  install -D -o user "$bin" /home/user/recursa
  if su user -c '/home/user/recursa trace 1.1.1.1'; then
    echo "traced without the permission"
    exit 1
  fi
  setcap cap_net_raw+ep /home/user/recursa
  su user -c '/home/user/recursa trace 1.1.1.1'
fi
