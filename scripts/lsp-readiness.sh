#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-$(cat rust-toolchain)}"
cargo test --locked --lib lsp::readiness::live_references -- --ignored --exact --nocapture
