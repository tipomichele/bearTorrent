#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
app=".build/Bear Torrent.app/Contents"
mkdir -p .build/vendor .build/modules "$app/MacOS" "$app/Helpers" "$app/Resources"
bash scripts/build-engine.sh
install -m 755 .build/vendor/bear-rqbit "$app/Helpers/rqbit"
cp Info.plist "$app/Info.plist"
cp licenses/* "$app/Resources/"
xcrun swiftc -swift-version 5 -parse-as-library -module-cache-path .build/modules \
    -target "$(uname -m)-apple-macos14.0" Sources/BearTorrent/*.swift -o "$app/MacOS/BearTorrent"
codesign --force --sign - "$app/Helpers/rqbit"
codesign --force --sign - ".build/Bear Torrent.app"
