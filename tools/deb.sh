#!/bin/sh
# Pack the Linux command line as a Debian package.
# Usage: tools/deb.sh <recursa binary> <amd64 or arm64> <output folder>. Needs dpkg-deb.
set -eu
here="$(cd "$(dirname "$0")/.." && pwd)"
version=$(grep -m1 '^version' "$here/Cargo.toml" | cut -d'"' -f2)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
chmod 755 "$root"

install -D -m 755 "$1" "$root/usr/bin/recursa"
install -D -m 644 "$here/LICENSE" "$root/usr/share/doc/recursa/copyright"
mkdir "$root/DEBIAN"
cat >"$root/DEBIAN/control" <<END
Package: recursa
Version: $version
Architecture: $2
Maintainer: Brian Morisette <25012811+Flatshift@users.noreply.github.com>
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libcap2-bin
Recommends: iproute2
Section: net
Priority: optional
Homepage: https://github.com/Flatshift/recursa
Description: recursive DNS benchmark
 Finds the fastest, best-placed DNS resolver for your network: latency over
 UDP, TCP, DoT and DoH, capabilities, CDN mapping, interception and
 reliability. Runs in the terminal or opens its interface in your browser.
END
cat >"$root/DEBIAN/postinst" <<'END'
#!/bin/sh
set -e
# Tracing routes needs raw sockets; ping is installed the same way. The rest works without them.
setcap cap_net_raw+ep /usr/bin/recursa || echo "recursa: could not grant cap_net_raw, so tracing routes needs root." >&2
END
chmod 755 "$root/DEBIAN/postinst"
dpkg-deb --root-owner-group -Zxz --build "$root" "$3/recursa_${version}_$2.deb"
