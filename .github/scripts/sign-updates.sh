#!/usr/bin/env bash
set -euo pipefail
: "${TAURI_SIGNING_PRIVATE_KEY:?Missing StarBox updater signing key}"
version="${GITHUB_REF_NAME#v}"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
for package in "$@"; do
  cargo tauri signer sign --app-version "$version" "$package" >/dev/null
  test -s "$package.sig"
done
