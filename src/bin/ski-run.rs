use skiiiiii::{WasmSkiMachine, run_wasm_ski};
use std::{cell::RefCell, env, fs, io::Write, process, rc::Rc};

#[path = "ski_run/x11.rs"]
mod x11;

fn main() {
    let worker = std::thread::Builder::new()
        .stack_size(4 << 30)
        .spawn(|| run().map_err(|error| error.to_string()))
        .expect("spawn runner worker");
    if let Err(error) = worker.join().expect("runner worker panicked") {
        eprintln!("error: {error}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut path = None;
    let mut entry = None;
    let mut args = Vec::new();
    let mut doom_frames = None;
    let mut render_path = None;
    let mut render_seq_dir = None;
    let mut gui = false;
    let mut gui_every = 1_000_000u64;
    let mut profile = false;
    let mut profile_every = 1_000_000u64;
    let mut max_steps = None;

    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            // Retained as a compatibility spelling; Wasm-SKI is now the only
            // executable input format.
            "--wasm-ski" => {}
            "--call" => entry = arguments.next(),
            "--args" => args = parse_args(&arguments.next().ok_or("--args needs a value")?)?,
            "--gui" => gui = true,
            "--gui-every" => {
                gui_every = positive_count(arguments.next(), "--gui-every")?;
            }
            "--profile" => profile = true,
            "--profile-every" => {
                profile = true;
                profile_every = positive_count(arguments.next(), "--profile-every")?;
            }
            "--max-steps" => {
                max_steps = Some(positive_count(arguments.next(), "--max-steps")?);
            }
            "--doom" => {
                doom_frames = Some(
                    arguments
                        .next()
                        .ok_or("--doom needs a frame count")?
                        .parse()?,
                );
            }
            "--render" => render_path = Some(arguments.next().ok_or("--render needs a path")?),
            "--render-seq" => {
                render_seq_dir = Some(arguments.next().ok_or("--render-seq needs a directory")?);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            _ if path.is_none() => path = Some(argument),
            _ => return Err(format!("unexpected argument: {argument}").into()),
        }
    }

    if render_path.is_some() && render_seq_dir.is_some() {
        return Err("--render and --render-seq are mutually exclusive".into());
    }
    if gui && render_seq_dir.is_some() {
        return Err("--gui and --render-seq are mutually exclusive".into());
    }

    let path = path.ok_or("missing Wasm-SKI module path")?;
    let source = fs::read_to_string(path)?;
    let doom_requested = doom_frames.is_some() || render_path.is_some() || render_seq_dir.is_some();

    if doom_requested {
        let frames = doom_frames.unwrap_or(if render_seq_dir.is_some() { 60 } else { 1 });
        let wad_path = env::var("PUREDOOM_WAD").unwrap_or_else(|_| "PureDOOM/doom1.wad".into());
        let mut machine = WasmSkiMachine::from_source(&source)?;
        if let Some(max_steps) = max_steps {
            machine.set_max_steps(max_steps);
        }
        machine.install_puredoom_host(fs::read(wad_path)?)?;
        if profile {
            machine.enable_profiling(profile_every);
        }
        let progress_window = if gui {
            let window = Rc::new(RefCell::new(x11::WindowDisplay::new()?));
            let hook_window = window.clone();
            machine.set_puredoom_progress_hook(gui_every, move |steps, pixels| {
                hook_window.borrow_mut().update(steps, pixels)
            });
            Some(window)
        } else {
            None
        };

        if let Some(dir) = render_seq_dir.as_deref() {
            fs::create_dir_all(dir)?;
            let held = [0xad, 0xae, 0x9d];
            let mut written = 0usize;
            machine.render_puredoom_sequence(frames, &held, |index, steps, rgb| {
                let path = format!("{dir}/frame_{index:04}.ppm");
                if let Ok(mut file) = fs::File::create(&path) {
                    let result = file
                        .write_all(b"P6\n320 200\n255\n")
                        .and_then(|()| file.write_all(rgb));
                    if result.is_ok() {
                        written += 1;
                        println!(
                            "captured frame {}/{frames} at {steps} reductions -> {path}",
                            index + 1
                        );
                    }
                }
            })?;
            println!("rendered {written} frames -> {dir}/frame_*.ppm (320x200)");
            return Ok(());
        }

        let rgba = machine.boot_puredoom(frames)?;
        if let Some(path) = render_path {
            let mut file = fs::File::create(&path)?;
            file.write_all(b"P6\n320 200\n255\n")?;
            for pixel in rgba.chunks_exact(4) {
                file.write_all(&pixel[..3])?;
            }
            println!("rendered {frames} frames -> {path} (320x200)");
        } else {
            println!("ran {frames} PureDOOM frames through Wasm-SKI");
        }
        if let Some(window) = progress_window {
            let pixels = rgba
                .chunks_exact(4)
                .map(|pixel| {
                    u32::from(pixel[3]) << 24
                        | u32::from(pixel[0]) << 16
                        | u32::from(pixel[1]) << 8
                        | u32::from(pixel[2])
                })
                .collect::<Vec<_>>();
            window.borrow_mut().update(machine.steps(), Some(&pixels));
            window.borrow_mut().wait();
        }
        return Ok(());
    }

    if gui || profile {
        return Err("--gui and --profile require a PureDOOM run".into());
    }
    let entry = entry.ok_or("missing --call EXPORT")?;
    let results = run_wasm_ski(&source, &entry, &args)?;
    if results.is_empty() {
        println!("ok");
    } else {
        println!(
            "{}",
            results
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    Ok(())
}

fn positive_count(value: Option<String>, option: &str) -> Result<u64, Box<dyn std::error::Error>> {
    let count = value
        .ok_or_else(|| format!("{option} needs a reduction count"))?
        .parse()?;
    if count == 0 {
        return Err(format!("{option} must be greater than zero").into());
    }
    Ok(count)
}

fn parse_args(spec: &str) -> Result<Vec<i64>, Box<dyn std::error::Error>> {
    spec.split(',')
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| Ok(token.parse()?))
        .collect()
}

fn print_help() {
    println!(
        "ski-run: execute emitted Wasm-SKI combinator graphs\n\
\n\
Usage:\n\
  ski-run <module.wasm.ski> --call EXPORT [--args a,b]\n\
  ski-run <module.wasm.ski> --doom FRAMES [--gui] [--profile]\n\
  ski-run <module.wasm.ski> --doom FRAMES --render frame.ppm\n\
  ski-run <module.wasm.ski> --doom FRAMES --render-seq DIRECTORY\n\
\n\
Reduction intervals are controlled by --gui-every and --profile-every.\n\
Set PUREDOOM_WAD to override the default PureDOOM/doom1.wad path."
    );
}
