#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
app=".build/bearTorrent.app/Contents"
mkdir -p .build/modules "$app/MacOS" "$app/Resources"
export MACOSX_DEPLOYMENT_TARGET=14.0
bash scripts/engine-cargo.sh build --release --locked --offline
cp Info.plist "$app/Info.plist"
plutil -replace CFBundleIdentifier -string app.beartorrent.native "$app/Info.plist"
plutil -insert CFBundleIconFile -string "bearTorrent.icns" "$app/Info.plist"
cp assets/bearTorrent.icns "$app/Resources/"
xcrun swiftc -swift-version 5 -parse-as-library -module-cache-path .build/modules \
    -target "$(uname -m)-apple-macos14.0" -D BEAR_NATIVE -I engine/include \
    Sources/BearTorrent/*.swift engine/target/release/libbear_engine.a -o "$app/MacOS/BearTorrent"
codesign --force --sign - ".build/bearTorrent.app"
