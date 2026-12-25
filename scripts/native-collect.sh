#!/usr/bin/env bash
# Copies what `cargo packager` built under the names a release uses (no spaces: GitHub would turn them into
# dots). scripts/native-manifest.mjs expects these names, and scripts/native-sign.sh signs the files the
# updater downloads. The shipping edition's names are those of the Tauri app's releases.
#
#   scripts/native-collect.sh <preview|shipping> <macos|windows|linux> <packager out dir> <dist dir> <version>
set -euo pipefail

edition=$1 platform=$2 out=$3 dist=$4 version=$5
mkdir -p "$dist"

take() { cp "$out/$1" "$dist/$2"; }

# What the updater installs from. Without macOS metadata, which it would unpack as files.
archive() {
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -czf "$dist/$2" -C "$out" "$1"
}

case "$edition-$platform" in
  preview-macos)
    take "Baton Preview_${version}_aarch64.dmg" "Baton-Preview_${version}_aarch64.dmg"
    archive "Baton Preview.app" "Baton-Preview_${version}_aarch64.app.tar.gz"
    ;;
  preview-windows)
    take "baton-native_${version}_x64-setup.exe" "Baton-Preview_${version}_x64-setup.exe"
    ;;
  preview-linux)
    take "baton-native_${version}_amd64.deb" "baton-preview_${version}_amd64.deb"
    take "baton-native_${version}_x86_64.AppImage" "Baton-Preview_${version}_x86_64.AppImage"
    ;;
  shipping-macos)
    take "Baton_${version}_aarch64.dmg" "Baton_${version}_aarch64.dmg"
    archive "Baton.app" "Baton_aarch64.app.tar.gz"
    ;;
  shipping-windows)
    take "baton_${version}_x64-setup.exe" "Baton_${version}_x64-setup.exe"
    ;;
  shipping-linux)
    take "baton_${version}_amd64.deb" "Baton_${version}_amd64.deb"
    take "baton_${version}_x86_64.AppImage" "Baton_${version}_amd64.AppImage"
    ;;
  *)
    echo "unknown edition or platform: $edition $platform" >&2
    exit 1
    ;;
esac
ls -l "$dist"
