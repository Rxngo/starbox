#!/usr/bin/env bash
# Build the StarYard desktop app (native window, no browser).
# macOS: produces StarYard.app + .dmg under desktop/src-tauri/target/release/bundle/
# Requires: Rust (rustup) and Xcode Command Line Tools on macOS.
set -euo pipefail
cd "$(dirname "$0")"

if ! command -v cargo >/dev/null; then
  echo "Rust isn't installed. Get it from https://rustup.rs then re-run." >&2
  exit 1
fi
if [ "$(uname)" = "Darwin" ] && ! xcode-select -p >/dev/null 2>&1; then
  echo "Xcode Command Line Tools aren't installed. Run: xcode-select --install" >&2
  exit 1
fi
if ! command -v python3 >/dev/null; then
  echo "python3 is required to generate the app icon." >&2
  exit 1
fi
tauri_ver="$(cargo tauri --version 2>/dev/null || true)"
case "$tauri_ver" in
  *" 2."*) ;;
  *)
    echo "Installing the Tauri CLI v2 (one time, takes a few minutes)…"
    cargo install tauri-cli --version "^2" --locked
    ;;
esac


# App icon: the StarYard logo (static/staryard.svg) on an ink rounded tile,
# wrapped in a square SVG so `cargo tauri icon` rasterizes every icon size.
python3 - <<'PYEOF'
import os, re
src = open("static/staryard.svg").read()
vb = re.search(r'viewBox="([\d.\s]+)"', src).group(1).split()
lw, lh = float(vb[2]), float(vb[3])
inner = re.search(r"<svg[^>]*>(.*)</svg>\s*$", src, re.S).group(1)
W, H, R = 1024, 820, 128
s = H / lh
tx, ty = (W - lw * s) / 2, (W - H) / 2
wrap = ('<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">\n'
        f'<rect x="0" y="0" width="1024" height="1024" rx="{R}" fill="#0b0d14"/>\n'
        f'<g transform="translate({tx:.2f} {ty:.2f}) scale({s:.6f})">{inner}</g>\n</svg>\n')
os.makedirs("desktop/src-tauri/icons", exist_ok=True)
open("desktop/src-tauri/icons/icon.svg", "w").write(wrap)
PYEOF

# Turn the 1024px source into the full desktop icon set (icon.icns, icon.ico,
# PNGs). tauri-bundler rejects a lone 1024px icon.png with "No matching IconType".
# Mobile icons aren't used by this desktop app.
(cd desktop/src-tauri && cargo tauri icon icons/icon.svg)
rm -rf desktop/src-tauri/icons/android desktop/src-tauri/icons/ios

cd desktop/src-tauri
cargo tauri build
echo
echo "Done:"
echo "  App: $(pwd)/target/release/bundle/macos/StarYard.app"
echo "  DMG: $(pwd)/target/release/bundle/dmg/"
