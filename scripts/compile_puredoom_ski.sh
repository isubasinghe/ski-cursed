#!/usr/bin/env sh
set -eu

scripts/compile_puredoom_llvm.sh
cargo run --quiet -- --pure-ski build/puredoom.ll > build/puredoom.ski

wc -l build/puredoom.ski
