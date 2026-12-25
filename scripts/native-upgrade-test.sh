#!/usr/bin/env bash
# Checks that a build of the shipping edition can replace the Tauri app (Baton 0.2.x) in place.
# Nothing is installed or launched. Windows: scripts/native-upgrade-test.ps1.
#
#   scripts/native-upgrade-test.sh macos <old .app.tar.gz> <new .app.tar.gz> <new version>
#   scripts/native-upgrade-test.sh linux <old .deb> <dist dir with the new .deb and .AppImage> <new version>
set -euo pipefail

platform=$1 old=$2 new=$3 version=$4
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

expect() { # <what> <actual> <expected>
  if [ "$2" != "$3" ]; then
    echo "$1: expected '$3', got '$2'" >&2
    exit 1
  fi
  echo "ok: $1 = $2"
}

macos() {
  plist() { plutil -extract "$2" raw -o - "$1/Contents/Info.plist"; }

  # As the old updater does it: the archive without its first path component takes the place of the bundle.
  local app="$work/Applications/Baton.app" next="$work/next" old_version
  mkdir -p "$app" "$next"
  tar -xzf "$old" -C "$app" --strip-components 1
  old_version=$(plist "$app" CFBundleShortVersionString)
  echo "old: $old_version, $(plist "$app" CFBundleIdentifier), $(plist "$app" CFBundleExecutable)"
  expect "folders in the archive" "$(tar -tzf "$new" | cut -d/ -f1 | sort -u)" "Baton.app"
  tar -xzf "$new" -C "$next" --strip-components 1

  for key in CFBundleIdentifier CFBundleExecutable CFBundleName; do
    expect "$key as before" "$(plist "$next" "$key")" "$(plist "$app" "$key")"
  done
  rm -rf "$app"
  mv "$next" "$app"

  expect "bundle id" "$(plist "$app" CFBundleIdentifier)" app.baton.desktop
  expect "executable" "$(plist "$app" CFBundleExecutable)" baton
  expect "programs in the bundle" "$(ls "$app/Contents/MacOS")" baton
  test -x "$app/Contents/MacOS/baton"
  expect "version" "$(plist "$app" CFBundleShortVersionString)" "$version"
  if [ "$old_version" = "$version" ] ||
    [ "$(printf '%s\n' "$old_version" "$version" | sort -V | tail -1)" != "$version" ]; then
    echo "$version is not newer than $old_version" >&2
    exit 1
  fi
  codesign --verify --deep --strict --verbose=2 "$app"
}

linux() {
  local deb="$new/Baton_${version}_amd64.deb" image="$new/Baton_${version}_amd64.AppImage" old_version magic
  dpkg-deb -I "$deb"
  expect "package" "$(dpkg-deb -f "$deb" Package)" "$(dpkg-deb -f "$old" Package)"
  expect "package name" "$(dpkg-deb -f "$deb" Package)" baton
  expect "version" "$(dpkg-deb -f "$deb" Version)" "$version"
  old_version=$(dpkg-deb -f "$old" Version)
  dpkg --compare-versions "$version" gt "$old_version" || { echo "$version is not newer than $old_version" >&2; exit 1; }
  echo "ok: newer than $old_version"

  dpkg-deb -x "$deb" "$work/deb"
  expect "programs in the package" "$(ls "$work/deb/usr/bin")" baton
  test -x "$work/deb/usr/bin/baton"
  expect "desktop files" "$(ls "$work/deb/usr/share/applications")" baton.desktop
  grep -Fx "StartupWMClass=app.baton.desktop" "$work/deb/usr/share/applications/baton.desktop"

  # The old updater writes this file over the running AppImage as it is.
  magic=$(od -An -tx1 -N4 "$image" | tr -d ' \n')
  expect "AppImage starts with the ELF magic" "$magic" 7f454c46
  # Workflow artifacts lose the executable bit, so whether it runs is tried by letting it unpack itself.
  cp "$image" "$work/Baton.AppImage"
  chmod +x "$work/Baton.AppImage"
  (cd "$work" && ./Baton.AppImage --appimage-extract >/dev/null)
  test -x "$work/squashfs-root/AppRun"
  test -x "$work/squashfs-root/usr/bin/baton"
  echo "ok: the AppImage runs and contains usr/bin/baton"
}

case "$platform" in
  macos | linux) "$platform" ;;
  *)
    echo "unknown platform: $platform" >&2
    exit 1
    ;;
esac
echo "$platform: Baton $version replaces the old app"
