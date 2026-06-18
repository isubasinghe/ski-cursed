#!/usr/bin/env sh
set -eu

mkdir -p build

clang-22 -S -emit-llvm -O1 -std=c99 \
  -I PureDOOM \
  -I PureDOOM/src/DOOM \
  examples/puredoom_stub.c \
  -o build/puredoom.ll

wc -l build/puredoom.ll
