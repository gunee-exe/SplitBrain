#!/bin/sh
# Builds the simulator for the browser: web/public/splitbrain.wasm.
# Needs the target once: rustup target add wasm32-unknown-unknown
set -eu
cd "$(dirname "$0")/.."
cargo build --locked -p sb-wasm --profile wasm --target wasm32-unknown-unknown
built="${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/wasm/sb_wasm.wasm"
mkdir -p web/public
cp "$built" web/public/splitbrain.wasm
printf 'web/public/splitbrain.wasm: %s bytes, %s gzipped\n' \
  "$(wc -c <"$built" | tr -d ' ')" "$(gzip -9 -c "$built" | wc -c | tr -d ' ')"
