#!/usr/bin/env sh
set -eu

mkdir -p build

clang-22 --target=wasm32-unknown-unknown -O1 -std=c99 \
  -ftrivial-auto-var-init=zero \
  -Wno-deprecated-non-prototype \
  -Wno-parentheses \
  -Wno-enum-compare \
  -I PureDOOM \
  -I PureDOOM/src/DOOM \
  examples/puredoom_stub.c \
  -nostdlib \
  -Wl,--no-entry \
  -Wl,--export-all \
  -Wl,--allow-undefined \
  -o build/puredoom.wasm

wc -c build/puredoom.wasm
