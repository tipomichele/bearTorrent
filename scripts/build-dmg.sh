#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
app=".build/bearTorrent.app"
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
arch=$(lipo -archs "$app/Contents/MacOS/BearTorrent")
image="bearTorrent-$version-macOS-$arch.dmg"
mkdir -p .build/releases
stage=$(mktemp -d .build/dmg.XXXXXX)
trap 'rm -rf "$stage"' EXIT
codesign --verify --deep --strict "$app"
ditto "$app" "$stage/bearTorrent.app"
ln -s /Applications "$stage/Applications"
cp assets/dmg-layout "$stage/.DS_Store"
hdiutil create -volname "bearTorrent $version" -srcfolder "$stage" \
    -format UDZO -ov ".build/releases/$image"
hdiutil verify ".build/releases/$image"
cd .build/releases
shasum -a 256 "$image" > "$image.sha256"
