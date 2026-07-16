# skiiiiii

`skiiiiii` translates WebAssembly into an applied lambda-calculus IR, optimizes
that IR, bracket-abstracts it into call-by-value S/K/I, and executes the emitted
Wasm-SKI graph. PureDOOM is the end-to-end workload.

## Pipeline

```text
PureDOOM C
    ↓ clang wasm32
puredoom.wasm
    ↓ stack elaboration + structured-control lowering
puredoom.lambda
    ↓ lambda optimization + bracket abstraction
puredoom.wasm.ski
    ↓ graph reduction + Wasm machine primitives
PureDOOM framebuffer
```

Wasm locals and the operand stack are eliminated statically. Blocks, loops,
branches, calls, and returns lower to lambdas, continuations, recursive
bindings, and the call-by-value Z combinator. They are not runtime primitives.
The remaining `wasm.*` leaves are machine operations such as integer
arithmetic, memory access, globals, and tables.

The PureDOOM build enables `-ftrivial-auto-var-init=zero`, so automatic C
variables without explicit initializers have deterministic zero values. Wasm
locals are independently initialized to their specification-defined zero
values by stack elaboration.

## Build PureDOOM artifacts

The scripts expect `clang-22` with the `wasm32-unknown-unknown` target.

```sh
# C → Wasm
scripts/compile_puredoom_wasm.sh

# Wasm → applied lambda calculus
scripts/compile_puredoom_lambda.sh

# Wasm → optimized call-by-value S/K/I
scripts/compile_puredoom_wasm_ski.sh
```

The resulting files are:

```text
build/puredoom.wasm
build/puredoom.lambda
build/puredoom.wasm.ski
```

The translator can also be invoked directly. SKI is the default output:

```sh
cargo run --release -- build/puredoom.wasm > build/puredoom.wasm.ski
cargo run --release -- --lambda build/puredoom.wasm > build/puredoom.lambda
```

## Execute Wasm-SKI

Build the reducer:

```sh
cargo build --release --bin ski-run
```

Call an ordinary Wasm export:

```sh
target/release/ski-run \
  build/puredoom.wasm.ski \
  --call doom_toupper \
  --args 97
```

Run PureDOOM with a live X11 framebuffer:

```sh
target/release/ski-run \
  build/puredoom.wasm.ski \
  --doom 1 \
  --gui \
  --gui-every 1000000
```

`PUREDOOM_WAD` overrides the default `PureDOOM/doom1.wad` path.

## Profiling

Profiling reports reduction throughput, graph size, C stack pointer, WAD I/O,
framebuffer state, PureDOOM phase messages, hot function expansions, hot Wasm
primitives, and reduction counts:

```sh
target/release/ski-run \
  build/puredoom.wasm.ski \
  --doom 1 \
  --profile \
  --profile-every 100000000 \
  --max-steps 12000000000
```

For a cheap heartbeat without profiler counters, set `SKI_PROGRESS`:

```sh
SKI_PROGRESS=500000000 target/release/ski-run \
  build/puredoom.wasm.ski --doom 1
```

## Gameplay sequences and GIFs

Sequence rendering boots once, holds forward + turn-right + fire, consumes the
startup wipe as an unrecorded pre-roll, and captures numbered PPM gameplay
frames directly from `screens[0]`:

```sh
SKI_PROGRESS=500000000 target/release/ski-run \
  build/puredoom.wasm.ski \
  --doom 60 \
  --render-seq build/puredoom-wasm-ski-gameplay-5s
```

Create a five-second, 12 fps GIF from 60 frames:

```sh
ffmpeg -y -framerate 12 \
  -i build/puredoom-wasm-ski-gameplay-5s/frame_%04d.ppm \
  -filter_complex \
  '[0:v]split[a][b];[a]palettegen=max_colors=256[p];[b][p]paletteuse=dither=sierra2_4a' \
  -loop 0 build/puredoom-wasm-ski-gameplay-5s.gif
```

## Verification

```sh
cargo test
cargo build --release
```
