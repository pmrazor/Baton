#!/usr/bin/env bash
# Copies what `cargo packager` built for Baton Preview under the names a release uses (no spaces:
# GitHub would turn them into dots). scripts/native-manifest.mjs expects these names, and
# scripts/native-sign.sh signs the files the updater downloads.
#
#   scripts/native-collect.sh <macos|windows|linux> <packager out dir> <dist dir> <version>
set -euo pipefail

platform=$1 out=$2 dist=$3 version=$4
mkdir -p "$dist"

take() { cp "$out/$1" "$dist/$2"; }

case "$platform" in
  macos)
    take "Baton Preview_${version}_aarch64.dmg" "Baton-Preview_${version}_aarch64.dmg"
    # What the updater installs from. Without macOS metadata, which it would unpack as files.
    COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -czf "$dist/Baton-Preview_${version}_aarch64.app.tar.gz" \
      -C "$out" "Baton Preview.app"
    ;;
  windows)
    take "baton-native_${version}_x64-setup.exe" "Baton-Preview_${version}_x64-setup.exe"
    ;;
  linux)
    take "baton-native_${version}_amd64.deb" "baton-preview_${version}_amd64.deb"
    take "baton-native_${version}_x86_64.AppImage" "Baton-Preview_${version}_x86_64.AppImage"
    ;;
  *)
    echo "unknown platform: $platform" >&2
    exit 1
    ;;
esac
ls -l "$dist"
