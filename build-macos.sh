#!/usr/bin/env bash
# Build StarBox for macOS — Apple Silicon, Intel, or a universal binary.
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
    target/aarch64-apple-darwin/release/starbox \
    target/x86_64-apple-darwin/release/starbox \
    -output dist/starbox
  echo "Universal binary: dist/starbox"
  lipo -info dist/starbox
  echo "Run it with: ./dist/starbox"
else
  cargo build --release
  echo "Binary: target/release/starbox ($(uname -m))"
  echo "Run it with: ./target/release/starbox"
fi
