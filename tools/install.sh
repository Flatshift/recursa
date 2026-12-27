#!/bin/sh
# Install the Recursa command line on Linux, or update it, for the current user and without root:
#   curl -fsSL https://github.com/Flatshift/recursa/releases/latest/download/install.sh | sh
# It goes to ~/.local/bin. RECURSA_FROM reads the files from another address, which tools/linux-check.sh uses.
set -eu

fail() {
  echo "recursa: $*" >&2
  exit 1
}

fetch() {
  if command -v curl >/dev/null; then
    curl -fsSL -o "$2" "$1"
  elif command -v wget >/dev/null; then
    wget -qO "$2" "$1"
  else
    fail "the installer needs curl or wget."
  fi || fail "could not download $1"
}

# In a function, so that a download cut short runs nothing.
main() {
  from="${RECURSA_FROM:-https://github.com/Flatshift/recursa/releases/latest/download}"
  [ "$(uname -s)" = Linux ] || fail "this installer is for Linux. For macOS and Windows: https://github.com/Flatshift/recursa/releases/latest"
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) fail "there is no download for $(uname -m). To build it: https://github.com/Flatshift/recursa#install" ;;
  esac
  file="recursa-linux-$arch.tar.gz"
  dir="$HOME/.local/bin"

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 1' HUP INT TERM
  fetch "$from/$file" "$tmp/$file"
  fetch "$from/SHA256SUMS" "$tmp/SHA256SUMS"
  want=
  while read -r sum name; do
    if [ "$name" = "$file" ]; then want=$sum; fi
  done <"$tmp/SHA256SUMS"
  got=$(sha256sum "$tmp/$file" | cut -d' ' -f1)
  [ -n "$want" ] && [ "$want" = "$got" ] || fail "$file does not match its checksum, so nothing was installed. Try again."
  tar -xzf "$tmp/$file" -C "$tmp"

  # Renamed into place, so an update works while Recursa is running.
  mkdir -p "$dir"
  cp "$tmp/recursa" "$dir/.recursa.new"
  chmod 755 "$dir/.recursa.new"
  version=$("$dir/.recursa.new" -V) || fail "the downloaded program does not run on this computer."
  mv -f "$dir/.recursa.new" "$dir/recursa"

  echo "Installed $version in $dir."
  case ":$PATH:" in
    *":$dir:"*) echo "Start it with: recursa" ;;
    *)
      echo "Start it with: $dir/recursa"
      echo "To type only recursa, add this line to your shell's startup file (such as ~/.profile):"
      # shellcheck disable=SC2016
      echo '  export PATH="$HOME/.local/bin:$PATH"'
      ;;
  esac
  echo "Tracing routes needs one more permission. To grant it, now and after each update:"
  echo "  sudo setcap cap_net_raw+ep $dir/recursa"
}

main "$@"
