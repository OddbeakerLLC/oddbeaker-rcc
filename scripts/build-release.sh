#!/usr/bin/env bash
# Local release build: produces the same artifacts as the GitHub Actions
# release workflow (.github/workflows/release.yml) — one
# `rcc-<target>.zip` per target containing `rcc-agent` + `rcc-cli` +
# `rcc-app` (the Windows installer itself is built by the release workflow's
# Inno Setup step; see packaging/windows/rcc.iss).
#
# Usage:
#   scripts/build-release.sh [target]
#
# `target` defaults to the host Rust target. Run this on each OS you want
# binaries for (Linux x86_64 here, Windows x86_64 on a Windows box —
# cross-compiling the Windows MSVC target from Linux is not supported,
# ring's build script cannot cross-compile). See docs/RELEASING.md.
#
# On Windows, run under Git Bash; if `zip` is missing the script falls back
# to PowerShell's Compress-Archive.
set -euo pipefail

target="${1:-$(rustc -vV | sed -n 's/host: //p')}"
echo "building target: $target"

cargo build --release --target "$target" --workspace

out="rcc-$target.zip"
rm -f "$out"

exe1="target/$target/release/rcc-agent"
exe2="target/$target/release/rcc-cli"
exe3="target/$target/release/rcc-app"
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) exe1="$exe1.exe"; exe2="$exe2.exe"; exe3="$exe3.exe" ;;
esac

if command -v zip >/dev/null 2>&1; then
  zip -j "$out" "$exe1" "$exe2" "$exe3"
elif command -v python3 >/dev/null 2>&1; then
  python3 - "$out" "$exe1" "$exe2" "$exe3" <<'PY'
import os, sys, zipfile
out, *files = sys.argv[1:]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    for f in files:
        z.write(f, os.path.basename(f))
PY
else
  powershell.exe -NoProfile -Command "Compress-Archive -Path '$exe1','$exe2','$exe3' -DestinationPath '$out' -Force"
fi

echo "created: $out"
