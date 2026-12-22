#!/usr/bin/env bash
# Build the StarBox desktop app (native window, no browser).
# macOS: StarBox.app + .dmg; Linux: .deb + .AppImage; Windows: NSIS .exe installer.
# Output goes to desktop/src-tauri/target/release/bundle/.
# Usage: ./build-desktop.sh                         # native build for this OS
#        ./build-desktop.sh universal-apple-darwin  # macOS: Apple Silicon + Intel
# Requires: Rust (rustup), python3, and platform build tools (Xcode Command
# Line Tools on macOS; WebKitGTK 4.1 and related dev packages on Linux).
set -euo pipefail
cd "$(dirname "$0")"

os="$(uname)"
if ! command -v cargo >/dev/null; then
  echo "Rust isn't installed. Get it from https://rustup.rs then re-run." >&2
  exit 1
fi
if [ "$os" = "Darwin" ] && ! xcode-select -p >/dev/null 2>&1; then
  echo "Xcode Command Line Tools aren't installed. Run: xcode-select --install" >&2
  exit 1
fi
if command -v python3 >/dev/null && python3 -c 'import sys' >/dev/null 2>&1; then
  python=python3
elif command -v python >/dev/null && python -c 'import sys' >/dev/null 2>&1; then
  python=python
else
  echo "python3 is required to generate the app icon." >&2
  exit 1
fi
target="${1:-}"
case "$target" in
  ""|"universal-apple-darwin") ;;
  *)
    echo "Usage: $0 [universal-apple-darwin]" >&2
    exit 2
    ;;
esac
bundles=""
case "$os" in
  Darwin) ;;
  Linux) bundles="deb,appimage" ;;
  MINGW*|MSYS*|CYGWIN*) bundles="nsis" ;;
  *)
    echo "Unsupported OS: $os" >&2
    exit 1
    ;;
esac
if [ "$target" = "universal-apple-darwin" ]; then
  if [ "$os" != "Darwin" ]; then
    echo "Universal macOS builds require macOS." >&2
    exit 1
  fi
  if ! command -v rustup >/dev/null; then
    echo "rustup is required to add the universal build targets." >&2
    exit 1
  fi
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
fi
tauri_ver="$(cargo tauri --version 2>/dev/null || true)"
case "$tauri_ver" in
  *" 2."*) ;;
  *)
    echo "Installing the Tauri CLI v2 (one time, takes a few minutes)…"
    cargo install tauri-cli --version "^2" --locked
    ;;
esac


# App icon: the StarBox logo (static/starbox.svg) on an ink tile, built on
# Apple's macOS icon grid: a 1024px canvas with an 824px squircle centered
# (100px margin) with continuous corners and a soft shadow underneath. The
# square SVG lets `cargo tauri icon` rasterize every icon size.
"$python" - <<'PYEOF'
import math, os, re
src = open("static/starbox.svg").read()
vb = re.search(r'viewBox="([\d.\s]+)"', src).group(1).split()
lw, lh = float(vb[2]), float(vb[3])
inner = re.search(r"<svg[^>]*>(.*)</svg>\s*$", src, re.S).group(1)
CANVAS, INSET, RADIUS, SMOOTHING = 1024, 100, 185.4, 0.6
SIDE = CANVAS - 2 * INSET
LOGO = 0.60  # logo height as a share of the tile, leaving even padding

def squircle(w, h, r, smoothing):
    # Figma-style corner smoothing, so the corners are continuous curves and
    # flow into the straight edges instead of meeting them at a sharp arc.
    p = (1 + smoothing) * r
    arc = math.radians(90 * (1 - smoothing))
    arc_len = math.sin(arc / 2) * r * math.sqrt(2)
    alpha = (math.pi / 2 - arc) / 2
    p3p4 = r * math.tan(alpha / 2)
    beta = math.radians(45 * smoothing)
    c = p3p4 * math.cos(beta)
    d = c * math.tan(beta)
    b = (p - arc_len - c - d) / 3
    a = 2 * b
    f = lambda v: f"{v:.4f}"
    return " ".join([
        f"M {f(w - p)} 0",
        f"c {f(a)} 0 {f(a + b)} 0 {f(a + b + c)} {f(d)}",
        f"a {f(r)} {f(r)} 0 0 1 {f(arc_len)} {f(arc_len)}",
        f"c {f(d)} {f(c)} {f(d)} {f(b + c)} {f(d)} {f(a + b + c)}",
        f"L {f(w)} {f(h - p)}",
        f"c 0 {f(a)} 0 {f(a + b)} {f(-d)} {f(a + b + c)}",
        f"a {f(r)} {f(r)} 0 0 1 {f(-arc_len)} {f(arc_len)}",
        f"c {f(-c)} {f(d)} {f(-(b + c))} {f(d)} {f(-(a + b + c))} {f(d)}",
        f"L {f(p)} {f(h)}",
        f"c {f(-a)} 0 {f(-(a + b))} 0 {f(-(a + b + c))} {f(-d)}",
        f"a {f(r)} {f(r)} 0 0 1 {f(-arc_len)} {f(-arc_len)}",
        f"c {f(-d)} {f(-c)} {f(-d)} {f(-(b + c))} {f(-d)} {f(-(a + b + c))}",
        f"L 0 {f(p)}",
        f"c 0 {f(-a)} 0 {f(-(a + b))} {f(d)} {f(-(a + b + c))}",
        f"a {f(r)} {f(r)} 0 0 1 {f(arc_len)} {f(-arc_len)}",
        f"c {f(c)} {f(-d)} {f(b + c)} {f(-d)} {f(a + b + c)} {f(-d)}",
        "Z",
    ])

s = SIDE * LOGO / lh
tx, ty = INSET + (SIDE - lw * s) / 2, INSET + (SIDE - SIDE * LOGO) / 2
tile = squircle(SIDE, SIDE, RADIUS, SMOOTHING)
wrap = ('<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024" viewBox="0 0 1024 1024">\n'
        '<defs><filter id="tile-shadow" x="-20%" y="-20%" width="140%" height="140%" color-interpolation-filters="sRGB">\n'
        '<feGaussianBlur in="SourceAlpha" stdDeviation="18" result="blur"/>\n'
        '<feOffset in="blur" dx="0" dy="10" result="offset"/>\n'
        '<feFlood flood-color="#000000" flood-opacity="0.32" result="color"/>\n'
        '<feComposite in="color" in2="offset" operator="in" result="shadow"/>\n'
        '<feMerge><feMergeNode in="shadow"/><feMergeNode in="SourceGraphic"/></feMerge>\n'
        '</filter></defs>\n'
        f'<g transform="translate({INSET} {INSET})"><path d="{tile}" fill="#0b0d14" filter="url(#tile-shadow)"/></g>\n'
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
if [ -n "$target" ]; then
  cargo tauri build --target "$target"
  bundle="target/$target/release/bundle"
elif [ -n "$bundles" ]; then
  cargo tauri build --bundles "$bundles"
  bundle="target/release/bundle"
else
  cargo tauri build
  bundle="target/release/bundle"
fi
echo
echo "Done:"
case "$os" in
  Darwin)
    echo "  App: $(pwd)/$bundle/macos/StarBox.app"
    echo "  DMG: $(pwd)/$bundle/dmg/"
    ;;
  Linux)
    echo "  DEB: $(pwd)/$bundle/deb/"
    echo "  AppImage: $(pwd)/$bundle/appimage/"
    ;;
  MINGW*|MSYS*|CYGWIN*)
    echo "  Installer: $(pwd -W 2>/dev/null || pwd)/$bundle/nsis/"
    ;;
esac
