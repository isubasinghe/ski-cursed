use std::{
    env, fs,
    io::{Read, Write},
    process,
};

#[derive(Clone, Copy)]
enum Output {
    Lambda,
    Ski,
}

fn main() {
    // Large generated functions produce deeply nested terms while lowering and
    // printing, so keep the worker stack independent of the platform default.
    let worker = std::thread::Builder::new()
        .stack_size(4 << 30)
        .spawn(|| run().map_err(|error| error.to_string()))
        .expect("spawn worker");
    if let Err(error) = worker.join().expect("worker panicked") {
        eprintln!("error: {error}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = Output::Ski;
    let mut path = None;

    for argument in env::args().skip(1) {
        match argument.as_str() {
            "--wasm" | "--lambda" => output = Output::Lambda,
            "--wasm-ski" | "--ski" => output = Output::Ski,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ if path.is_none() => path = Some(argument),
            _ => return Err(format!("unexpected argument: {argument}").into()),
        }
    }

    let input = if let Some(path) = path {
        fs::read(path)?
    } else {
        let mut input = Vec::new();
        std::io::stdin().read_to_end(&mut input)?;
        input
    };
    let stdout = std::io::stdout();
    let mut writer = std::io::BufWriter::new(stdout.lock());
    match output {
        Output::Lambda => {
            skiiiiii::write_wasm_lambda(&input, &mut writer)?;
        }
        Output::Ski => {
            skiiiiii::write_wasm_ski(&input, &mut writer)?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn print_help() {
    println!(
        "skiiiiii: WebAssembly to lambda calculus and Wasm-SKI\n\
\n\
Usage:\n\
  skiiiiii [--ski|--wasm-ski] module.wasm   # default\n\
  skiiiiii --lambda module.wasm\n\
\n\
The lambda form stack-elaborates Wasm and lowers structured control flow to\n\
continuations and recursive lambdas. The SKI form optimizes that layer, then\n\
bracket-abstracts every lambda and let into call-by-value S/K/I."
    );
}
