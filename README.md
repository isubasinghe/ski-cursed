# skiiiiii

An intentionally dumb LLVM IR to SKI calculus transpiler.

It has two frontends:

- Default: a tiny hand-rolled parser for a subset of textual LLVM IR (`.ll`).
- `mlir` feature: validates MLIR LLVM dialect with [`melior`](https://github.com/mlir-rs/melior), then emits the same SKI output.

The `melior` path uses `melior = 0.27.0`, which requires LLVM/MLIR 22.x on the host.

By default the transpiler is strict. Pure expression functions are lowered
directly to SKI-style combinator terms. Stateful or control-flow-heavy functions
are lowered to ordered CFG terms over runtime primitives such as `fn`, `block`,
`inst`, `load`, `store`, `br`, `phi`, `switch`, and `ret`. Use
`--pure-ski` to close every remaining primitive and constant by SKI abstraction,
so each emitted right-hand side contains only `S`, `K`, `I`, and application.
Use `--lossy` only when you want the older compact debug dump.

## Usage

```sh
cargo run -- examples/add.ll
cargo run -- --pure-ski examples/add.ll
cargo run -- --mlir examples/add.mlir
cargo run --features mlir -- --mlir examples/add.mlir
clang-22 -S -emit-llvm -O1 examples/sum.c -o examples/sum.ll
cargo run -- examples/sum.ll
scripts/compile_puredoom_llvm.sh
scripts/compile_puredoom_ski.sh
```

Raw LLVM IR example:

```llvm
define i32 @id(i32 %x) {
  ret i32 %x
}
```

Output:

```text
@id = I
```

The direct expression subset is deliberately tiny: arithmetic, bitwise ops,
comparisons, calls, `getelementptr`, casts, `select`, constants, SSA references,
and returns. Functions outside that subset are represented as explicit target CFG
programs in the output term instead of being dropped.

`--pure-ski` emits closed combinator bodies. Tiny non-negative integer literals
are kept as Church numerals for toy examples. Larger integer literals are
specialized into a compact signed binary data encoding, so LLVM-scale constants
grow with their bit length instead of their numeric value. Known pure atoms such
as booleans, `+`, `*`, and `select` are expanded directly. Any remaining
target-machine atoms are abstracted as parameters before SKI conversion. That
makes the `.ski` body literal SKI, but executing a stateful program still
requires definitions for memory, globals, branch semantics, and host IO.

There is also one intentionally narrow control-flow recognizer: the canonical
Clang `-O1` counted `i32` array sum loop is lowered to the opaque primitive
`sum_i32` before SKI abstraction.

The PureDOOM pipeline emits a SKI/runtime-primitive term per function. It does
not call out to LLVM at runtime; LLVM intrinsics are normalized into local
`@intrinsic_*` symbols. Executing it still requires a runtime that implements
the target machine primitives, memory, globals, branch semantics, and host IO.
