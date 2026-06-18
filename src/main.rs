use skiiiiii::{transpile_llvm_ir, transpile_llvm_ir_lossy, transpile_llvm_ir_pure_ski};
use std::{env, fs, io::Read, process};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut use_mlir = false;
    let mut lossy = false;
    let mut pure_ski = false;
    let mut path = None;

    for argument in env::args().skip(1) {
        match argument.as_str() {
            "--mlir" => use_mlir = true,
            "--lossy" => lossy = true,
            "--pure-ski" => pure_ski = true,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ if path.is_none() => path = Some(argument),
            _ => return Err(format!("unexpected argument: {argument}").into()),
        }
    }

    if lossy && pure_ski {
        return Err("--lossy and --pure-ski are mutually exclusive".into());
    }

    let mut input = String::new();
    if let Some(path) = path {
        input = fs::read_to_string(path)?;
    } else {
        std::io::stdin().read_to_string(&mut input)?;
    }

    let output = if use_mlir {
        transpile_mlir_input(&input, lossy, pure_ski)?
    } else if pure_ski {
        transpile_llvm_ir_pure_ski(&input)?
    } else if lossy {
        transpile_llvm_ir_lossy(&input)?
    } else {
        transpile_llvm_ir(&input)?
    };

    println!("{output}");
    Ok(())
}

#[cfg(feature = "mlir")]
fn transpile_mlir_input(
    input: &str,
    lossy: bool,
    pure_ski: bool,
) -> Result<String, skiiiiii::TranspileError> {
    skiiiiii::melior_frontend::transpile_mlir_with_melior(input, lossy, pure_ski)
}

#[cfg(not(feature = "mlir"))]
fn transpile_mlir_input(
    input: &str,
    lossy: bool,
    pure_ski: bool,
) -> Result<String, skiiiiii::TranspileError> {
    if pure_ski {
        skiiiiii::transpile_mlir_llvm_dialect_pure_ski(input)
    } else if lossy {
        skiiiiii::transpile_mlir_llvm_dialect_lossy(input)
    } else {
        skiiiiii::transpile_mlir_llvm_dialect(input)
    }
}

fn print_help() {
    println!(
        "skiiiiii: LLVM IR to very dumb SKI calculus\n\
\n\
Usage:\n\
  skiiiiii [--mlir] [--lossy|--pure-ski] [path]\n\
\n\
Without --mlir, reads a tiny subset of textual LLVM IR (.ll).\n\
With --mlir, reads MLIR LLVM dialect. Build with --features mlir to validate through melior.\n\
--pure-ski expands encoded primitives and rejects anything still needing a runtime machine.\n\
--lossy emits the old debug dump."
    );
}
