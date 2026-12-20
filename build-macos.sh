#!/usr/bin/env bash
# Build StarYard for macOS — Apple Silicon, Intel, or a universal binary.
# Usage:
#   ./build-macos.sh            # native arch of this Mac
#   ./build-macos.sh universal  # one binary that runs on both (needs both targets)
set -euo pipefail
cd "$(dirname "$0")"

if [ "${1:-}" = "universal" ]; then
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  mkdir -p dist
  lipo -create \
    target/aarch64-apple-darwin/release/staryard \
    target/x86_64-apple-darwin/release/staryard \
    -output dist/staryard
  echo "Universal binary: dist/staryard"
  lipo -info dist/staryard
else
  cargo build --release
  echo "Binary: target/release/staryard ($(uname -m))"
fi
echo "Run it with: ./target/release/staryard   (or ./dist/staryard)"
