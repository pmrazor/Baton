#!/usr/bin/env bash
# Signs the files the updater of either edition downloads, each into <file>.sig, with the Tauri CLI of node_modules.
# The key comes from TAURI_SIGNING_PRIVATE_KEY and TAURI_SIGNING_PRIVATE_KEY_PASSWORD (empty without a password).
#
#   scripts/native-sign.sh <dist dir> <version>
set -euo pipefail

dist=$1 version=$2
# Set even when empty: without it the CLI may ask for one.
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"

signed=0
for file in "$dist"/*.app.tar.gz "$dist"/*-setup.exe "$dist"/*.AppImage; do
  [ -f "$file" ] || continue
  npx --no-install tauri signer sign --app-version "$version" "$file" >/dev/null
  [ -s "$file.sig" ]
  signed=$((signed + 1))
done
if [ "$signed" = 0 ]; then
  echo "nothing to sign in $dist" >&2
  exit 1
fi
ls -l "$dist"
