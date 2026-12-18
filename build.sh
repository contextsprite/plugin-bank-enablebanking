#!/usr/bin/env bash
# Build the plugin as a WebAssembly component and lay it out the way a box
# reads it: out/bank-enablebanking.wasm and out/bank-enablebanking.json.
# Needs the target: rustup target add wasm32-wasip2
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --locked --target wasm32-wasip2
mkdir -p out
cp target/wasm32-wasip2/release/sprite_connector_bank_enablebanking.wasm out/bank-enablebanking.wasm
cp manifest.json out/bank-enablebanking.json
