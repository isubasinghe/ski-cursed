//! Executor for the textual `wasm-ski 0` module emitted by `--wasm-ski`.
//!
//! The S/K/I graph is the program. Module metadata supplies linear memory,
//! globals, tables and data/element initializers; only the declared `wasm.*`
//! leaves and imports are delegated to the host.

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

type Ref = usize;
const GRAPH_GC_ALLOCATION_INTERVAL: usize = 2_000_000;

#[derive(Debug)]
enum SkiTerm {
    S,
    K,
    I,
    Atom(String),
    App(Rc<SkiTerm>, Rc<SkiTerm>),
}

impl fmt::Display for SkiTerm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::S => formatter.write_str("S"),
            Self::K => formatter.write_str("K"),
            Self::I => formatter.write_str("I"),
            Self::Atom(atom) => formatter.write_str(atom),
            Self::App(function, argument) => write!(formatter, "({function} {argument})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum WasmValue {
    I32(i32),
    I64(i64),
    F64(u64),
    World(u64),
    Unit,
}

#[derive(Clone, Debug)]
enum Node {
    S,
    K,
    I,
    Value(WasmValue),
    Bool(bool),
    Returned(Vec<WasmValue>, WasmValue),
    Atom(String),
    Template(Rc<SkiTerm>),
    App(Ref, Ref),
    Ind(Ref),
    Free,
}

#[derive(Debug, PartialEq, Eq)]
pub struct WasmSkiRunError(String);

impl WasmSkiRunError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for WasmSkiRunError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WasmSkiRunError {}

type Result<T> = std::result::Result<T, WasmSkiRunError>;

#[derive(Clone, Debug)]
struct FuncType {
    params: Vec<String>,
    results: Vec<String>,
}

#[derive(Clone, Debug)]
struct FunctionDecl {
    type_index: usize,
    term: Range<usize>,
}

#[derive(Debug)]
struct WasmSkiModule {
    source: String,
    types: Vec<FuncType>,
    functions: HashMap<String, FunctionDecl>,
    parsed_functions: HashMap<String, Rc<SkiTerm>>,
    imports: HashMap<String, String>,
    exports: HashMap<String, String>,
    global_exports: HashMap<String, usize>,
    memory: Vec<u8>,
    globals: Vec<WasmValue>,
    table: Vec<Option<String>>,
}

impl WasmSkiModule {
    fn parse(source: String) -> Result<Self> {
        if !source.starts_with("wasm-ski 0\n") {
            return Err(WasmSkiRunError::new("input is not a `wasm-ski 0` module"));
        }

        let mut types = Vec::new();
        let mut functions = HashMap::new();
        let mut imports = HashMap::new();
        let mut exports = HashMap::new();
        let mut global_exports = HashMap::new();
        let mut memory_pages = 0usize;
        let mut globals = Vec::new();
        let mut table = Vec::new();
        let mut data_segments = Vec::new();
        let mut element_segments = Vec::new();

        let mut offset = 0usize;
        for line_with_newline in source.split_inclusive('\n') {
            let line = line_with_newline
                .strip_suffix('\n')
                .unwrap_or(line_with_newline);
            if let Some(rest) = line.strip_prefix("type $t") {
                let (index, declaration) = rest
                    .split_once(" = ")
                    .ok_or_else(|| WasmSkiRunError::new("malformed type declaration"))?;
                let index = parse_usize(index, "type index")?;
                if index != types.len() {
                    return Err(WasmSkiRunError::new(format!(
                        "non-contiguous type index {index}"
                    )));
                }
                types.push(parse_func_type(declaration)?);
            } else if let Some(rest) = line.strip_prefix("extern ") {
                let (name, tail) = rest
                    .split_once(" : ")
                    .ok_or_else(|| WasmSkiRunError::new("malformed extern declaration"))?;
                let import_name = tail
                    .rsplit_once('"')
                    .and_then(|(prefix, _)| prefix.rsplit_once('"').map(|(_, name)| name))
                    .ok_or_else(|| WasmSkiRunError::new("malformed extern import name"))?;
                imports.insert(name.to_owned(), import_name.to_owned());
            } else if line.starts_with("memory $memory0 = ") {
                memory_pages = parse_field_usize(line, "initial: ")?;
            } else if line.starts_with("table $table0 = ") {
                table.resize(parse_field_usize(line, "initial: ")?, None);
            } else if let Some(rest) = line.strip_prefix("global $global") {
                let (index, _) = rest
                    .split_once(' ')
                    .ok_or_else(|| WasmSkiRunError::new("malformed global declaration"))?;
                let index = parse_usize(index, "global index")?;
                if index != globals.len() {
                    return Err(WasmSkiRunError::new(format!(
                        "non-contiguous global index {index}"
                    )));
                }
                globals.push(parse_global_initializer(line)?);
            } else if let Some(rest) = line.strip_prefix("data $data") {
                let (_, rest) = rest
                    .split_once(' ')
                    .ok_or_else(|| WasmSkiRunError::new("malformed data declaration"))?;
                if rest.starts_with("active ") {
                    let at = parse_const_offset(rest)?;
                    let hex = rest
                        .split_once(" = 0x")
                        .map(|(_, hex)| hex)
                        .ok_or_else(|| WasmSkiRunError::new("malformed data bytes"))?;
                    data_segments.push((at, decode_hex(hex)?));
                }
            } else if let Some(rest) = line.strip_prefix("elem $elem") {
                let (_, rest) = rest
                    .split_once(' ')
                    .ok_or_else(|| WasmSkiRunError::new("malformed element declaration"))?;
                if rest.starts_with("active ") {
                    let at = parse_const_offset(rest)?;
                    let items = rest
                        .split_once(" = [")
                        .and_then(|(_, items)| items.strip_suffix(']'))
                        .ok_or_else(|| WasmSkiRunError::new("malformed element items"))?
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    element_segments.push((at, items));
                }
            } else if let Some(rest) = line.strip_prefix("func ") {
                let (header, _) = rest
                    .split_once(" = ")
                    .ok_or_else(|| WasmSkiRunError::new("malformed function declaration"))?;
                let (name, ty) = header
                    .split_once(" : $t")
                    .ok_or_else(|| WasmSkiRunError::new("malformed function header"))?;
                let term_start_in_line = line
                    .find(" = ")
                    .ok_or_else(|| WasmSkiRunError::new("function has no term"))?
                    + 3;
                functions.insert(
                    name.to_owned(),
                    FunctionDecl {
                        type_index: parse_usize(ty, "function type index")?,
                        term: offset + term_start_in_line..offset + line.len(),
                    },
                );
            } else if let Some(rest) = line.strip_prefix("export \"") {
                if let Some((name, value)) = rest.split_once("\" = ") {
                    if value.starts_with('@') {
                        exports.insert(name.to_owned(), value.to_owned());
                    } else if let Some(index) = value
                        .strip_prefix("Global[")
                        .and_then(|value| value.strip_suffix(']'))
                    {
                        global_exports
                            .insert(name.to_owned(), parse_usize(index, "global export")?);
                    }
                }
            }
            offset += line_with_newline.len();
        }

        let mut memory = vec![0; memory_pages.saturating_mul(65_536)];
        for (at, bytes) in data_segments {
            let end = at
                .checked_add(bytes.len())
                .ok_or_else(|| WasmSkiRunError::new("data segment address overflow"))?;
            if end > memory.len() {
                return Err(WasmSkiRunError::new("data segment is outside memory"));
            }
            memory[at..end].copy_from_slice(&bytes);
        }
        for (at, items) in element_segments {
            let end = at
                .checked_add(items.len())
                .ok_or_else(|| WasmSkiRunError::new("element segment address overflow"))?;
            if end > table.len() {
                return Err(WasmSkiRunError::new("element segment is outside table"));
            }
            for (slot, function) in table[at..end].iter_mut().zip(items) {
                *slot = Some(function);
            }
        }

        Ok(Self {
            source,
            types,
            functions,
            parsed_functions: HashMap::new(),
            imports,
            exports,
            global_exports,
            memory,
            globals,
            table,
        })
    }

    fn exported_function(&self, name: &str) -> Option<String> {
        if name.starts_with('@') && self.functions.contains_key(name) {
            Some(name.to_owned())
        } else {
            self.exports.get(name).cloned()
        }
    }

    fn function_type(&self, name: &str) -> Result<&FuncType> {
        let index = self
            .functions
            .get(name)
            .map(|function| function.type_index)
            .ok_or_else(|| WasmSkiRunError::new(format!("no function {name}")))?;
        self.types
            .get(index)
            .ok_or_else(|| WasmSkiRunError::new(format!("no type $t{index}")))
    }

    fn function_term(&mut self, name: &str) -> Result<Rc<SkiTerm>> {
        if let Some(term) = self.parsed_functions.get(name) {
            return Ok(term.clone());
        }
        let range = self
            .functions
            .get(name)
            .map(|function| function.term.clone())
            .ok_or_else(|| WasmSkiRunError::new(format!("no function {name}")))?;
        let term = parse_ski_term(&self.source[range])?;
        self.parsed_functions.insert(name.to_owned(), term.clone());
        Ok(term)
    }
}

pub struct WasmSkiMachine {
    module: WasmSkiModule,
    graph: Vec<Node>,
    free_nodes: Vec<Ref>,
    active_roots: Vec<Ref>,
    allocations_since_gc: usize,
    world: u64,
    steps: u64,
    max_steps: u64,
    trace: bool,
    profile: bool,
    progress_every: Option<u64>,
    progress_hook: Option<Box<dyn FnMut(u64, Option<&[u32]>) -> bool>>,
    profile_started: Instant,
    profile_last_report: Instant,
    profile_last_steps: u64,
    profile_screen_state: u8,
    profile_entry: String,
    profile_message: String,
    profile_function_calls: HashMap<String, u64>,
    profile_primitive_calls: HashMap<String, u64>,
    profile_reductions: [u64; 5],
    last_function_expansion: String,
    brk: usize,
    wad: Vec<u8>,
    file_position: usize,
    ticks: u64,
}

impl WasmSkiMachine {
    pub fn from_source(source: &str) -> Result<Self> {
        let module = WasmSkiModule::parse(source.to_owned())?;
        let now = Instant::now();
        let profile = std::env::var_os("SKI_PROFILE").is_some();
        let progress_every = std::env::var("SKI_PROGRESS")
            .ok()
            .map(|value| value.parse().unwrap_or(10_000_000))
            .or(profile.then_some(1_000_000));
        let brk = module
            .globals
            .get(673)
            .and_then(|value| match value {
                WasmValue::I32(value) => Some(*value as u32 as usize),
                _ => None,
            })
            .unwrap_or(module.memory.len());
        Ok(Self {
            module,
            graph: Vec::new(),
            free_nodes: Vec::new(),
            active_roots: Vec::new(),
            allocations_since_gc: 0,
            world: 0,
            steps: 0,
            max_steps: std::env::var("SKI_MAX_STEPS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(100_000_000_000),
            trace: std::env::var_os("SKI_TRACE").is_some(),
            profile,
            progress_every,
            progress_hook: None,
            profile_started: now,
            profile_last_report: now,
            profile_last_steps: 0,
            profile_screen_state: 0,
            profile_entry: String::new(),
            profile_message: String::new(),
            profile_function_calls: HashMap::new(),
            profile_primitive_calls: HashMap::new(),
            profile_reductions: [0; 5],
            last_function_expansion: String::new(),
            brk,
            wad: Vec::new(),
            file_position: 0,
            ticks: 0,
        })
    }

    pub fn install_puredoom_host(&mut self, wad: Vec<u8>) -> Result<()> {
        const CALLBACKS: [&str; 13] = [
            "$host.print",
            "$host.malloc",
            "$host.free",
            "$host.open",
            "$host.close",
            "$host.read",
            "$host.write",
            "$host.seek",
            "$host.tell",
            "$host.eof",
            "$host.gettime",
            "$host.exit",
            "$host.getenv",
        ];
        if self.module.table.len() <= CALLBACKS.len() {
            return Err(WasmSkiRunError::new(
                "PureDOOM table is too small for its callback ABI",
            ));
        }
        for (index, callback) in CALLBACKS.into_iter().enumerate() {
            self.module.table[index + 1] = Some(callback.to_owned());
        }
        self.wad = wad;
        self.file_position = 0;
        Ok(())
    }

    pub fn boot_puredoom(&mut self, frames: usize) -> Result<Vec<u8>> {
        self.initialize_puredoom()?;
        for _ in 0..frames {
            self.call("doom_force_update", &[])?;
        }
        let framebuffer = self.call("doom_get_framebuffer", &[4])?;
        let pointer = *framebuffer
            .first()
            .ok_or_else(|| WasmSkiRunError::new("doom_get_framebuffer returned no pointer"))?
            as u32 as usize;
        let length = 320 * 200 * 4;
        let end = checked_memory_end(pointer, length, self.module.memory.len())?;
        Ok(self.module.memory[pointer..end].to_vec())
    }

    /// Boot once, hold `keys`, then capture the live paletted screen after
    /// every update. Host-side RGB expansion avoids another large SKI reduction
    /// for PureDOOM's 64,000-pixel conversion on every frame.
    pub fn render_puredoom_sequence(
        &mut self,
        frames: usize,
        keys: &[i32],
        mut on_frame: impl FnMut(usize, u64, &[u8]),
    ) -> Result<()> {
        self.initialize_puredoom()?;
        for key in keys {
            self.call("doom_key_down", &[i64::from(*key)])?;
        }

        // The first display update starts DOOM's melt transition and later
        // force_update calls advance only that wipe, not gameplay. Run it as a
        // pre-roll so every numbered output frame is a real game update.
        self.call("doom_force_update", &[])?;
        let mut wipe_updates = 0usize;
        while self.exported_c_i32("is_wiping_screen").unwrap_or(0) != 0 {
            self.call("doom_force_update", &[])?;
            wipe_updates += 1;
            if wipe_updates > 1_000 {
                return Err(WasmSkiRunError::new(
                    "PureDOOM startup wipe did not finish after 1,000 updates",
                ));
            }
        }

        for index in 0..frames {
            self.call("doom_force_update", &[])?;
            let rgb = self.puredoom_framebuffer_rgb().ok_or_else(|| {
                WasmSkiRunError::new("PureDOOM framebuffer is not initialized after an update")
            })?;
            on_frame(index, self.steps, &rgb);
        }
        Ok(())
    }

    fn initialize_puredoom(&mut self) -> Result<()> {
        if self.wad.is_empty() {
            return Err(WasmSkiRunError::new(
                "install a WAD before booting PureDOOM",
            ));
        }
        let args = ["doom", "-iwad", "doom1.wad", "-warp", "1", "1"];
        let argv = self.allocate(args.len() * 4)?;
        for (index, argument) in args.iter().enumerate() {
            let pointer = self.allocate(argument.len() + 1)?;
            self.module.memory[pointer..pointer + argument.len()]
                .copy_from_slice(argument.as_bytes());
            self.module.memory[pointer + argument.len()] = 0;
            self.write(argv + index * 4, &(pointer as u32).to_le_bytes())?;
        }
        self.call("doom_init", &[args.len() as i64, argv as i64, 0])?;
        Ok(())
    }

    pub fn call(&mut self, export: &str, arguments: &[i64]) -> Result<Vec<i64>> {
        self.profile_entry.clear();
        self.profile_entry.push_str(export);
        let function = self
            .module
            .exported_function(export)
            .ok_or_else(|| WasmSkiRunError::new(format!("no exported function `{export}`")))?;
        let signature = self.module.function_type(&function)?.clone();
        if signature.params.len() != arguments.len() {
            return Err(WasmSkiRunError::new(format!(
                "{export} expects {} arguments, got {}",
                signature.params.len(),
                arguments.len()
            )));
        }

        let term = self.module.function_term(&function)?;
        self.graph.clear();
        self.free_nodes.clear();
        self.allocations_since_gc = 0;
        debug_assert!(self.active_roots.is_empty());
        let mut root = self.alloc_node(Node::Template(term));
        for (ty, argument) in signature.params.iter().zip(arguments) {
            let value = match ty.as_str() {
                "i32" => WasmValue::I32(*argument as i32),
                "i64" => WasmValue::I64(*argument),
                other => {
                    return Err(WasmSkiRunError::new(format!(
                        "unsupported entry argument type {other}"
                    )));
                }
            };
            let value = self.value_node(value);
            root = self.alloc_node(Node::App(root, value));
        }
        let world = self.value_node(WasmValue::World(self.world));
        root = self.alloc_node(Node::App(root, world));
        let return_continuation = self.alloc_node(Node::Atom(format!(
            "$host.return.{}",
            signature.results.len()
        )));
        root = self.alloc_node(Node::App(root, return_continuation));

        let result = self.whnf(&root)?;
        let result = self.resolve(&result);
        let Node::Returned(values, WasmValue::World(world)) = &self.graph[result] else {
            return Err(WasmSkiRunError::new(format!(
                "function did not invoke its return continuation: {:?}",
                self.graph[result]
            )));
        };
        self.world = *world;
        values.iter().map(value_as_i64).collect()
    }

    pub fn memory(&self) -> &[u8] {
        &self.module.memory
    }

    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Show the live PureDOOM screen after each `interval` graph reductions.
    /// Returning false from the hook cancels execution (for example, when its
    /// window is closed).
    pub fn set_puredoom_progress_hook(
        &mut self,
        interval: u64,
        hook: impl FnMut(u64, Option<&[u32]>) -> bool + 'static,
    ) {
        self.progress_every = Some(interval.max(1));
        self.progress_hook = Some(Box::new(hook));
    }

    pub fn enable_profiling(&mut self, interval: u64) {
        self.profile = true;
        self.progress_every = Some(interval.max(1));
        let now = Instant::now();
        self.profile_started = now;
        self.profile_last_report = now;
        self.profile_last_steps = self.steps;
    }

    pub fn set_max_steps(&mut self, max_steps: u64) {
        self.max_steps = max_steps.max(1);
    }

    /// Expand the current 320x200 paletted screen to host ARGB pixels. Before
    /// video initialization allocates `screens[0]`, this intentionally returns
    /// a black frame.
    pub fn puredoom_framebuffer_argb(&self) -> Vec<u32> {
        self.puredoom_framebuffer_snapshot()
            .unwrap_or_else(|| vec![0xff00_0000; 320 * 200])
    }

    pub fn puredoom_framebuffer_rgb(&self) -> Option<Vec<u8>> {
        let (screen, palette) = self.puredoom_framebuffer_layout()?;
        let mut rgb = Vec::with_capacity(320 * 200 * 3);
        for pixel in &self.module.memory[screen..screen + 320 * 200] {
            let color = palette + usize::from(*pixel) * 3;
            rgb.extend_from_slice(&self.module.memory[color..color + 3]);
        }
        Some(rgb)
    }

    fn puredoom_framebuffer_snapshot(&self) -> Option<Vec<u32>> {
        let (screen, palette) = self.puredoom_framebuffer_layout()?;
        Some(
            (0..320 * 200)
                .map(|pixel| {
                    let index = self.module.memory[screen + pixel] as usize;
                    let color = palette + index * 3;
                    0xff00_0000
                        | u32::from(self.module.memory[color]) << 16
                        | u32::from(self.module.memory[color + 1]) << 8
                        | u32::from(self.module.memory[color + 2])
                })
                .collect(),
        )
    }

    fn puredoom_framebuffer_layout(&self) -> Option<(usize, usize)> {
        let Some(screen_global) = self.module.global_exports.get("screens") else {
            return None;
        };
        let Some(palette_global) = self.module.global_exports.get("screen_palette") else {
            return None;
        };
        let Some(WasmValue::I32(screens)) = self.module.globals.get(*screen_global) else {
            return None;
        };
        let Some(WasmValue::I32(palette)) = self.module.globals.get(*palette_global) else {
            return None;
        };
        let screens = *screens as u32 as usize;
        let palette = *palette as u32 as usize;
        let screen = self
            .module
            .memory
            .get(screens..screens.saturating_add(4))
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_le_bytes)
            .unwrap_or(0) as usize;
        if screen == 0
            || screen.saturating_add(320 * 200) > self.module.memory.len()
            || palette.saturating_add(256 * 3) > self.module.memory.len()
        {
            return None;
        }
        Some((screen, palette))
    }

    fn exported_c_i32(&self, name: &str) -> Option<i32> {
        let address = self
            .module
            .global_exports
            .get(name)
            .and_then(|index| self.module.globals.get(*index))
            .and_then(|value| match value {
                WasmValue::I32(value) => Some(*value as u32 as usize),
                _ => None,
            })?;
        self.module
            .memory
            .get(address..address.checked_add(4)?)
            .and_then(|bytes| bytes.try_into().ok())
            .map(i32::from_le_bytes)
    }

    fn sprite_init_state(&self) -> String {
        let mut state = [
            "firstspritelump",
            "lastspritelump",
            "numspritelumps",
            "spritewidth",
            "spriteoffset",
            "spritetopoffset",
        ]
        .into_iter()
        .filter_map(|name| {
            self.exported_c_i32(name)
                .map(|value| format!("{name}={value}(0x{value:08x})"))
        })
        .collect::<Vec<_>>()
        .join(" ");
        if let Some(WasmValue::I32(stack_pointer)) = self.module.globals.first() {
            state.push_str(&format!(
                " __stack_pointer={stack_pointer}(0x{stack_pointer:08x})"
            ));
        }
        state.push_str(" last_function=");
        state.push_str(&self.last_function_expansion);
        state
    }

    fn report_profile(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.profile_started).as_secs_f64();
        let interval = now.duration_since(self.profile_last_report).as_secs_f64();
        let interval_steps = self.steps.saturating_sub(self.profile_last_steps);
        let overall_rate = self.steps as f64 / elapsed.max(0.001);
        let interval_rate = interval_steps as f64 / interval.max(0.001);
        let graph_live = self.graph.len().saturating_sub(self.free_nodes.len());
        let stack_pointer = match self.module.globals.first() {
            Some(WasmValue::I32(value)) => format!("{value}(0x{value:08x})"),
            _ => "n/a".to_owned(),
        };
        let (screen_state, screen_description) =
            if let Some((screen, palette)) = self.puredoom_framebuffer_layout() {
                let palette_ready = self.module.memory[palette..palette + 256 * 3]
                    .iter()
                    .any(|byte| *byte != 0);
                let changed_pixels = self.module.memory[screen..screen + 320 * 200]
                    .iter()
                    .filter(|byte| **byte != 0)
                    .count();
                if changed_pixels != 0 && palette_ready {
                    (3, format!("visible({changed_pixels}/64000), palette ready"))
                } else if palette_ready {
                    (2, "palette-ready, black screen".to_owned())
                } else if changed_pixels != 0 {
                    (1, format!("drawn({changed_pixels}/64000), palette pending"))
                } else {
                    (1, "allocated, palette pending".to_owned())
                }
            } else {
                (0, "not allocated".to_owned())
            };

        eprintln!(
            "profile: entry={} steps={} elapsed={elapsed:.1}s rate={:.0}k/s recent={:.0}k/s graph={graph_live}/{} memory={:.1}MiB stack={stack_pointer} wad={}/{} screen={screen_description}",
            self.profile_entry,
            self.steps,
            overall_rate / 1000.0,
            interval_rate / 1000.0,
            self.graph.len(),
            self.module.memory.len() as f64 / (1024.0 * 1024.0),
            self.file_position,
            self.wad.len(),
        );
        if screen_state > self.profile_screen_state {
            eprintln!(
                "profile: framebuffer transition at step {} ({elapsed:.1}s): {screen_description}",
                self.steps
            );
            self.profile_screen_state = screen_state;
        }
        if !self.profile_message.is_empty() {
            eprintln!("profile: PureDOOM phase: {}", self.profile_message);
        }
        let mut hot = self
            .profile_function_calls
            .iter()
            .map(|(name, count)| (name.as_str(), *count))
            .collect::<Vec<_>>();
        hot.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
        let hot = hot
            .into_iter()
            .take(6)
            .map(|(name, count)| format!("{name}:{count}"))
            .collect::<Vec<_>>()
            .join(" ");
        if !hot.is_empty() {
            eprintln!("profile: hot function expansions: {hot}");
        }
        let mut primitives = self
            .profile_primitive_calls
            .iter()
            .map(|(name, count)| (name.as_str(), *count))
            .collect::<Vec<_>>();
        primitives.sort_unstable_by_key(|(_, count)| std::cmp::Reverse(*count));
        let primitives = primitives
            .into_iter()
            .take(8)
            .map(|(name, count)| format!("{name}:{count}"))
            .collect::<Vec<_>>()
            .join(" ");
        if !primitives.is_empty() {
            eprintln!("profile: hot primitives: {primitives}");
        }
        let [s, k, i, boolean, atom] = self.profile_reductions;
        eprintln!("profile: reductions S={s} K={k} I={i} bool={boolean} atom={atom}");
        self.profile_last_report = now;
        self.profile_last_steps = self.steps;
    }

    fn alloc_node(&mut self, node: Node) -> Ref {
        self.allocations_since_gc += 1;
        let reference = if let Some(reference) = self.free_nodes.pop() {
            self.graph[reference] = node;
            reference
        } else {
            let reference = self.graph.len();
            self.graph.push(node);
            reference
        };
        reference
    }

    fn collect_graph(&mut self) {
        let mut marked = vec![false; self.graph.len()];
        let mut pending = self.active_roots.clone();
        while let Some(reference) = pending.pop() {
            if reference >= self.graph.len() || marked[reference] {
                continue;
            }
            marked[reference] = true;
            match self.graph[reference] {
                Node::App(function, argument) => {
                    pending.push(function);
                    pending.push(argument);
                }
                Node::Ind(target) => pending.push(target),
                _ => {}
            }
        }
        for (reference, live) in marked.into_iter().enumerate() {
            if !live && !matches!(self.graph[reference], Node::Free) {
                self.graph[reference] = Node::Free;
                self.free_nodes.push(reference);
            }
        }
        self.allocations_since_gc = 0;
    }

    fn value_node(&mut self, value: WasmValue) -> Ref {
        self.alloc_node(Node::Value(value))
    }

    fn resolve(&mut self, node: &Ref) -> Ref {
        let mut target = *node;
        while let Node::Ind(next) = self.graph[target] {
            target = next;
        }

        // Graph rewriting naturally creates long chains of indirections. Make
        // every node on the traversed path point straight at the result so
        // recursive SKI loops do not become progressively slower over time.
        let mut current = *node;
        while current != target {
            let next = match self.graph[current] {
                Node::Ind(next) => next,
                _ => break,
            };
            self.graph[current] = Node::Ind(target);
            current = next;
        }
        target
    }

    fn nth_arg(&self, spine: &[Ref], index: usize) -> Ref {
        match self.graph[spine[spine.len() - index]] {
            Node::App(_, argument) => argument,
            _ => unreachable!("spine entries are applications"),
        }
    }

    fn allocate(&mut self, size: usize) -> Result<usize> {
        let address = (self.brk + 7) & !7;
        let end = address
            .checked_add(size.max(1))
            .ok_or_else(|| WasmSkiRunError::new("host allocation overflow"))?;
        if end > self.module.memory.len() {
            let pages = end.div_ceil(65_536);
            self.module.memory.resize(pages * 65_536, 0);
        }
        self.brk = end;
        Ok(address)
    }

    fn read_cstring(&self, pointer: i32) -> Result<String> {
        let pointer = pointer as u32 as usize;
        let bytes = self
            .module
            .memory
            .get(pointer..)
            .ok_or_else(|| WasmSkiRunError::new("string pointer is outside memory"))?;
        let length = bytes
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(|| WasmSkiRunError::new("unterminated string"))?;
        Ok(String::from_utf8_lossy(&bytes[..length]).into_owned())
    }

    fn whnf(&mut self, root: &Ref) -> Result<Ref> {
        self.active_roots.push(*root);
        let result = self.whnf_inner(root);
        let popped = self.active_roots.pop();
        debug_assert_eq!(popped, Some(*root));
        result
    }

    fn whnf_inner(&mut self, root: &Ref) -> Result<Ref> {
        // Reuse this allocation across reductions. PureDOOM performs hundreds of
        // millions of small graph rewrites, so allocating a fresh spine for every
        // one is needlessly expensive. Recursive calls still get an independent
        // scratch spine, as required while forcing strict arguments.
        let mut spine = Vec::new();
        let mut head = self.resolve(root);
        loop {
            if self.allocations_since_gc >= GRAPH_GC_ALLOCATION_INTERVAL {
                self.collect_graph();
            }
            self.steps += 1;
            if self.steps > self.max_steps {
                return Err(WasmSkiRunError::new(
                    "SKI reduction exceeded its step budget",
                ));
            }
            if self
                .progress_every
                .is_some_and(|interval| interval != 0 && self.steps % interval == 0)
            {
                eprintln!("wasm-ski: {} reductions", self.steps);
                if self.profile {
                    self.report_profile();
                }
                if let Some(mut hook) = self.progress_hook.take() {
                    let pixels = self.puredoom_framebuffer_snapshot();
                    let keep_running = hook(self.steps, pixels.as_deref());
                    self.progress_hook = Some(hook);
                    if !keep_running {
                        return Err(WasmSkiRunError::new(
                            "Wasm-SKI execution cancelled from the progress window",
                        ));
                    }
                }
            }

            loop {
                enum Walk {
                    App(Ref),
                    Template(Rc<SkiTerm>),
                    Head,
                }
                let walk = match &self.graph[head] {
                    Node::App(function, _) => Walk::App(*function),
                    Node::Template(term) => Walk::Template(term.clone()),
                    _ => Walk::Head,
                };
                match walk {
                    Walk::App(function) => {
                        spine.push(head);
                        head = self.resolve(&function);
                    }
                    Walk::Template(term) => match &*term {
                        SkiTerm::S => self.graph[head] = Node::S,
                        SkiTerm::K => self.graph[head] = Node::K,
                        SkiTerm::I => self.graph[head] = Node::I,
                        SkiTerm::Atom(atom) => self.graph[head] = Node::Atom(atom.clone()),
                        SkiTerm::App(function, argument) => {
                            let function = self.alloc_node(Node::Template(function.clone()));
                            let argument = self.alloc_node(Node::Template(argument.clone()));
                            self.graph[head] = Node::App(function, argument);
                        }
                    },
                    Walk::Head => break,
                }
            }
            let nargs = spine.len();

            enum Head {
                S,
                K,
                I,
                Bool(bool),
                Atom(String),
                Value,
            }
            let kind = match &self.graph[head] {
                Node::S => Head::S,
                Node::K => Head::K,
                Node::I => Head::I,
                Node::Bool(value) => Head::Bool(*value),
                Node::Atom(name) => Head::Atom(name.clone()),
                Node::Value(_) | Node::Returned(..) => Head::Value,
                Node::Template(..) | Node::App(..) | Node::Ind(..) | Node::Free => {
                    unreachable!("head was resolved, unfolded and unwound")
                }
            };

            match kind {
                Head::I if nargs >= 1 => {
                    if self.profile {
                        self.profile_reductions[2] += 1;
                    }
                    let argument = self.nth_arg(&spine, 1);
                    self.whnf(&argument)?;
                    let redex = spine[nargs - 1];
                    self.graph[redex] = Node::Ind(argument);
                    spine.truncate(nargs - 1);
                    head = self.resolve(&redex);
                }
                Head::K if nargs >= 2 => {
                    if self.profile {
                        self.profile_reductions[1] += 1;
                    }
                    let kept = self.nth_arg(&spine, 1);
                    let discarded = self.nth_arg(&spine, 2);
                    self.whnf(&discarded)?;
                    let redex = spine[nargs - 2];
                    self.graph[redex] = Node::Ind(kept);
                    spine.truncate(nargs - 2);
                    head = self.resolve(&redex);
                }
                Head::S if nargs >= 3 => {
                    if self.profile {
                        self.profile_reductions[0] += 1;
                    }
                    let function = self.nth_arg(&spine, 1);
                    let argument = self.nth_arg(&spine, 2);
                    let value = self.nth_arg(&spine, 3);
                    self.whnf(&value)?;
                    let left = self.alloc_node(Node::App(function, value));
                    let right = self.alloc_node(Node::App(argument, value));
                    let redex = spine[nargs - 3];
                    self.graph[redex] = Node::App(left, right);
                    spine.truncate(nargs - 3);
                    head = redex;
                }
                Head::Bool(condition) if nargs >= 2 => {
                    if self.profile {
                        self.profile_reductions[3] += 1;
                    }
                    let selected = self.nth_arg(&spine, usize::from(!condition) + 1);
                    let redex = spine[nargs - 2];
                    self.graph[redex] = Node::Ind(selected);
                    spine.truncate(nargs - 2);
                    head = self.resolve(&redex);
                }
                Head::Atom(name) => {
                    if self.profile {
                        self.profile_reductions[4] += 1;
                    }
                    let Some((redex, outer_spine)) =
                        self.reduce_atom(&head, &name, &spine, nargs)?
                    else {
                        return Ok(self.resolve(root));
                    };
                    spine.truncate(outer_spine);
                    head = self.resolve(&redex);
                }
                Head::Value | Head::S | Head::K | Head::I | Head::Bool(_) => {
                    return Ok(self.resolve(root));
                }
            }
        }
    }

    fn reduce_atom(
        &mut self,
        head: &Ref,
        name: &str,
        spine: &[Ref],
        nargs: usize,
    ) -> Result<Option<(Ref, usize)>> {
        if self.module.functions.contains_key(name) {
            self.last_function_expansion.clear();
            self.last_function_expansion.push_str(name);
            if self.profile {
                *self
                    .profile_function_calls
                    .entry(name.to_owned())
                    .or_default() += 1;
            }
            let term = self.module.function_term(name)?;
            let function = self.alloc_node(Node::Template(term));
            self.graph[*head] = Node::Ind(function);
            return Ok(Some((*head, nargs)));
        }
        if let Some(import) = self.module.imports.get(name).cloned() {
            let arity = match import.as_str() {
                "strlen" => 3,
                _ => {
                    return Err(WasmSkiRunError::new(format!(
                        "unsupported Wasm import `{import}`"
                    )));
                }
            };
            if nargs < arity {
                return Ok(None);
            }
            let args = (1..=arity)
                .map(|index| self.nth_arg(spine, index))
                .collect::<Vec<_>>();
            let result = self.apply_import(&import, &args)?;
            let redex = spine[nargs - arity];
            self.graph[redex] = Node::Ind(result);
            return Ok(Some((redex, nargs - arity)));
        }
        if let Some(arity) = host_arity(name) {
            if nargs < arity {
                return Ok(None);
            }
            let arguments = (1..=arity)
                .map(|index| self.nth_arg(spine, index))
                .collect::<Vec<_>>();
            let result = self.apply_host(name, &arguments)?;
            let redex = spine[nargs - arity];
            self.graph[redex] = Node::Ind(result);
            return Ok(Some((redex, nargs - arity)));
        }
        if let Some(results) = name.strip_prefix("$host.return.") {
            let results = parse_usize(results, "return result count")?;
            let arity = results + 1;
            if nargs < arity {
                return Ok(None);
            }
            let mut values = Vec::with_capacity(results);
            for index in 1..=results {
                values.push(self.force_value(&self.nth_arg(spine, index))?);
            }
            let world = self.force_value(&self.nth_arg(spine, arity))?;
            expect_world(&world)?;
            let redex = spine[nargs - arity];
            self.graph[redex] = Node::Returned(values, world);
            return Ok(Some((redex, nargs - arity)));
        }
        if name == "wasm.unit" {
            self.graph[*head] = Node::Value(WasmValue::Unit);
            return Ok(Some((*head, nargs)));
        }
        if let Some(arity) = primitive_arity(name) {
            if nargs < arity {
                return Ok(None);
            }
            if self.profile {
                *self
                    .profile_primitive_calls
                    .entry(name.to_owned())
                    .or_default() += 1;
            }
            let arguments = (1..=arity)
                .map(|index| self.nth_arg(spine, index))
                .collect::<Vec<_>>();
            let result = self.apply_primitive(name, &arguments)?;
            let redex = spine[nargs - arity];
            self.graph[redex] = Node::Ind(result);
            return Ok(Some((redex, nargs - arity)));
        }
        Ok(None)
    }

    fn apply_host(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        let world_index = arguments.len() - 2;
        let world = self.force_value(&arguments[world_index])?;
        expect_world(&world)?;
        let continuation = arguments[world_index + 1];
        let result = match name {
            "$host.print" => {
                let pointer = expect_i32(&self.force_value(&arguments[0])?)?;
                let message = self.read_cstring(pointer)?;
                if self.profile {
                    let message = message.trim();
                    if !message.is_empty() {
                        self.profile_message.clear();
                        self.profile_message.push_str(message);
                    }
                }
                if self.trace {
                    eprintln!("PureDOOM: {message}");
                }
                None
            }
            "$host.malloc" => {
                let size = expect_i32(&self.force_value(&arguments[0])?)?.max(1) as usize;
                Some(WasmValue::I32(self.allocate(size)? as i32))
            }
            "$host.free" => {
                self.force_value(&arguments[0])?;
                None
            }
            "$host.open" => {
                let pointer = expect_i32(&self.force_value(&arguments[0])?)?;
                let filename = self.read_cstring(pointer)?;
                let mode_pointer = expect_i32(&self.force_value(&arguments[1])?)?;
                let mode = self.read_cstring(mode_pointer)?;
                let basename = filename.rsplit(['/', '\\']).next().unwrap_or(&filename);
                let handle = if basename.eq_ignore_ascii_case("doom1.wad")
                    && mode.starts_with('r')
                    && !self.wad.is_empty()
                {
                    self.file_position = 0;
                    1
                } else if mode.starts_with('w') {
                    // PureDOOM may save .doomrc or screenshots. Keep a valid
                    // write-only sink without confusing it with the WAD.
                    2
                } else {
                    0
                };
                if self.trace {
                    eprintln!("PureDOOM open: {filename} ({mode}) -> {handle}");
                }
                Some(WasmValue::I32(handle))
            }
            "$host.close" => {
                self.force_value(&arguments[0])?;
                None
            }
            "$host.read" => {
                let handle = expect_i32(&self.force_value(&arguments[0])?)?;
                let destination = expect_i32(&self.force_value(&arguments[1])?)? as u32 as usize;
                let requested = expect_i32(&self.force_value(&arguments[2])?)?.max(0) as usize;
                if handle != 1 {
                    return self.apply_host_result(continuation, Some(WasmValue::I32(0)), &world);
                }
                let available = self.wad.len().saturating_sub(self.file_position);
                let length = requested.min(available);
                let end = checked_memory_end(destination, length, self.module.memory.len())?;
                self.module.memory[destination..end]
                    .copy_from_slice(&self.wad[self.file_position..self.file_position + length]);
                self.file_position += length;
                Some(WasmValue::I32(length as i32))
            }
            "$host.write" => {
                let handle = expect_i32(&self.force_value(&arguments[0])?)?;
                let pointer = expect_i32(&self.force_value(&arguments[1])?)? as u32 as usize;
                let length = expect_i32(&self.force_value(&arguments[2])?)?.max(0) as usize;
                checked_memory_end(pointer, length, self.module.memory.len())?;
                Some(WasmValue::I32(if handle == 2 { length as i32 } else { 0 }))
            }
            "$host.seek" => {
                let handle = expect_i32(&self.force_value(&arguments[0])?)?;
                let offset = expect_i32(&self.force_value(&arguments[1])?)? as i64;
                let origin = expect_i32(&self.force_value(&arguments[2])?)?;
                if handle != 1 {
                    return self.apply_host_result(continuation, Some(WasmValue::I32(-1)), &world);
                }
                let base = match origin {
                    0 => 0,
                    1 => self.file_position as i64,
                    2 => self.wad.len() as i64,
                    _ => return Err(WasmSkiRunError::new("invalid seek origin")),
                };
                self.file_position = (base + offset).clamp(0, self.wad.len() as i64) as usize;
                Some(WasmValue::I32(0))
            }
            "$host.tell" => {
                let handle = expect_i32(&self.force_value(&arguments[0])?)?;
                Some(WasmValue::I32(if handle == 1 {
                    self.file_position as i32
                } else {
                    -1
                }))
            }
            "$host.eof" => {
                let handle = expect_i32(&self.force_value(&arguments[0])?)?;
                Some(WasmValue::I32(i32::from(
                    handle != 1 || self.file_position >= self.wad.len(),
                )))
            }
            "$host.gettime" => {
                let seconds = expect_i32(&self.force_value(&arguments[0])?)? as u32 as usize;
                let micros = expect_i32(&self.force_value(&arguments[1])?)? as u32 as usize;
                self.ticks = self.ticks.wrapping_add(1);
                let sec = (self.ticks / 35) as i32;
                let usec = ((self.ticks % 35) * 1_000_000 / 35) as i32;
                self.write(seconds, &sec.to_le_bytes())?;
                self.write(micros, &usec.to_le_bytes())?;
                None
            }
            "$host.exit" => {
                let code = expect_i32(&self.force_value(&arguments[0])?)?;
                return Err(WasmSkiRunError::new(format!(
                    "PureDOOM requested exit({code})"
                )));
            }
            "$host.getenv" => {
                let pointer = expect_i32(&self.force_value(&arguments[0])?)?;
                let variable = self.read_cstring(pointer)?;
                if variable == "HOME" {
                    let pointer = self.allocate(2)?;
                    self.module.memory[pointer] = b'.';
                    self.module.memory[pointer + 1] = 0;
                    Some(WasmValue::I32(pointer as i32))
                } else {
                    Some(WasmValue::I32(0))
                }
            }
            _ => {
                return Err(WasmSkiRunError::new(format!(
                    "unknown host callback `{name}`"
                )));
            }
        };

        self.apply_host_result(continuation, result, &world)
    }

    fn apply_host_result(
        &mut self,
        continuation: Ref,
        result: Option<WasmValue>,
        input_world: &WasmValue,
    ) -> Result<Ref> {
        let world = self.next_world(input_world)?;
        let mut expression = continuation;
        if let Some(result) = result {
            let result = self.value_node(result);
            expression = self.alloc_node(Node::App(expression, result));
        }
        let world = self.value_node(world);
        Ok(self.alloc_node(Node::App(expression, world)))
    }

    fn apply_import(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        match name {
            "strlen" => {
                let pointer = expect_i32(&self.force_value(&arguments[0])?)? as u32 as usize;
                let world = self.force_value(&arguments[1])?;
                expect_world(&world)?;
                let end = self.module.memory[pointer..]
                    .iter()
                    .position(|byte| *byte == 0)
                    .map(|length| pointer + length)
                    .ok_or_else(|| WasmSkiRunError::new("strlen reached the end of memory"))?;
                let length = self.value_node(WasmValue::I32((end - pointer) as i32));
                let call = self.alloc_node(Node::App(arguments[2], length));
                let world = self.value_node(world);
                Ok(self.alloc_node(Node::App(call, world)))
            }
            _ => Err(WasmSkiRunError::new(format!("unsupported import `{name}`"))),
        }
    }

    fn force_value(&mut self, node: &Ref) -> Result<WasmValue> {
        let reduced = self.whnf(node)?;
        let head = self.resolve(&reduced);
        let value = match &self.graph[head] {
            Node::Value(value) => Some(value.clone()),
            _ => None,
        };
        value.ok_or_else(|| WasmSkiRunError::new("expected a Wasm value"))
    }

    fn force_symbol(&mut self, node: &Ref) -> Result<String> {
        let reduced = self.whnf(node)?;
        let head = self.resolve(&reduced);
        let symbol = match &self.graph[head] {
            Node::Atom(symbol) => Some(symbol.clone()),
            _ => None,
        };
        symbol.ok_or_else(|| WasmSkiRunError::new("expected a static Wasm operand"))
    }

    fn next_world(&mut self, input: &WasmValue) -> Result<WasmValue> {
        expect_world(input)?;
        self.world = self.world.wrapping_add(1);
        Ok(WasmValue::World(self.world))
    }

    fn apply_primitive(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        let value = match name {
            "wasm.i32_const" => {
                WasmValue::I32(parse_i32_symbol(&self.force_symbol(&arguments[0])?)?)
            }
            "wasm.i64_const" => {
                WasmValue::I64(parse_i64_symbol(&self.force_symbol(&arguments[0])?)?)
            }
            "wasm.f64_const" => WasmValue::F64(parse_hex_u64(&self.force_symbol(&arguments[0])?)?),
            "wasm.i32_to_church_bool" => {
                let condition = expect_i32(&self.force_value(&arguments[0])?)? != 0;
                return Ok(self.alloc_node(Node::Bool(condition)));
            }
            "wasm.global_get" => {
                let index = parse_usize(&self.force_symbol(&arguments[0])?, "global index")?;
                expect_world(&self.force_value(&arguments[1])?)?;
                self.module
                    .globals
                    .get(index)
                    .cloned()
                    .ok_or_else(|| WasmSkiRunError::new("global.get index out of range"))?
            }
            "wasm.global_set" => {
                let index = parse_usize(&self.force_symbol(&arguments[0])?, "global index")?;
                let value = self.force_value(&arguments[1])?;
                let world = self.force_value(&arguments[2])?;
                let slot = self
                    .module
                    .globals
                    .get_mut(index)
                    .ok_or_else(|| WasmSkiRunError::new("global.set index out of range"))?;
                *slot = value;
                self.next_world(&world)?
            }
            name if is_load(name) => return self.apply_load(name, arguments),
            name if is_store(name) => return self.apply_store(name, arguments),
            "wasm.memory_fill" => {
                self.force_symbol(&arguments[0])?;
                let destination = expect_i32(&self.force_value(&arguments[1])?)? as u32 as usize;
                let byte = expect_i32(&self.force_value(&arguments[2])?)? as u8;
                let length = expect_i32(&self.force_value(&arguments[3])?)? as u32 as usize;
                let world = self.force_value(&arguments[4])?;
                let end = checked_memory_end(destination, length, self.module.memory.len())?;
                self.module.memory[destination..end].fill(byte);
                self.next_world(&world)?
            }
            "wasm.memory_copy" => {
                self.force_symbol(&arguments[0])?;
                self.force_symbol(&arguments[1])?;
                let destination = expect_i32(&self.force_value(&arguments[2])?)? as u32 as usize;
                let source = expect_i32(&self.force_value(&arguments[3])?)? as u32 as usize;
                let length = expect_i32(&self.force_value(&arguments[4])?)? as u32 as usize;
                let world = self.force_value(&arguments[5])?;
                checked_memory_end(destination, length, self.module.memory.len())?;
                let source_end = checked_memory_end(source, length, self.module.memory.len())?;
                self.module
                    .memory
                    .copy_within(source..source_end, destination);
                self.next_world(&world)?
            }
            "wasm.table_get_funcref" => {
                let expected_type = self.force_symbol(&arguments[0])?;
                self.force_symbol(&arguments[1])?;
                let index = expect_i32(&self.force_value(&arguments[2])?)? as u32 as usize;
                expect_world(&self.force_value(&arguments[3])?)?;
                let function = self
                    .module
                    .table
                    .get(index)
                    .and_then(Clone::clone)
                    .ok_or_else(|| {
                        WasmSkiRunError::new(format!(
                            "undefined table entry {index} for {expected_type}"
                        ))
                    })?;
                if self.trace {
                    eprintln!("wasm.table_get_funcref {expected_type}[{index}] -> {function}");
                }
                return Ok(self.alloc_node(Node::Atom(function)));
            }
            _ => return self.apply_numeric_primitive(name, arguments),
        };
        Ok(self.value_node(value))
    }

    fn apply_numeric_primitive(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        let unary_i32 = |machine: &mut Self| -> Result<i32> {
            expect_i32(&machine.force_value(&arguments[0])?)
        };
        let binary_i32 = |machine: &mut Self| -> Result<(i32, i32)> {
            Ok((
                expect_i32(&machine.force_value(&arguments[0])?)?,
                expect_i32(&machine.force_value(&arguments[1])?)?,
            ))
        };
        let binary_i64 = |machine: &mut Self| -> Result<(i64, i64)> {
            Ok((
                expect_i64(&machine.force_value(&arguments[0])?)?,
                expect_i64(&machine.force_value(&arguments[1])?)?,
            ))
        };

        let value = match name {
            "wasm.i32_eqz" => WasmValue::I32(i32::from(unary_i32(self)? == 0)),
            "wasm.i32_extend8_s" => WasmValue::I32(unary_i32(self)? as i8 as i32),
            "wasm.i32_extend16_s" => WasmValue::I32(unary_i32(self)? as i16 as i32),
            "wasm.i32_wrap_i64" => {
                WasmValue::I32(expect_i64(&self.force_value(&arguments[0])?)? as i32)
            }
            "wasm.i64_extend_i32_s" => WasmValue::I64(unary_i32(self)? as i64),
            "wasm.i64_extend_i32_u" => WasmValue::I64(unary_i32(self)? as u32 as i64),
            "wasm.i64_extend32_s" => {
                WasmValue::I64(expect_i64(&self.force_value(&arguments[0])?)? as i32 as i64)
            }
            "wasm.f64_convert_i32_s" => WasmValue::F64((unary_i32(self)? as f64).to_bits()),
            "wasm.f64_convert_i32_u" => WasmValue::F64((unary_i32(self)? as u32 as f64).to_bits()),
            "wasm.i32_trunc_sat_f64_s" => {
                let bits = expect_f64(&self.force_value(&arguments[0])?)?;
                WasmValue::I32(f64::from_bits(bits) as i32)
            }
            name if name.starts_with("wasm.i32_") => {
                let (left, right) = binary_i32(self)?;
                let shift = (right as u32) & 31;
                WasmValue::I32(match name {
                    "wasm.i32_add" => left.wrapping_add(right),
                    "wasm.i32_sub" => left.wrapping_sub(right),
                    "wasm.i32_mul" => left.wrapping_mul(right),
                    "wasm.i32_div_s" => left
                        .checked_div(right)
                        .ok_or_else(|| WasmSkiRunError::new("i32.div_s trap"))?,
                    "wasm.i32_div_u" => {
                        ((left as u32)
                            .checked_div(right as u32)
                            .ok_or_else(|| WasmSkiRunError::new("i32.div_u trap"))?)
                            as i32
                    }
                    "wasm.i32_rem_s" if right == -1 => 0,
                    "wasm.i32_rem_s" => left
                        .checked_rem(right)
                        .ok_or_else(|| WasmSkiRunError::new("i32.rem_s trap"))?,
                    "wasm.i32_rem_u" => {
                        ((left as u32)
                            .checked_rem(right as u32)
                            .ok_or_else(|| WasmSkiRunError::new("i32.rem_u trap"))?)
                            as i32
                    }
                    "wasm.i32_and" => left & right,
                    "wasm.i32_or" => left | right,
                    "wasm.i32_xor" => left ^ right,
                    "wasm.i32_shl" => left.wrapping_shl(shift),
                    "wasm.i32_shr_s" => left.wrapping_shr(shift),
                    "wasm.i32_shr_u" => ((left as u32).wrapping_shr(shift)) as i32,
                    "wasm.i32_eq" => i32::from(left == right),
                    "wasm.i32_ne" => i32::from(left != right),
                    "wasm.i32_lt_s" => i32::from(left < right),
                    "wasm.i32_lt_u" => i32::from((left as u32) < right as u32),
                    "wasm.i32_gt_s" => i32::from(left > right),
                    "wasm.i32_gt_u" => i32::from((left as u32) > right as u32),
                    "wasm.i32_le_s" => i32::from(left <= right),
                    "wasm.i32_le_u" => i32::from((left as u32) <= right as u32),
                    "wasm.i32_ge_s" => i32::from(left >= right),
                    "wasm.i32_ge_u" => i32::from((left as u32) >= right as u32),
                    _ => return Err(WasmSkiRunError::new(format!("unknown primitive `{name}`"))),
                })
            }
            name if name.starts_with("wasm.i64_") => {
                let (left, right) = binary_i64(self)?;
                let shift = (right as u32) & 63;
                match name {
                    "wasm.i64_and" => WasmValue::I64(left & right),
                    "wasm.i64_mul" => WasmValue::I64(left.wrapping_mul(right)),
                    "wasm.i64_shl" => WasmValue::I64(left.wrapping_shl(shift)),
                    "wasm.i64_shr_s" => WasmValue::I64(left.wrapping_shr(shift)),
                    "wasm.i64_shr_u" => WasmValue::I64(((left as u64) >> shift) as i64),
                    "wasm.i64_ne" => WasmValue::I32(i32::from(left != right)),
                    "wasm.i64_gt_u" => WasmValue::I32(i32::from((left as u64) > right as u64)),
                    _ => return Err(WasmSkiRunError::new(format!("unknown primitive `{name}`"))),
                }
            }
            name if name.starts_with("wasm.f64_") => {
                let left = f64::from_bits(expect_f64(&self.force_value(&arguments[0])?)?);
                let right = f64::from_bits(expect_f64(&self.force_value(&arguments[1])?)?);
                match name {
                    "wasm.f64_mul" => WasmValue::F64((left * right).to_bits()),
                    "wasm.f64_div" => WasmValue::F64((left / right).to_bits()),
                    "wasm.f64_lt" => WasmValue::I32(i32::from(left < right)),
                    "wasm.f64_ge" => WasmValue::I32(i32::from(left >= right)),
                    _ => return Err(WasmSkiRunError::new(format!("unknown primitive `{name}`"))),
                }
            }
            _ => return Err(WasmSkiRunError::new(format!("unknown primitive `{name}`"))),
        };
        Ok(self.value_node(value))
    }

    fn apply_load(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        self.force_symbol(&arguments[0])?;
        let offset = parse_prefixed_usize(&self.force_symbol(&arguments[1])?, "offset=")?;
        self.force_symbol(&arguments[2])?;
        let address = expect_i32(&self.force_value(&arguments[3])?)? as u32 as usize;
        expect_world(&self.force_value(&arguments[4])?)?;
        let address = address
            .checked_add(offset)
            .ok_or_else(|| WasmSkiRunError::new("load address overflow"))?;
        let width = match name {
            "wasm.i32_load" | "wasm.i64_load32_s" => 4,
            "wasm.i32_load8_s" | "wasm.i32_load8_u" => 1,
            "wasm.i32_load16_s" | "wasm.i32_load16_u" => 2,
            "wasm.i64_load" => 8,
            _ => return Err(WasmSkiRunError::new(format!("unknown load `{name}`"))),
        };
        checked_memory_end(address, width, self.module.memory.len()).map_err(|error| {
            WasmSkiRunError::new(format!(
                "{name} at base=0x{:x} offset={offset}: {error}",
                address.saturating_sub(offset)
            ))
        })?;
        let (width, value) = match name {
            "wasm.i32_load" => (4, WasmValue::I32(self.read_u32(address)? as i32)),
            "wasm.i32_load8_s" => (1, WasmValue::I32(self.read_u8(address)? as i8 as i32)),
            "wasm.i32_load8_u" => (1, WasmValue::I32(self.read_u8(address)? as i32)),
            "wasm.i32_load16_s" => (2, WasmValue::I32(self.read_u16(address)? as i16 as i32)),
            "wasm.i32_load16_u" => (2, WasmValue::I32(self.read_u16(address)? as i32)),
            "wasm.i64_load" => (8, WasmValue::I64(self.read_u64(address)? as i64)),
            "wasm.i64_load32_s" => (4, WasmValue::I64(self.read_u32(address)? as i32 as i64)),
            _ => return Err(WasmSkiRunError::new(format!("unknown load `{name}`"))),
        };
        debug_assert_eq!(
            width,
            checked_memory_end(address, width, self.module.memory.len())? - address
        );
        Ok(self.value_node(value))
    }

    fn apply_store(&mut self, name: &str, arguments: &[Ref]) -> Result<Ref> {
        self.force_symbol(&arguments[0])?;
        let offset = parse_prefixed_usize(&self.force_symbol(&arguments[1])?, "offset=")?;
        self.force_symbol(&arguments[2])?;
        let address = expect_i32(&self.force_value(&arguments[3])?)? as u32 as usize;
        let value = self.force_value(&arguments[4])?;
        let world = self.force_value(&arguments[5])?;
        let address = address
            .checked_add(offset)
            .ok_or_else(|| WasmSkiRunError::new("store address overflow"))?;
        let write_result = match name {
            "wasm.i32_store" => self.write(address, &expect_i32(&value)?.to_le_bytes()),
            "wasm.i32_store8" => self.write(address, &[expect_i32(&value)? as u8]),
            "wasm.i32_store16" => self.write(address, &(expect_i32(&value)? as u16).to_le_bytes()),
            "wasm.i64_store" => self.write(address, &expect_i64(&value)?.to_le_bytes()),
            "wasm.i64_store32" => self.write(address, &(expect_i64(&value)? as u32).to_le_bytes()),
            _ => return Err(WasmSkiRunError::new(format!("unknown store `{name}`"))),
        };
        write_result.map_err(|error| {
            WasmSkiRunError::new(format!(
                "{name} at base=0x{:x} offset={offset}: {error}; {}",
                address.saturating_sub(offset),
                self.sprite_init_state()
            ))
        })?;
        if self.trace && (214_576..=214_632).contains(&address) {
            eprintln!("{name} callback slot @{address} = {value:?}");
        }
        let world = self.next_world(&world)?;
        Ok(self.value_node(world))
    }

    fn read_u8(&self, address: usize) -> Result<u8> {
        self.module.memory.get(address).copied().ok_or_else(|| {
            WasmSkiRunError::new(format!(
                "out-of-bounds memory load: address=0x{address:x}, memory_len=0x{:x}",
                self.module.memory.len()
            ))
        })
    }

    fn read_u16(&self, address: usize) -> Result<u16> {
        let bytes = self.read_array::<2>(address)?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn read_u32(&self, address: usize) -> Result<u32> {
        let bytes = self.read_array::<4>(address)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn read_u64(&self, address: usize) -> Result<u64> {
        let bytes = self.read_array::<8>(address)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn read_array<const N: usize>(&self, address: usize) -> Result<[u8; N]> {
        let end = checked_memory_end(address, N, self.module.memory.len())?;
        self.module.memory[address..end]
            .try_into()
            .map_err(|_| WasmSkiRunError::new("memory load width mismatch"))
    }

    fn write(&mut self, address: usize, bytes: &[u8]) -> Result<()> {
        let end = checked_memory_end(address, bytes.len(), self.module.memory.len())?;
        self.module.memory[address..end].copy_from_slice(bytes);
        Ok(())
    }
}

pub fn run_wasm_ski(source: &str, export: &str, arguments: &[i64]) -> Result<Vec<i64>> {
    WasmSkiMachine::from_source(source)?.call(export, arguments)
}

fn parse_ski_term(input: &str) -> Result<Rc<SkiTerm>> {
    let bytes = input.as_bytes();
    let mut stack: Vec<Option<Rc<SkiTerm>>> = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        match bytes[offset] {
            byte if byte.is_ascii_whitespace() => offset += 1,
            b'(' => {
                stack.push(None);
                offset += 1;
            }
            b')' => {
                let right = stack
                    .pop()
                    .flatten()
                    .ok_or_else(|| WasmSkiRunError::new("SKI application has no right operand"))?;
                let left = stack
                    .pop()
                    .flatten()
                    .ok_or_else(|| WasmSkiRunError::new("SKI application has no left operand"))?;
                if stack.pop().is_some_and(|marker| marker.is_some()) {
                    return Err(WasmSkiRunError::new("malformed SKI application marker"));
                }
                stack.push(Some(Rc::new(SkiTerm::App(left, right))));
                offset += 1;
            }
            _ => {
                let start = offset;
                while offset < bytes.len()
                    && !bytes[offset].is_ascii_whitespace()
                    && !matches!(bytes[offset], b'(' | b')')
                {
                    offset += 1;
                }
                let atom = &input[start..offset];
                let term = match atom {
                    "S" => SkiTerm::S,
                    "K" => SkiTerm::K,
                    "I" => SkiTerm::I,
                    _ => SkiTerm::Atom(atom.to_owned()),
                };
                stack.push(Some(Rc::new(term)));
            }
        }
    }
    match stack.pop().flatten() {
        Some(term) if stack.is_empty() => Ok(term),
        _ => Err(WasmSkiRunError::new("malformed or incomplete SKI term")),
    }
}

fn parse_func_type(declaration: &str) -> Result<FuncType> {
    let params = parse_type_list(declaration, "(param ");
    let results = parse_type_list(declaration, "(result ");
    Ok(FuncType { params, results })
}

fn parse_type_list(declaration: &str, prefix: &str) -> Vec<String> {
    declaration
        .find(prefix)
        .and_then(|start| {
            let values = &declaration[start + prefix.len()..];
            values.find(')').map(|end| values[..end].to_owned())
        })
        .map(|values| values.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn parse_field_usize(line: &str, field: &str) -> Result<usize> {
    let value = line
        .split_once(field)
        .map(|(_, value)| value)
        .ok_or_else(|| WasmSkiRunError::new(format!("missing field `{field}`")))?;
    let value = value
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .unwrap_or_default();
    parse_usize(value, field)
}

fn parse_const_offset(text: &str) -> Result<usize> {
    let value = text
        .split_once("offset=[(wasm.i32_const ")
        .and_then(|(_, value)| value.split_once(")]"))
        .map(|(value, _)| value)
        .ok_or_else(|| WasmSkiRunError::new("malformed active segment offset"))?;
    let value = parse_i32_symbol(value)?;
    usize::try_from(value).map_err(|_| WasmSkiRunError::new("negative active segment offset"))
}

fn parse_global_initializer(line: &str) -> Result<WasmValue> {
    if let Some(value) = line
        .split_once("= [(wasm.i32_const ")
        .and_then(|(_, value)| value.strip_suffix(")]"))
    {
        return Ok(WasmValue::I32(parse_i32_symbol(value)?));
    }
    if let Some(value) = line
        .split_once("= [(wasm.i64_const ")
        .and_then(|(_, value)| value.strip_suffix(")]"))
    {
        return Ok(WasmValue::I64(parse_i64_symbol(value)?));
    }
    Err(WasmSkiRunError::new("unsupported global initializer"))
}

fn decode_hex(hex: &str) -> Result<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return Err(WasmSkiRunError::new("odd-length hex data segment"));
    }
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair)
                .map_err(|_| WasmSkiRunError::new("invalid hex data segment"))?;
            u8::from_str_radix(text, 16)
                .map_err(|_| WasmSkiRunError::new("invalid hex data segment"))
        })
        .collect()
}

fn primitive_arity(name: &str) -> Option<usize> {
    Some(match name {
        "wasm.i32_const"
        | "wasm.i64_const"
        | "wasm.f64_const"
        | "wasm.i32_eqz"
        | "wasm.i32_extend8_s"
        | "wasm.i32_extend16_s"
        | "wasm.i32_wrap_i64"
        | "wasm.i64_extend_i32_s"
        | "wasm.i64_extend_i32_u"
        | "wasm.i64_extend32_s"
        | "wasm.f64_convert_i32_s"
        | "wasm.f64_convert_i32_u"
        | "wasm.i32_trunc_sat_f64_s"
        | "wasm.i32_to_church_bool" => 1,
        "wasm.global_get" => 2,
        "wasm.global_set" => 3,
        "wasm.i32_load" | "wasm.i32_load8_s" | "wasm.i32_load8_u" | "wasm.i32_load16_s"
        | "wasm.i32_load16_u" | "wasm.i64_load" | "wasm.i64_load32_s" => 5,
        "wasm.i32_store" | "wasm.i32_store8" | "wasm.i32_store16" | "wasm.i64_store"
        | "wasm.i64_store32" => 6,
        "wasm.memory_fill" => 5,
        "wasm.memory_copy" => 6,
        "wasm.table_get_funcref" => 4,
        name if name.starts_with("wasm.i32_")
            || name.starts_with("wasm.i64_")
            || name.starts_with("wasm.f64_") =>
        {
            2
        }
        _ => return None,
    })
}

fn host_arity(name: &str) -> Option<usize> {
    Some(match name {
        "$host.print" | "$host.malloc" | "$host.free" | "$host.close" | "$host.tell"
        | "$host.eof" | "$host.exit" | "$host.getenv" => 3,
        "$host.open" | "$host.gettime" => 4,
        "$host.read" | "$host.write" | "$host.seek" => 5,
        _ => return None,
    })
}

fn is_load(name: &str) -> bool {
    matches!(
        name,
        "wasm.i32_load"
            | "wasm.i32_load8_s"
            | "wasm.i32_load8_u"
            | "wasm.i32_load16_s"
            | "wasm.i32_load16_u"
            | "wasm.i64_load"
            | "wasm.i64_load32_s"
    )
}

fn is_store(name: &str) -> bool {
    matches!(
        name,
        "wasm.i32_store"
            | "wasm.i32_store8"
            | "wasm.i32_store16"
            | "wasm.i64_store"
            | "wasm.i64_store32"
    )
}

fn expect_i32(value: &WasmValue) -> Result<i32> {
    match value {
        WasmValue::I32(value) => Ok(*value),
        _ => Err(WasmSkiRunError::new("expected i32")),
    }
}

fn expect_i64(value: &WasmValue) -> Result<i64> {
    match value {
        WasmValue::I64(value) => Ok(*value),
        _ => Err(WasmSkiRunError::new("expected i64")),
    }
}

fn expect_f64(value: &WasmValue) -> Result<u64> {
    match value {
        WasmValue::F64(value) => Ok(*value),
        _ => Err(WasmSkiRunError::new("expected f64")),
    }
}

fn expect_world(value: &WasmValue) -> Result<()> {
    match value {
        WasmValue::World(_) => Ok(()),
        _ => Err(WasmSkiRunError::new("expected world token")),
    }
}

fn value_as_i64(value: &WasmValue) -> Result<i64> {
    match value {
        WasmValue::I32(value) => Ok(*value as i64),
        WasmValue::I64(value) => Ok(*value),
        WasmValue::F64(value) => Ok(*value as i64),
        _ => Err(WasmSkiRunError::new("entry returned a non-numeric value")),
    }
}

fn parse_i32_symbol(symbol: &str) -> Result<i32> {
    symbol
        .parse()
        .map_err(|_| WasmSkiRunError::new(format!("invalid i32 `{symbol}`")))
}

fn parse_i64_symbol(symbol: &str) -> Result<i64> {
    symbol
        .parse()
        .map_err(|_| WasmSkiRunError::new(format!("invalid i64 `{symbol}`")))
}

fn parse_hex_u64(symbol: &str) -> Result<u64> {
    let symbol = symbol.strip_prefix("0x").unwrap_or(symbol);
    u64::from_str_radix(symbol, 16)
        .map_err(|_| WasmSkiRunError::new(format!("invalid f64 bits `{symbol}`")))
}

fn parse_usize(value: &str, context: &str) -> Result<usize> {
    value
        .parse()
        .map_err(|_| WasmSkiRunError::new(format!("invalid {context}: `{value}`")))
}

fn parse_prefixed_usize(value: &str, prefix: &str) -> Result<usize> {
    parse_usize(
        value
            .strip_prefix(prefix)
            .ok_or_else(|| WasmSkiRunError::new(format!("expected `{prefix}` operand")))?,
        prefix,
    )
}

fn checked_memory_end(address: usize, width: usize, memory_len: usize) -> Result<usize> {
    let end = address
        .checked_add(width)
        .ok_or_else(|| WasmSkiRunError::new("memory address overflow"))?;
    if end > memory_len {
        return Err(WasmSkiRunError::new(format!(
            "out-of-bounds memory access: address=0x{address:x}, width={width}, end=0x{end:x}, memory_len=0x{memory_len:x}"
        )));
    }
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::{WasmSkiMachine, parse_ski_term};

    #[test]
    fn parses_binary_ski_applications() {
        assert_eq!(
            parse_ski_term("((S K) I)").unwrap().to_string(),
            "((S K) I)"
        );
    }

    #[test]
    fn executes_a_minimal_cps_ski_module() {
        // Function lambda: \x. \world. \return. return (x + 1) world.
        let wasm = [
            0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 2, 1, 0, 10, 9, 1, 7, 0,
            32, 0, 65, 1, 106, 11,
        ];
        let source = crate::wasm_lambda::transpile_wasm_to_ski(&wasm).unwrap();
        let mut machine = WasmSkiMachine::from_source(&source).unwrap();
        assert_eq!(machine.call("@f0", &[41]).unwrap(), [42]);
    }

    #[test]
    fn executes_memory_effects_from_generated_ski() {
        // (func (param i32 i32) (result i32)) store arg1 at arg0, then load it.
        let wasm = [
            0, 97, 115, 109, 1, 0, 0, 0, 1, 7, 1, 96, 2, 127, 127, 1, 127, 3, 2, 1, 0, 5, 3, 1, 0,
            1, 10, 16, 1, 14, 0, 32, 0, 32, 1, 54, 2, 0, 32, 0, 40, 2, 0, 11,
        ];
        let source = crate::wasm_lambda::transpile_wasm_to_ski(&wasm).unwrap();
        let mut machine = WasmSkiMachine::from_source(&source).unwrap();
        assert_eq!(machine.call("@f0", &[16, 1234]).unwrap(), [1234]);
        assert_eq!(&machine.memory()[16..20], &1234i32.to_le_bytes());
    }
}
