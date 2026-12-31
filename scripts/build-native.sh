#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
app=".build/Bear Torrent Native.app/Contents"
mkdir -p .build/modules "$app/MacOS"
export MACOSX_DEPLOYMENT_TARGET=14.0
bash scripts/engine-cargo.sh build --release --locked --offline
cp Info.plist "$app/Info.plist"
plutil -replace CFBundleIdentifier -string app.beartorrent.native "$app/Info.plist"
plutil -replace CFBundleName -string "Bear Torrent Native" "$app/Info.plist"
xcrun swiftc -swift-version 5 -parse-as-library -module-cache-path .build/modules \
    -target "$(uname -m)-apple-macos14.0" -D BEAR_NATIVE -I engine/include \
    Sources/BearTorrent/*.swift engine/target/release/libbear_engine.a -o "$app/MacOS/BearTorrent"
codesign --force --sign - ".build/Bear Torrent Native.app"
