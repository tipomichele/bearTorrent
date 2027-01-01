#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
app=".build/Bear Torrent Native.app"
version=$(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist")
arch=$(lipo -archs "$app/Contents/MacOS/BearTorrent")
image="Bear-Torrent-Native-$version-macOS-$arch.dmg"
mkdir -p .build/releases
stage=$(mktemp -d .build/dmg.XXXXXX)
trap 'rm -rf "$stage"' EXIT
codesign --verify --deep --strict "$app"
ditto "$app" "$stage/Bear Torrent Native.app"
ln -s /Applications "$stage/Applications"
hdiutil create -volname "Bear Torrent Native $version" -srcfolder "$stage" \
    -format UDZO -ov ".build/releases/$image"
hdiutil verify ".build/releases/$image"
cd .build/releases
shasum -a 256 "$image" > "$image.sha256"
