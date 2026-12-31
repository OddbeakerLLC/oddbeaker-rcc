#!/usr/bin/env bash
# Build the RCC .deb (Debian/Ubuntu) — G4 Linux packaging.
#
# Per the operator-approved installer/GUI plan: the deb installs the desktop
# app (rcc-app), the headless agent (rcc-agent) and the CLI (rcc-cli) to
# /usr/bin, a menu entry, hicolor icons, and a system-wide XDG autostart entry
# (/etc/xdg/autostart/rcc.desktop — autostart ON is the operator default; the
# app's "Launch at login" toggle overrides it per user via ~/.config/autostart).
#
# Usage: scripts/build-deb.sh [output-dir]
# Requires: dpkg-deb (Debian/Ubuntu), a prior `cargo build --release --workspace`
# (built automatically if missing binaries). BIN_DIR overrides the binary
# directory (CI release builds use target/<target>/release).
set -euo pipefail

cd "$(dirname "$0")/.."
out_dir="${1:-.}"
bin_dir="${BIN_DIR:-target/release}"
version=$(cargo metadata --no-deps --format-version 1 | python3 -c \
  "import json,sys; print(next(p['version'] for p in json.load(sys.stdin)['packages'] if p['name']=='rcc-app'))")

# Release binaries (skip the build when they already exist and are current
# enough for packaging tests; pass FORCE_BUILD=1 to always rebuild).
if [ "${FORCE_BUILD:-0}" = "1" ] || [ ! -x "$bin_dir/rcc-app" ]; then
  cargo build --release --workspace
fi

stage="target/deb-staging/rcc_${version}_amd64"
rm -rf "$stage"
install -d "$stage/DEBIAN" \
  "$stage/usr/bin" \
  "$stage/usr/share/applications" \
  "$stage/usr/share/icons/hicolor/32x32/apps" \
  "$stage/usr/share/icons/hicolor/48x48/apps" \
  "$stage/etc/xdg/autostart"

install -m 755 "$bin_dir/rcc-app"   "$stage/usr/bin/"
install -m 755 "$bin_dir/rcc-agent" "$stage/usr/bin/"
install -m 755 "$bin_dir/rcc-cli"   "$stage/usr/bin/"
install -m 644 packaging/linux/rcc.desktop "$stage/usr/share/applications/rcc.desktop"
install -m 644 packaging/linux/rcc-32.png "$stage/usr/share/icons/hicolor/32x32/apps/rcc.png"
install -m 644 packaging/linux/rcc-48.png "$stage/usr/share/icons/hicolor/48x48/apps/rcc.png"
# Autostart ON by default (operator decision): system-wide XDG autostart.
# The desktop entry doubles as the autostart entry (Type=Application).
install -m 644 packaging/linux/rcc.desktop "$stage/etc/xdg/autostart/rcc.desktop"

cat > "$stage/DEBIAN/control" <<EOF
Package: rcc
Version: ${version}
Section: utils
Priority: optional
Architecture: amd64
Maintainer: Oddbeaker LLC <OddbeakerLLC@users.noreply.github.com>
Depends: libc6 (>= 2.31), libx11-6, libxcursor1, libxi6, libxrandr2, libxrender1, libxkbcommon-x11-0, libgl1, libegl1
Homepage: https://github.com/OddbeakerLLC/oddbeaker-rcc
Description: Remote Computer Control — let an AI agent control this computer
 RCC gives an AI agent screen capture, mouse and keyboard control over
 TLS with a pairing token, with an on-screen consent indicator while a
 session is active and a local audit log of every action.
 .
 This package installs the desktop app (rcc-app, GUI + tray over the
 in-process agent), the headless agent (rcc-agent) and the reference
 client CLI (rcc-cli).
EOF

mkdir -p "$out_dir"
deb="$out_dir/rcc_${version}_amd64.deb"
dpkg-deb --build --root-owner-group "$stage" "$deb"
echo "created: $deb"
