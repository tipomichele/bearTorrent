#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -x .build/rust/cargo/bin/cargo ]]; then
    export CARGO_HOME="$PWD/.build/rust/cargo"
    export RUSTUP_HOME="$PWD/.build/rust/rustup"
    export PATH="$CARGO_HOME/bin:$PATH"
fi
exec cargo "$@" --manifest-path engine/Cargo.toml
