#!/bin/bash
set -euo pipefail

version=9.1.0
source_dir=".build/rqbit-$version"
archive=".build/vendor/rqbit-$version.tar.gz"
source_digest=5bf15132fa6f7395ea94c7428d53070aaf72f2adb9b5387c27ecd496830abfb3
patches=(scripts/rqbit-limits.patch scripts/rqbit-selective-storage.patch scripts/rqbit-fastresume.patch)
fingerprint=$(shasum -a 256 "${patches[@]}" "$0" | shasum -a 256 | cut -d ' ' -f1)
helper=.build/vendor/bear-rqbit
stamp="$helper.$(uname -m).stamp"
if [[ -x "$helper" && -f "$stamp" && "$(cat "$stamp")" == "$fingerprint" ]]; then
    exit 0
fi
if [[ -x .build/rust/cargo/bin/cargo ]]; then
    export CARGO_HOME="$PWD/.build/rust/cargo"
    export RUSTUP_HOME="$PWD/.build/rust/rustup"
    export PATH="$CARGO_HOME/bin:$PATH"
fi
if ! command -v cargo >/dev/null; then
    echo "Для сборки движка установите Rust через rustup.rs, затем повторите make build." >&2
    exit 1
fi
verify_archive() { echo "$source_digest  $1" | shasum -a 256 --check --status; }
if ! [[ -f "$archive" ]] || ! verify_archive "$archive"; then
    tmp=$(mktemp .build/vendor/rqbit-src.XXXXXX)
    trap 'rm -f "$tmp"' EXIT
    curl -fL --retry 2 "https://codeload.github.com/ikatson/rqbit/tar.gz/refs/tags/v$version" -o "$tmp"
    verify_archive "$tmp"
    mv "$tmp" "$archive"
fi
mkdir -p "$source_dir"
tar -xzf "$archive" -C "$source_dir" --strip-components=1
for patch_file in "${patches[@]}"; do
    patch -s -d "$source_dir" -p1 < "$patch_file"
done
# Build for the host Mac. The application bundle carries the compiled helper.
export MACOSX_DEPLOYMENT_TARGET=14.0
cargo build --manifest-path "$source_dir/Cargo.toml" --locked --profile release-github \
    -p rqbit --no-default-features --features default-tls
install -m 755 "$source_dir/target/release-github/rqbit" "$helper"
echo "$fingerprint" > "$stamp"
