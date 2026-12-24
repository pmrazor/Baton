#!/usr/bin/env bash
# Copies what `cargo packager` built for Baton Preview under the names a release uses (no spaces:
# GitHub would turn them into dots). scripts/native-manifest.mjs expects these names.
#
#   scripts/native-collect.sh <macos|windows|linux> <packager out dir> <dist dir> <version> <signed|unsigned>
set -euo pipefail

platform=$1 out=$2 dist=$3 version=$4 signed=$5
mkdir -p "$dist"

take() { cp "$out/$1" "$dist/$2"; }
# The file the updater downloads, with its signature when the build was signed.
updatable() {
  take "$1" "$2"
  if [ "$signed" = signed ]; then take "$1.sig" "$2.sig"; fi
}

case "$platform" in
  macos)
    take "Baton Preview_${version}_aarch64.dmg" "Baton-Preview_${version}_aarch64.dmg"
    # The .app.tar.gz only exists once it was signed.
    if [ "$signed" = signed ]; then updatable "Baton Preview.app.tar.gz" "Baton-Preview_${version}_aarch64.app.tar.gz"; fi
    ;;
  windows)
    updatable "baton-native_${version}_x64-setup.exe" "Baton-Preview_${version}_x64-setup.exe"
    ;;
  linux)
    take "baton-native_${version}_amd64.deb" "baton-preview_${version}_amd64.deb"
    updatable "baton-native_${version}_x86_64.AppImage" "Baton-Preview_${version}_x86_64.AppImage"
    ;;
  *)
    echo "unknown platform: $platform" >&2
    exit 1
    ;;
esac
ls -l "$dist"
