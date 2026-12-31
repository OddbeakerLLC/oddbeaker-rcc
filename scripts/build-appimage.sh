#!/usr/bin/env bash
# Build the RCC AppImage (G4 Linux packaging) — the GitHub-Releases-friendly
# Linux artifact per the operator-approved installer/GUI plan.
#
# Assembles an AppDir (AppRun -> rcc-app, desktop file, hicolor icons, all
# three binaries) and runs appimagetool. appimagetool is not packaged by most
# distros; the script uses $APPIMAGETOOL if set, else downloads the official
# continuous-build AppImage into /tmp (self-contained tool run, no install)
# and executes it with --appimage-extract-and-run so no FUSE is needed.
#
# Usage: scripts/build-appimage.sh [output-dir]
# BIN_DIR overrides the binary directory (CI release builds use
# target/<target>/release).
set -euo pipefail

cd "$(dirname "$0")/.."
out_dir="${1:-.}"
bin_dir="${BIN_DIR:-target/release}"
version=$(cargo metadata --no-deps --format-version 1 | python3 -c \
  "import json,sys; print(next(p['version'] for p in json.load(sys.stdin)['packages'] if p['name']=='rcc-app'))")

if [ "${FORCE_BUILD:-0}" = "1" ] || [ ! -x "$bin_dir/rcc-app" ]; then
  cargo build --release --workspace
fi

appdir="target/appimage-staging/RCC.AppDir"
rm -rf "$appdir"
install -d "$appdir/usr/bin" \
  "$appdir/usr/share/applications" \
  "$appdir/usr/share/icons/hicolor/32x32/apps" \
  "$appdir/usr/share/icons/hicolor/48x48/apps"

install -m 755 "$bin_dir/rcc-app"   "$appdir/usr/bin/"
install -m 755 "$bin_dir/rcc-agent" "$appdir/usr/bin/"
install -m 755 "$bin_dir/rcc-cli"   "$appdir/usr/bin/"
ln -s usr/bin/rcc-app "$appdir/AppRun"

# AppImage desktop file: relative Exec (the AppRun dir is on PATH inside the
# mounted AppImage); the deb ships its own absolute-path variant.
sed 's|^Exec=.*|Exec=rcc-app|' packaging/linux/rcc.desktop > "$appdir/rcc.desktop"
install -m 644 "$appdir/rcc.desktop" "$appdir/usr/share/applications/rcc.desktop"
install -m 644 packaging/linux/rcc-32.png "$appdir/rcc.png"
install -m 644 packaging/linux/rcc-32.png "$appdir/usr/share/icons/hicolor/32x32/apps/rcc.png"
install -m 644 packaging/linux/rcc-48.png "$appdir/usr/share/icons/hicolor/48x48/apps/rcc.png"
ln -s rcc.png "$appdir/.DirIcon"

tool="${APPIMAGETOOL:-/tmp/appimagetool-x86_64.AppImage}"
if [ ! -x "$tool" ]; then
  echo "downloading appimagetool to $tool ..."
  curl -fL -o "$tool" \
    https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$tool"
fi

mkdir -p "$out_dir"
out="$out_dir/RCC-${version}-x86_64.AppImage"
"$tool" --appimage-extract-and-run --no-appstream "$appdir" "$out"
echo "created: $out"
