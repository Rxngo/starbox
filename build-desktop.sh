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


# App icon is generated (the repo sync is text-only): amber star on ink.
python3 - <<'PYEOF'
import struct, zlib, math, os
W=1024; cx=cy=W/2; R=W*0.36; r=R*0.45; pts=[]
for i in range(10):
    ang=-math.pi/2 + i*math.pi/5; rad=R if i%2==0 else r
    pts.append((cx+rad*math.cos(ang), cy+rad*math.sin(ang)))
def inside(x,y):
    c=False; j=len(pts)-1
    for i in range(len(pts)):
        xi,yi=pts[i]; xj,yj=pts[j]
        if ((yi>y)!=(yj>y)) and (x < (xj-xi)*(y-yi)/(yj-yi)+xi): c=not c
        j=i
    return c
raw=b""
for y in range(W):
    raw+=b"\x00"
    for x in range(W):
        m=128
        corner=(x<m and y<m and (x-m)**2+(y-m)**2>m*m) or (x>W-m and y<m and (x-(W-m))**2+(y-m)**2>m*m) or (x<m and y>W-m and (x-m)**2+(y-(W-m))**2>m*m) or (x>W-m and y>W-m and (x-(W-m))**2+(y-(W-m))**2>m*m)
        raw+=bytes((0,0,0,0)) if corner else bytes((242,194,48,255)) if inside(x,y) else bytes((11,13,20,255))
def chunk(t,data):
    return struct.pack(">I",len(data))+t+data+struct.pack(">I",zlib.crc32(t+data)&0xffffffff)
png=b"\x89PNG\r\n\x1a\n"+chunk(b"IHDR",struct.pack(">IIBBBBB",W,W,8,6,0,0,0))+chunk(b"IDAT",zlib.compress(raw,6))+chunk(b"IEND",b"")
os.makedirs("desktop/src-tauri/icons", exist_ok=True)
open("desktop/src-tauri/icons/icon.png","wb").write(png)
PYEOF

# Turn the 1024px source into the full desktop icon set (icon.icns, icon.ico,
# PNGs). tauri-bundler rejects a lone 1024px icon.png with "No matching IconType".
# Mobile icons aren't used by this desktop app.
(cd desktop/src-tauri && cargo tauri icon icons/icon.png)
rm -rf desktop/src-tauri/icons/android desktop/src-tauri/icons/ios

cd desktop/src-tauri
cargo tauri build
echo
echo "Done:"
echo "  App: $(pwd)/target/release/bundle/macos/StarYard.app"
echo "  DMG: $(pwd)/target/release/bundle/dmg/"
