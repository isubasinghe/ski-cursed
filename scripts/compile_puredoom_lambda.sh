#!/usr/bin/env sh
set -eu

scripts/compile_puredoom_wasm.sh
cargo run --quiet -- --wasm build/puredoom.wasm > build/puredoom.lambda

for forbidden in \
    wasm.block_enter \
    wasm.block_exit \
    wasm.br \
    wasm.call_indirect \
    wasm.func_enter \
    wasm.func_return \
    wasm.if \
    wasm.locals_new \
    wasm.local_get \
    wasm.local_set \
    wasm.local_tee \
    wasm.loop_enter \
    wasm.return_call \
    wasm.unreachable
do
    if grep -Fq "$forbidden" build/puredoom.lambda; then
        echo "error: generated forbidden primitive $forbidden" >&2
        exit 1
    fi
done

wc -lc build/puredoom.lambda
