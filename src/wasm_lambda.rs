use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Write;

use crate::ski::{Ski, abstract_var, cbv_fixpoint_ski};
use wasmparser::{
    BlockType, DataKind, ElementItems, ElementKind, ExternalKind, FuncType, FunctionBody,
    GlobalType, KnownCustom, MemArg, Name, Operator, OperatorsReader, Parser, Payload, TypeRef,
    ValType, Validator,
};

#[derive(Debug, PartialEq, Eq)]
pub struct WasmLambdaError {
    message: String,
}

impl WasmLambdaError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for WasmLambdaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for WasmLambdaError {}

impl From<wasmparser::BinaryReaderError> for WasmLambdaError {
    fn from(error: wasmparser::BinaryReaderError) -> Self {
        Self::new(error.to_string())
    }
}

/// Summary returned by the streaming translator. The target is an applied
/// lambda calculus: control, calls, operand-stack values, and locals are lambdas,
/// while exact Wasm numeric, global, table, and memory behavior remains behind
/// `wasm.*` primitives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WasmLambdaStats {
    pub functions: usize,
    pub imported_functions: usize,
    pub primitives: usize,
}

pub fn transpile_wasm_to_lambda(bytes: &[u8]) -> Result<String, WasmLambdaError> {
    let mut output = Vec::new();
    write_wasm_lambda(bytes, &mut output)?;
    String::from_utf8(output).map_err(|error| WasmLambdaError::new(error.to_string()))
}

pub fn transpile_wasm_to_ski(bytes: &[u8]) -> Result<String, WasmLambdaError> {
    let mut output = Vec::new();
    write_wasm_ski(bytes, &mut output)?;
    String::from_utf8(output).map_err(|error| WasmLambdaError::new(error.to_string()))
}

pub fn write_wasm_lambda(
    bytes: &[u8],
    output: &mut dyn Write,
) -> Result<WasmLambdaStats, WasmLambdaError> {
    write_wasm(bytes, output, WasmBodyFormat::Lambda)
}

pub fn write_wasm_ski(
    bytes: &[u8],
    output: &mut dyn Write,
) -> Result<WasmLambdaStats, WasmLambdaError> {
    write_wasm(bytes, output, WasmBodyFormat::Ski)
}

fn write_wasm(
    bytes: &[u8],
    output: &mut dyn Write,
    format: WasmBodyFormat,
) -> Result<WasmLambdaStats, WasmLambdaError> {
    Validator::new()
        .validate_all(bytes)
        .map_err(|error| WasmLambdaError::new(format!("invalid WebAssembly module: {error}")))?;

    let program = Program::parse(bytes)?;
    let stats = WasmLambdaStats {
        functions: program.functions.len(),
        imported_functions: program.imported_functions,
        primitives: program.primitives.len(),
    };
    program.write(output, format)?;
    Ok(stats)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WasmBodyFormat {
    Lambda,
    Ski,
}

#[derive(Debug)]
struct Program {
    module_name: Option<String>,
    names: BTreeMap<u32, String>,
    types: Vec<FuncType>,
    function_types: Vec<u32>,
    global_types: Vec<ValType>,
    imports: Vec<ImportDecl>,
    imported_functions: usize,
    tables: Vec<String>,
    memories: Vec<String>,
    globals: Vec<GlobalDecl>,
    elements: Vec<ElementDecl>,
    data: Vec<DataDecl>,
    exports: Vec<ExportDecl>,
    start: Option<u32>,
    functions: Vec<Function>,
    primitives: BTreeSet<String>,
}

#[derive(Debug)]
struct ImportDecl {
    module: String,
    name: String,
    kind: String,
    function_index: Option<u32>,
    type_index: Option<u32>,
}

#[derive(Debug)]
struct GlobalDecl {
    ty: GlobalType,
    initializer: String,
}

#[derive(Debug)]
struct ElementDecl {
    kind: String,
    items: Vec<String>,
}

#[derive(Debug)]
struct DataDecl {
    kind: String,
    bytes: Vec<u8>,
}

#[derive(Debug)]
struct ExportDecl {
    name: String,
    kind: ExternalKind,
    index: u32,
}

#[derive(Debug)]
struct Function {
    index: u32,
    type_index: u32,
    locals: Vec<(u32, ValType)>,
    body: Vec<Instr>,
}

#[derive(Clone, Debug)]
enum Instr {
    Plain(PrimitiveCall),
    Block {
        block_type: BlockType,
        body: Vec<Instr>,
    },
    Loop {
        block_type: BlockType,
        body: Vec<Instr>,
    },
    If {
        block_type: BlockType,
        if_true: Vec<Instr>,
        if_false: Vec<Instr>,
    },
    Br(u32),
    BrIf(u32),
    BrTable {
        targets: Vec<u32>,
        default: u32,
    },
    Return,
    Call(u32),
    CallIndirect {
        type_index: u32,
        table_index: u32,
    },
    ReturnCall(u32),
    ReturnCallIndirect {
        type_index: u32,
        table_index: u32,
    },
    Unreachable,
}

#[derive(Clone, Debug)]
struct PrimitiveCall {
    name: String,
    arguments: Vec<String>,
    arity: Option<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SequenceEnd {
    End,
    Else,
}

impl Program {
    fn parse(bytes: &[u8]) -> Result<Self, WasmLambdaError> {
        let (module_name, names) = collect_names(bytes)?;
        let mut program = Self {
            module_name,
            names,
            types: Vec::new(),
            function_types: Vec::new(),
            global_types: Vec::new(),
            imports: Vec::new(),
            imported_functions: 0,
            tables: Vec::new(),
            memories: Vec::new(),
            globals: Vec::new(),
            elements: Vec::new(),
            data: Vec::new(),
            exports: Vec::new(),
            start: None,
            functions: Vec::new(),
            primitives: BTreeSet::new(),
        };

        let mut code_index = 0u32;
        for payload in Parser::new(0).parse_all(bytes) {
            match payload? {
                Payload::TypeSection(section) => {
                    program.types = section
                        .into_iter_err_on_gc_types()
                        .collect::<Result<Vec<_>, _>>()?;
                }
                Payload::ImportSection(section) => {
                    for import in section {
                        let import = import?;
                        let (kind, function_index, type_index) = match import.ty {
                            TypeRef::Func(type_index) | TypeRef::FuncExact(type_index) => {
                                let function_index = program.function_types.len() as u32;
                                program.function_types.push(type_index);
                                program.imported_functions += 1;
                                ("func".to_owned(), Some(function_index), Some(type_index))
                            }
                            TypeRef::Table(ty) => (format!("table {ty:?}"), None, None),
                            TypeRef::Memory(ty) => (format!("memory {ty:?}"), None, None),
                            TypeRef::Global(ty) => {
                                program.global_types.push(ty.content_type);
                                (format!("global {ty:?}"), None, None)
                            }
                            TypeRef::Tag(ty) => (format!("tag {ty:?}"), None, None),
                        };
                        program.imports.push(ImportDecl {
                            module: import.module.to_owned(),
                            name: import.name.to_owned(),
                            kind,
                            function_index,
                            type_index,
                        });
                    }
                }
                Payload::FunctionSection(section) => {
                    for type_index in section {
                        program.function_types.push(type_index?);
                    }
                }
                Payload::TableSection(section) => {
                    for table in section {
                        program.tables.push(format!("{:?}", table?));
                    }
                }
                Payload::MemorySection(section) => {
                    for memory in section {
                        program.memories.push(format!("{:?}", memory?));
                    }
                }
                Payload::GlobalSection(section) => {
                    for global in section {
                        let global = global?;
                        program.global_types.push(global.ty.content_type);
                        program.globals.push(GlobalDecl {
                            ty: global.ty,
                            initializer: render_const_expr(
                                global.init_expr.get_operators_reader(),
                            )?,
                        });
                    }
                }
                Payload::ElementSection(section) => {
                    for element in section {
                        let element = element?;
                        let kind = match element.kind {
                            ElementKind::Passive => "passive".to_owned(),
                            ElementKind::Declared => "declared".to_owned(),
                            ElementKind::Active {
                                table_index,
                                offset_expr,
                            } => format!(
                                "active table={} offset={}",
                                table_index.unwrap_or(0),
                                render_const_expr(offset_expr.get_operators_reader())?
                            ),
                        };
                        let items = match element.items {
                            ElementItems::Functions(functions) => functions
                                .into_iter()
                                .map(|index| {
                                    index
                                        .map(|index| function_symbol(index, &program.names))
                                        .map_err(Into::into)
                                })
                                .collect::<Result<Vec<_>, WasmLambdaError>>()?,
                            ElementItems::Expressions(reference_type, expressions) => expressions
                                .into_iter()
                                .map(|expression| {
                                    expression
                                        .map_err(Into::into)
                                        .and_then(|expression| {
                                            render_const_expr(expression.get_operators_reader())
                                        })
                                        .map(|expression| format!("{reference_type} {expression}"))
                                })
                                .collect::<Result<Vec<_>, WasmLambdaError>>()?,
                        };
                        program.elements.push(ElementDecl { kind, items });
                    }
                }
                Payload::DataSection(section) => {
                    for data in section {
                        let data = data?;
                        let kind = match data.kind {
                            DataKind::Passive => "passive".to_owned(),
                            DataKind::Active {
                                memory_index,
                                offset_expr,
                            } => format!(
                                "active memory={memory_index} offset={}",
                                render_const_expr(offset_expr.get_operators_reader())?
                            ),
                        };
                        program.data.push(DataDecl {
                            kind,
                            bytes: data.data.to_vec(),
                        });
                    }
                }
                Payload::ExportSection(section) => {
                    for export in section {
                        let export = export?;
                        program.exports.push(ExportDecl {
                            name: export.name.to_owned(),
                            kind: export.kind,
                            index: export.index,
                        });
                    }
                }
                Payload::StartSection { func, .. } => program.start = Some(func),
                Payload::CodeSectionEntry(body) => {
                    let index = program.imported_functions as u32 + code_index;
                    let type_index =
                        *program.function_types.get(index as usize).ok_or_else(|| {
                            WasmLambdaError::new(format!("function {index} has no type"))
                        })?;
                    let function = parse_function(index, type_index, body)?;
                    function.collect_primitives(&mut program.primitives);
                    program.functions.push(function);
                    code_index += 1;
                }
                _ => {}
            }
        }

        Ok(program)
    }

    fn write(&self, output: &mut dyn Write, format: WasmBodyFormat) -> Result<(), WasmLambdaError> {
        match format {
            WasmBodyFormat::Lambda => {
                writeln!(output, "wasm-lambda 0")?;
                writeln!(
                    output,
                    ";; Wasm control is CPS lambda calculus; wasm.* leaves are exact runtime primitives."
                )?;
            }
            WasmBodyFormat::Ski => {
                writeln!(output, "wasm-ski 0")?;
                writeln!(
                    output,
                    ";; Call-by-value S/K/I combinators; wasm.* leaves are exact runtime primitives."
                )?;
            }
        }
        if let Some(name) = &self.module_name {
            writeln!(output, "module \"{}\"", escape_string(name))?;
        }
        writeln!(output)?;

        for (index, ty) in self.types.iter().enumerate() {
            writeln!(output, "type $t{index} = {ty}")?;
        }
        if !self.types.is_empty() {
            writeln!(output)?;
        }

        for primitive in &self.primitives {
            writeln!(output, "primitive {primitive}")?;
        }
        writeln!(output)?;

        for import in &self.imports {
            if let (Some(index), Some(type_index)) = (import.function_index, import.type_index) {
                writeln!(
                    output,
                    "extern {} : $t{} from \"{}\" \"{}\"",
                    function_symbol(index, &self.names),
                    type_index,
                    escape_string(&import.module),
                    escape_string(&import.name)
                )?;
            } else {
                writeln!(
                    output,
                    "import {} from \"{}\" \"{}\"",
                    import.kind,
                    escape_string(&import.module),
                    escape_string(&import.name)
                )?;
            }
        }
        if !self.imports.is_empty() {
            writeln!(output)?;
        }

        for (index, table) in self.tables.iter().enumerate() {
            writeln!(output, "table $table{index} = {table}")?;
        }
        for (index, memory) in self.memories.iter().enumerate() {
            writeln!(output, "memory $memory{index} = {memory}")?;
        }
        for (index, global) in self.globals.iter().enumerate() {
            writeln!(
                output,
                "global $global{index} : {:?} = {}",
                global.ty, global.initializer
            )?;
        }
        for (index, element) in self.elements.iter().enumerate() {
            writeln!(
                output,
                "elem $elem{index} {} = [{}]",
                element.kind,
                element.items.join(" ")
            )?;
        }
        for (index, data) in self.data.iter().enumerate() {
            write!(output, "data $data{index} {} = 0x", data.kind)?;
            write_hex(output, &data.bytes)?;
            writeln!(output)?;
        }
        if !self.tables.is_empty()
            || !self.memories.is_empty()
            || !self.globals.is_empty()
            || !self.elements.is_empty()
            || !self.data.is_empty()
        {
            writeln!(output)?;
        }

        let mut renderer = Renderer::new(
            output,
            &self.names,
            &self.types,
            &self.function_types,
            &self.global_types,
            format,
        );
        for function in &self.functions {
            renderer.write_function(function).map_err(|error| {
                WasmLambdaError::new(format!(
                    "while optimising {}: {error}",
                    function_symbol(function.index, &self.names)
                ))
            })?;
        }

        if let Some(start) = self.start {
            writeln!(
                renderer.output,
                "start = {}",
                function_symbol(start, &self.names)
            )?;
        }
        for export in &self.exports {
            let value = if export.kind == ExternalKind::Func {
                function_symbol(export.index, &self.names)
            } else {
                format!("{:?}[{}]", export.kind, export.index)
            };
            writeln!(
                renderer.output,
                "export \"{}\" = {value}",
                escape_string(&export.name)
            )?;
        }

        Ok(())
    }
}

impl Function {
    fn collect_primitives(&self, output: &mut BTreeSet<String>) {
        fn visit(instructions: &[Instr], output: &mut BTreeSet<String>) {
            for instruction in instructions {
                match instruction {
                    Instr::Plain(primitive) => {
                        match primitive.name.as_str() {
                            "wasm.drop" | "wasm.nop" => {}
                            "wasm.select" | "wasm.typed_select" => {
                                output.insert("wasm.i32_to_church_bool".to_owned());
                            }
                            "wasm.local_get" | "wasm.local_set" | "wasm.local_tee" => {}
                            _ => {
                                output.insert(primitive.name.clone());
                            }
                        }
                        if is_world_effect(&primitive.name)
                            && primitive.arity.is_some_and(|(_, outputs)| outputs == 1)
                        {
                            output.insert("wasm.effect_value".to_owned());
                            output.insert("wasm.effect_world".to_owned());
                        }
                    }
                    Instr::Block { body, .. } | Instr::Loop { body, .. } => visit(body, output),
                    Instr::If {
                        if_true, if_false, ..
                    } => {
                        output.insert("wasm.i32_to_church_bool".to_owned());
                        output.insert("wasm.unit".to_owned());
                        visit(if_true, output);
                        visit(if_false, output);
                    }
                    Instr::BrIf(_) => {
                        output.insert("wasm.i32_to_church_bool".to_owned());
                        output.insert("wasm.unit".to_owned());
                    }
                    Instr::BrTable { .. } => {
                        output.insert("wasm.i32_const".to_owned());
                        output.insert("wasm.i32_eq".to_owned());
                        output.insert("wasm.i32_to_church_bool".to_owned());
                        output.insert("wasm.unit".to_owned());
                    }
                    Instr::CallIndirect { .. } | Instr::ReturnCallIndirect { .. } => {
                        output.insert("wasm.table_get_funcref".to_owned());
                    }
                    Instr::Unreachable => {
                        output.insert("wasm.trap".to_owned());
                    }
                    _ => {}
                }
            }
        }
        visit(&self.body, output);
        for (_, ty) in &self.locals {
            if let Some(primitive) = zero_primitive_name(*ty) {
                output.insert(primitive.to_owned());
            }
        }
    }
}

fn collect_names(bytes: &[u8]) -> Result<(Option<String>, BTreeMap<u32, String>), WasmLambdaError> {
    let mut module_name = None;
    let mut names = BTreeMap::new();
    let mut export_names = BTreeMap::new();

    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::CustomSection(section) => {
                if let KnownCustom::Name(reader) = section.as_known() {
                    for subsection in reader {
                        match subsection? {
                            Name::Module { name, .. } => module_name = Some(name.to_owned()),
                            Name::Function(map) => {
                                for naming in map {
                                    let naming = naming?;
                                    names.insert(naming.index, naming.name.to_owned());
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    let export = export?;
                    if export.kind == ExternalKind::Func {
                        export_names
                            .entry(export.index)
                            .or_insert_with(|| export.name.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    for (index, name) in export_names {
        names.entry(index).or_insert(name);
    }
    Ok((module_name, names))
}

fn parse_function(
    index: u32,
    type_index: u32,
    body: FunctionBody<'_>,
) -> Result<Function, WasmLambdaError> {
    let locals = body
        .get_locals_reader()?
        .into_iter()
        .map(|local| local.map(|(count, ty)| (count, ty)).map_err(Into::into))
        .collect::<Result<Vec<_>, WasmLambdaError>>()?;
    let mut reader = body.get_operators_reader()?;
    let (instructions, end) = parse_sequence(&mut reader, false)?;
    if end != SequenceEnd::End || !reader.eof() {
        return Err(WasmLambdaError::new(format!(
            "function {index} did not end at its final end opcode"
        )));
    }
    Ok(Function {
        index,
        type_index,
        locals,
        body: instructions,
    })
}

fn parse_sequence(
    reader: &mut OperatorsReader<'_>,
    allow_else: bool,
) -> Result<(Vec<Instr>, SequenceEnd), WasmLambdaError> {
    let mut instructions = Vec::new();
    loop {
        let operator = reader.read()?;
        let instruction = match operator {
            Operator::End => return Ok((instructions, SequenceEnd::End)),
            Operator::Else if allow_else => return Ok((instructions, SequenceEnd::Else)),
            Operator::Else => return Err(WasmLambdaError::new("else outside an if")),
            Operator::Block { blockty } => {
                let (body, end) = parse_sequence(reader, false)?;
                if end != SequenceEnd::End {
                    return Err(WasmLambdaError::new("block terminated by else"));
                }
                Instr::Block {
                    block_type: blockty,
                    body,
                }
            }
            Operator::Loop { blockty } => {
                let (body, end) = parse_sequence(reader, false)?;
                if end != SequenceEnd::End {
                    return Err(WasmLambdaError::new("loop terminated by else"));
                }
                Instr::Loop {
                    block_type: blockty,
                    body,
                }
            }
            Operator::If { blockty } => {
                let (if_true, end) = parse_sequence(reader, true)?;
                let if_false = if end == SequenceEnd::Else {
                    let (if_false, end) = parse_sequence(reader, false)?;
                    if end != SequenceEnd::End {
                        return Err(WasmLambdaError::new("if else arm did not end"));
                    }
                    if_false
                } else {
                    Vec::new()
                };
                Instr::If {
                    block_type: blockty,
                    if_true,
                    if_false,
                }
            }
            Operator::Br { relative_depth } => Instr::Br(relative_depth),
            Operator::BrIf { relative_depth } => Instr::BrIf(relative_depth),
            Operator::BrTable { targets } => Instr::BrTable {
                targets: targets
                    .targets()
                    .collect::<Result<Vec<_>, wasmparser::BinaryReaderError>>()?,
                default: targets.default(),
            },
            Operator::Return => Instr::Return,
            Operator::Call { function_index } => Instr::Call(function_index),
            Operator::CallIndirect {
                type_index,
                table_index,
            } => Instr::CallIndirect {
                type_index,
                table_index,
            },
            Operator::ReturnCall { function_index } => Instr::ReturnCall(function_index),
            Operator::ReturnCallIndirect {
                type_index,
                table_index,
            } => Instr::ReturnCallIndirect {
                type_index,
                table_index,
            },
            Operator::Unreachable => Instr::Unreachable,
            other => Instr::Plain(primitive_call(&other)),
        };
        instructions.push(instruction);
    }
}

fn render_const_expr(mut reader: OperatorsReader<'_>) -> Result<String, WasmLambdaError> {
    let mut operations = Vec::new();
    loop {
        let operator = reader.read()?;
        if matches!(operator, Operator::End) {
            break;
        }
        let primitive = primitive_call(&operator);
        let arguments = if primitive.arguments.is_empty() {
            String::new()
        } else {
            format!(" {}", primitive.arguments.join(" "))
        };
        operations.push(format!("({}{arguments})", primitive.name));
    }
    Ok(format!("[{}]", operations.join(" ")))
}

fn primitive_call(operator: &Operator<'_>) -> PrimitiveCall {
    let name = operator_visit_name(operator)
        .strip_prefix("visit_")
        .unwrap_or("unknown");
    let arguments = match operator {
        Operator::LocalGet { local_index }
        | Operator::LocalSet { local_index }
        | Operator::LocalTee { local_index } => vec![local_index.to_string()],
        Operator::GlobalGet { global_index } | Operator::GlobalSet { global_index } => {
            vec![global_index.to_string()]
        }
        Operator::I32Const { value } => vec![value.to_string()],
        Operator::I64Const { value } => vec![value.to_string()],
        Operator::F32Const { value } => vec![format!("0x{:08x}", value.bits())],
        Operator::F64Const { value } => vec![format!("0x{:016x}", value.bits())],
        Operator::I32Load { memarg }
        | Operator::I64Load { memarg }
        | Operator::F32Load { memarg }
        | Operator::F64Load { memarg }
        | Operator::I32Load8S { memarg }
        | Operator::I32Load8U { memarg }
        | Operator::I32Load16S { memarg }
        | Operator::I32Load16U { memarg }
        | Operator::I64Load8S { memarg }
        | Operator::I64Load8U { memarg }
        | Operator::I64Load16S { memarg }
        | Operator::I64Load16U { memarg }
        | Operator::I64Load32S { memarg }
        | Operator::I64Load32U { memarg }
        | Operator::I32Store { memarg }
        | Operator::I64Store { memarg }
        | Operator::F32Store { memarg }
        | Operator::F64Store { memarg }
        | Operator::I32Store8 { memarg }
        | Operator::I32Store16 { memarg }
        | Operator::I64Store8 { memarg }
        | Operator::I64Store16 { memarg }
        | Operator::I64Store32 { memarg } => memarg_arguments(*memarg),
        Operator::MemorySize { mem } | Operator::MemoryGrow { mem } => {
            vec![format!("$memory{mem}")]
        }
        Operator::MemoryInit { data_index, mem } => {
            vec![format!("$data{data_index}"), format!("$memory{mem}")]
        }
        Operator::DataDrop { data_index } => vec![format!("$data{data_index}")],
        Operator::MemoryCopy { dst_mem, src_mem } => {
            vec![format!("$memory{dst_mem}"), format!("$memory{src_mem}")]
        }
        Operator::MemoryFill { mem } => vec![format!("$memory{mem}")],
        Operator::TableInit { elem_index, table } => {
            vec![format!("$elem{elem_index}"), format!("$table{table}")]
        }
        Operator::ElemDrop { elem_index } => vec![format!("$elem{elem_index}")],
        Operator::TableCopy {
            dst_table,
            src_table,
        } => vec![format!("$table{dst_table}"), format!("$table{src_table}")],
        Operator::TableFill { table }
        | Operator::TableGet { table }
        | Operator::TableSet { table }
        | Operator::TableGrow { table }
        | Operator::TableSize { table } => vec![format!("$table{table}")],
        Operator::RefFunc { function_index } => vec![format!("@f{function_index}")],
        other => {
            let debug = format!("{other:?}");
            debug
                .contains('{')
                .then(|| format!("\"{}\"", escape_string(&debug)))
                .into_iter()
                .collect()
        }
    };
    PrimitiveCall {
        name: format!("wasm.{name}"),
        arguments,
        arity: operator_arity(operator),
    }
}

fn memarg_arguments(memarg: MemArg) -> Vec<String> {
    vec![
        format!("$memory{}", memarg.memory),
        format!("offset={}", memarg.offset),
        format!("align={}", memarg.align),
    ]
}

macro_rules! define_operator_visit_name {
    ($(@$proposal:ident $op:ident $({ $($field:ident : $ty:ty),* $(,)? })? => $visit:ident ($($ann:tt)*))*) => {
        fn operator_visit_name(operator: &Operator<'_>) -> &'static str {
            #[allow(unreachable_patterns)]
            match operator {
                $(Operator::$op $({ $($field: _),* })? => stringify!($visit),)*
                _ => "visit_unknown",
            }
        }
    };
}

wasmparser::for_each_operator!(define_operator_visit_name);

macro_rules! arity_value {
    (arity $inputs:literal -> $outputs:literal) => {
        Some(($inputs as usize, $outputs as usize))
    };
    ($($other:tt)*) => {
        None
    };
}

macro_rules! define_operator_arity {
    ($(@$proposal:ident $op:ident $({ $($field:ident : $ty:ty),* $(,)? })? => $visit:ident ($($ann:tt)*))*) => {
        fn operator_arity(operator: &Operator<'_>) -> Option<(usize, usize)> {
            #[allow(unreachable_patterns)]
            match operator {
                $(Operator::$op $({ $($field: _),* })? => arity_value!($($ann)*),)*
                _ => None,
            }
        }
    };
}

wasmparser::for_each_operator!(define_operator_arity);

#[derive(Clone, Debug)]
struct Value {
    name: String,
    ty: ValType,
}

#[derive(Clone, Debug)]
struct State {
    stack: Vec<Value>,
    locals: Vec<Value>,
    world: String,
}

#[derive(Clone, Debug)]
enum Target {
    Continuation {
        name: String,
        types: Vec<ValType>,
        live_results: Vec<usize>,
        live_locals: Vec<usize>,
    },
    Return {
        types: Vec<ValType>,
    },
}

/// Per-function applied-lambda IR. The textual form remains attached so the
/// frontend can stream functions, while the tree supplies scope-correct free
/// variables to optimisation passes and is the future input to SKI abstraction.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LambdaTerm {
    Atom(String),
    Group(Vec<LambdaTerm>),
    Lambda {
        parameter: String,
        body: Box<LambdaTerm>,
    },
    Let {
        recursive: bool,
        name: String,
        value: Box<LambdaTerm>,
        body: Box<LambdaTerm>,
    },
}

impl LambdaTerm {
    fn free_variables(&self) -> BTreeSet<String> {
        match self {
            Self::Atom(atom) => atom
                .starts_with('%')
                .then(|| BTreeSet::from([atom.clone()]))
                .unwrap_or_default(),
            Self::Group(terms) => {
                let mut variables = BTreeSet::new();
                for term in terms {
                    variables.extend(term.free_variables());
                }
                variables
            }
            Self::Lambda { parameter, body } => {
                let mut variables = body.free_variables();
                variables.remove(parameter);
                variables
            }
            Self::Let {
                recursive,
                name,
                value,
                body,
            } => {
                let mut variables = value.free_variables();
                if *recursive {
                    variables.remove(name);
                }
                let mut body_variables = body.free_variables();
                body_variables.remove(name);
                variables.extend(body_variables);
                variables
            }
        }
    }
}

#[derive(Debug)]
struct LambdaFragment {
    text: Vec<u8>,
    term: LambdaTerm,
}

impl LambdaFragment {
    fn parse(text: Vec<u8>) -> Result<Self, WasmLambdaError> {
        let term = LambdaParser::new(&text).parse().map_err(|error| {
            WasmLambdaError::new(format!("{error}; lambda fragment is {} bytes", text.len()))
        })?;
        Ok(Self { text, term })
    }

    fn optimise(self) -> Result<Self, WasmLambdaError> {
        let term = optimise_lambda_term(self.term);
        let mut text = Vec::new();
        write_lambda_term(&term, &mut text, 0)?;
        text.push(b'\n');
        Ok(Self { text, term })
    }

    fn free_variables(&self) -> BTreeSet<String> {
        self.term.free_variables()
    }
}

struct LambdaParser<'a> {
    input: &'a [u8],
    offset: usize,
}

impl<'a> LambdaParser<'a> {
    fn new(input: &'a [u8]) -> Self {
        Self { input, offset: 0 }
    }

    fn parse(mut self) -> Result<LambdaTerm, WasmLambdaError> {
        let term = self.parse_term()?;
        self.skip_whitespace();
        if self.offset != self.input.len() {
            return Err(WasmLambdaError::new(format!(
                "unexpected lambda IR input at byte {}",
                self.offset
            )));
        }
        Ok(term)
    }

    fn parse_term(&mut self) -> Result<LambdaTerm, WasmLambdaError> {
        self.skip_whitespace();
        if self.consume_keyword(b"letrec") {
            return self.parse_let(true);
        }
        if self.consume_keyword(b"let") {
            return self.parse_let(false);
        }
        match self.peek() {
            Some(b'\\') => self.parse_lambda(),
            Some(b'(') => self.parse_group(),
            Some(_) => self.parse_atom().map(LambdaTerm::Atom),
            None => Err(WasmLambdaError::new("unexpected end of lambda IR")),
        }
    }

    fn parse_let(&mut self, recursive: bool) -> Result<LambdaTerm, WasmLambdaError> {
        self.skip_whitespace();
        let name = self.parse_atom()?;
        self.skip_whitespace();
        self.expect(b'=')?;
        let value = self.parse_term()?;
        self.skip_whitespace();
        if !self.consume_keyword(b"in") {
            return Err(WasmLambdaError::new(format!(
                "expected `in` in lambda IR at byte {}",
                self.offset
            )));
        }
        let body = self.parse_term()?;
        Ok(LambdaTerm::Let {
            recursive,
            name,
            value: Box::new(value),
            body: Box::new(body),
        })
    }

    fn parse_lambda(&mut self) -> Result<LambdaTerm, WasmLambdaError> {
        self.expect(b'\\')?;
        let start = self.offset;
        while self.peek().is_some_and(|byte| {
            byte != b'.'
                || !self
                    .input
                    .get(self.offset + 1)
                    .is_none_or(|next| next.is_ascii_whitespace() || matches!(next, b'\\' | b'('))
        }) {
            self.offset += 1;
        }
        let parameter = String::from_utf8_lossy(&self.input[start..self.offset]).into_owned();
        self.expect(b'.')?;
        let body = self.parse_term()?;
        Ok(LambdaTerm::Lambda {
            parameter,
            body: Box::new(body),
        })
    }

    fn parse_group(&mut self) -> Result<LambdaTerm, WasmLambdaError> {
        self.expect(b'(')?;
        let mut terms = Vec::new();
        loop {
            self.skip_whitespace();
            if self.peek() == Some(b')') {
                self.offset += 1;
                break;
            }
            terms.push(self.parse_term()?);
        }
        if terms.is_empty() {
            return Err(WasmLambdaError::new("empty application group in lambda IR"));
        }
        Ok(LambdaTerm::Group(terms))
    }

    fn parse_atom(&mut self) -> Result<String, WasmLambdaError> {
        self.skip_whitespace();
        let start = self.offset;
        if self.peek() == Some(b'\"') {
            self.offset += 1;
            let mut escaped = false;
            while let Some(byte) = self.peek() {
                self.offset += 1;
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'\"' {
                    break;
                }
            }
        } else {
            while self
                .peek()
                .is_some_and(|byte| !byte.is_ascii_whitespace() && !matches!(byte, b'(' | b')'))
            {
                self.offset += 1;
            }
        }
        if start == self.offset {
            return Err(WasmLambdaError::new(format!(
                "expected lambda IR atom at byte {}",
                self.offset
            )));
        }
        Ok(String::from_utf8_lossy(&self.input[start..self.offset]).into_owned())
    }

    fn consume_keyword(&mut self, keyword: &[u8]) -> bool {
        if !self.input[self.offset..].starts_with(keyword) {
            return false;
        }
        let end = self.offset + keyword.len();
        if self
            .input
            .get(end)
            .is_some_and(|byte| !byte.is_ascii_whitespace())
        {
            return false;
        }
        self.offset = end;
        true
    }

    fn expect(&mut self, expected: u8) -> Result<(), WasmLambdaError> {
        self.skip_whitespace();
        if self.peek() != Some(expected) {
            return Err(WasmLambdaError::new(format!(
                "expected `{}` in lambda IR at byte {}",
                expected as char, self.offset
            )));
        }
        self.offset += 1;
        Ok(())
    }

    fn skip_whitespace(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.offset += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.get(self.offset).copied()
    }
}

fn write_lambda_term(
    term: &LambdaTerm,
    output: &mut dyn Write,
    indent: usize,
) -> Result<(), WasmLambdaError> {
    match term {
        LambdaTerm::Atom(atom) => output.write_all(atom.as_bytes())?,
        LambdaTerm::Group(terms) => {
            output.write_all(b"(")?;
            for (index, term) in terms.iter().enumerate() {
                if index != 0 {
                    output.write_all(b" ")?;
                }
                write_lambda_term(term, output, indent + 1)?;
            }
            output.write_all(b")")?;
        }
        LambdaTerm::Lambda { parameter, body } => {
            write!(output, "\\{parameter}. ")?;
            write_lambda_term(body, output, indent + 1)?;
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            if *recursive {
                write!(output, "letrec {name} = ")?;
            } else {
                write!(output, "let {name} = ")?;
            }
            write_lambda_term(value, output, indent + 1)?;
            output.write_all(b" in\n")?;
            write_indent(output, indent)?;
            write_lambda_term(body, output, indent)?;
        }
    }
    Ok(())
}

fn optimise_lambda_term(mut term: LambdaTerm) -> LambdaTerm {
    for _ in 0..2 {
        let common = BTreeMap::new();
        let next = simplify_lambda_term(cse_lambda_term(term.clone(), &common));
        if next == term {
            return next;
        }
        term = next;
    }
    term
}

fn simplify_lambda_term(term: LambdaTerm) -> LambdaTerm {
    let occurrences = lambda_variable_occurrences(&term);
    simplify_lambda_term_with_occurrences(term, &occurrences)
}

fn simplify_lambda_term_with_occurrences(
    term: LambdaTerm,
    occurrences: &BTreeMap<String, usize>,
) -> LambdaTerm {
    match term {
        LambdaTerm::Atom(_) => term,
        LambdaTerm::Group(terms) => {
            let mut terms = terms
                .into_iter()
                .map(|term| simplify_lambda_term_with_occurrences(term, occurrences))
                .collect::<Vec<_>>();
            while matches!(terms.first(), Some(LambdaTerm::Group(_))) {
                let LambdaTerm::Group(first) = terms.remove(0) else {
                    unreachable!()
                };
                terms.splice(0..0, first);
            }
            if let Some(folded) = fold_primitive_application(&terms) {
                return simplify_lambda_term(folded);
            }
            if let Some(LambdaTerm::Lambda { parameter, body }) = terms.first().cloned() {
                if let Some(argument) = terms.get(1).cloned() {
                    // The lambda body has already been simplified, so its
                    // parameter may have been duplicated by an inner inline.
                    // Count this binder locally instead of consulting the
                    // pre-pass occurrence map.
                    let uses = variable_uses(&body, &parameter);
                    if is_lambda_value(&argument)
                        || (uses <= 1 && is_nontrapping_pure_term(&argument))
                    {
                        let mut reduced = if uses <= 1 {
                            substitute_one_lambda_term(*body, &parameter, &argument).0
                        } else {
                            substitute_lambda_term(*body, &parameter, &argument)
                        };
                        if terms.len() > 2 {
                            let mut application = vec![reduced];
                            application.extend(terms.into_iter().skip(2));
                            reduced = LambdaTerm::Group(application);
                        }
                        return simplify_lambda_term(reduced);
                    }
                }
            }
            LambdaTerm::Group(terms)
        }
        LambdaTerm::Lambda { parameter, body } => {
            let body = simplify_lambda_term_with_occurrences(*body, occurrences);
            if let LambdaTerm::Group(terms) = &body {
                if let Some(LambdaTerm::Atom(argument)) = terms.last() {
                    if argument == &parameter {
                        let function = if terms.len() == 2 {
                            terms[0].clone()
                        } else {
                            LambdaTerm::Group(terms[..terms.len() - 1].to_vec())
                        };
                        if is_lambda_value(&function)
                            && !function.free_variables().contains(&parameter)
                        {
                            return function;
                        }
                    }
                }
            }
            LambdaTerm::Lambda {
                parameter,
                body: Box::new(body),
            }
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            let value = simplify_lambda_term_with_occurrences(*value, occurrences);
            if recursive {
                let body = simplify_lambda_term_with_occurrences(*body, occurrences);
                if !value.free_variables().contains(&name) {
                    return simplify_lambda_term(LambdaTerm::Let {
                        recursive: false,
                        name,
                        value: Box::new(value),
                        body: Box::new(body),
                    });
                }
                return hoist_loop_invariants(LambdaTerm::Let {
                    recursive,
                    name,
                    value: Box::new(value),
                    body: Box::new(body),
                });
            }

            // Decide the binding before simplifying its body. Inner inlining
            // can duplicate references to this outer name; doing outer
            // substitutions first keeps the pre-pass occurrence count exact.
            let uses = occurrences.get(&name).copied().unwrap_or(0);
            if uses == 0 && (is_lambda_value(&value) || is_nontrapping_pure_term(&value)) {
                return simplify_lambda_term_with_occurrences(*body, occurrences);
            }
            if matches!(&value, LambdaTerm::Atom(atom) if atom.starts_with('%')) {
                let substituted = if uses == 1 {
                    substitute_one_lambda_term(*body, &name, &value).0
                } else {
                    substitute_lambda_term(*body, &name, &value)
                };
                return simplify_lambda_term(substituted);
            }
            if uses == 1 && (is_lambda_value(&value) || is_nontrapping_pure_term(&value)) {
                return simplify_lambda_term(substitute_one_lambda_term(*body, &name, &value).0);
            }
            if uses <= 3 && !is_lambda_value(&value) && is_nontrapping_pure_term(&value) {
                let value_cost = estimate_ski_nodes(&value);
                let inline_extra = uses.saturating_mul(value_cost.saturating_sub(1));
                let abstraction_extra = value_cost + uses.saturating_mul(4) + 4;
                if inline_extra < abstraction_extra {
                    return simplify_lambda_term(substitute_lambda_term(*body, &name, &value));
                }
            }
            let body = simplify_lambda_term_with_occurrences(*body, occurrences);
            LambdaTerm::Let {
                recursive: false,
                name,
                value: Box::new(value),
                body: Box::new(body),
            }
        }
    }
}

fn cse_lambda_term(term: LambdaTerm, common: &BTreeMap<String, String>) -> LambdaTerm {
    match term {
        LambdaTerm::Atom(_) => term,
        LambdaTerm::Group(terms) => LambdaTerm::Group(
            terms
                .into_iter()
                .map(|term| cse_lambda_term(term, common))
                .collect(),
        ),
        LambdaTerm::Lambda { parameter, body } => LambdaTerm::Lambda {
            parameter,
            body: Box::new(cse_lambda_term(*body, common)),
        },
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            let value = cse_lambda_term(*value, common);
            if recursive {
                return LambdaTerm::Let {
                    recursive,
                    name,
                    value: Box::new(value),
                    body: Box::new(cse_lambda_term(*body, common)),
                };
            }
            if is_cse_candidate(&value) {
                let key = lambda_term_key(&value);
                if let Some(existing) = common.get(&key).cloned() {
                    return cse_lambda_term(
                        substitute_lambda_term(*body, &name, &LambdaTerm::Atom(existing)),
                        common,
                    );
                }
                let mut body_common = common.clone();
                body_common.insert(key, name.clone());
                return LambdaTerm::Let {
                    recursive: false,
                    name,
                    value: Box::new(value),
                    body: Box::new(cse_lambda_term(*body, &body_common)),
                };
            }
            LambdaTerm::Let {
                recursive: false,
                name,
                value: Box::new(value),
                body: Box::new(cse_lambda_term(*body, common)),
            }
        }
    }
}

fn substitute_lambda_term(
    term: LambdaTerm,
    variable: &str,
    replacement: &LambdaTerm,
) -> LambdaTerm {
    match term {
        LambdaTerm::Atom(atom) if atom == variable => replacement.clone(),
        LambdaTerm::Atom(_) => term,
        LambdaTerm::Group(terms) => LambdaTerm::Group(
            terms
                .into_iter()
                .map(|term| substitute_lambda_term(term, variable, replacement))
                .collect(),
        ),
        LambdaTerm::Lambda { parameter, body } if parameter == variable => {
            LambdaTerm::Lambda { parameter, body }
        }
        LambdaTerm::Lambda { parameter, body } => LambdaTerm::Lambda {
            parameter,
            body: Box::new(substitute_lambda_term(*body, variable, replacement)),
        },
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } if name == variable => LambdaTerm::Let {
            recursive,
            name,
            value: if recursive {
                value
            } else {
                Box::new(substitute_lambda_term(*value, variable, replacement))
            },
            body,
        },
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => LambdaTerm::Let {
            recursive,
            name,
            value: Box::new(substitute_lambda_term(*value, variable, replacement)),
            body: Box::new(substitute_lambda_term(*body, variable, replacement)),
        },
    }
}

/// Substitute the first unshadowed occurrence and then stop walking.  The
/// simplifier uses this when liveness has proved that there is at most one
/// occurrence, avoiding a full traversal of every remaining let body.
fn substitute_one_lambda_term(
    term: LambdaTerm,
    variable: &str,
    replacement: &LambdaTerm,
) -> (LambdaTerm, bool) {
    match term {
        LambdaTerm::Atom(atom) if atom == variable => (replacement.clone(), true),
        LambdaTerm::Atom(_) => (term, false),
        LambdaTerm::Group(terms) => {
            let mut output = Vec::with_capacity(terms.len());
            let mut replaced = false;
            for term in terms {
                if replaced {
                    output.push(term);
                } else {
                    let (term, did_replace) =
                        substitute_one_lambda_term(term, variable, replacement);
                    output.push(term);
                    replaced = did_replace;
                }
            }
            (LambdaTerm::Group(output), replaced)
        }
        LambdaTerm::Lambda { parameter, body } if parameter == variable => {
            (LambdaTerm::Lambda { parameter, body }, false)
        }
        LambdaTerm::Lambda { parameter, body } => {
            let (body, replaced) = substitute_one_lambda_term(*body, variable, replacement);
            (
                LambdaTerm::Lambda {
                    parameter,
                    body: Box::new(body),
                },
                replaced,
            )
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } if name == variable => {
            if recursive {
                (
                    LambdaTerm::Let {
                        recursive,
                        name,
                        value,
                        body,
                    },
                    false,
                )
            } else {
                let (value, replaced) = substitute_one_lambda_term(*value, variable, replacement);
                (
                    LambdaTerm::Let {
                        recursive,
                        name,
                        value: Box::new(value),
                        body,
                    },
                    replaced,
                )
            }
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            let (value, replaced) = substitute_one_lambda_term(*value, variable, replacement);
            if replaced {
                return (
                    LambdaTerm::Let {
                        recursive,
                        name,
                        value: Box::new(value),
                        body,
                    },
                    true,
                );
            }
            let (body, replaced) = substitute_one_lambda_term(*body, variable, replacement);
            (
                LambdaTerm::Let {
                    recursive,
                    name,
                    value: Box::new(value),
                    body: Box::new(body),
                },
                replaced,
            )
        }
    }
}

fn variable_uses(term: &LambdaTerm, variable: &str) -> usize {
    match term {
        LambdaTerm::Atom(atom) => usize::from(atom == variable),
        LambdaTerm::Group(terms) => terms.iter().map(|term| variable_uses(term, variable)).sum(),
        LambdaTerm::Lambda { parameter, body } => {
            usize::from(parameter != variable) * variable_uses(body, variable)
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            let value_uses = if *recursive && name == variable {
                0
            } else {
                variable_uses(value, variable)
            };
            value_uses
                + if name == variable {
                    0
                } else {
                    variable_uses(body, variable)
                }
        }
    }
}

fn lambda_variable_occurrences(term: &LambdaTerm) -> BTreeMap<String, usize> {
    fn visit(term: &LambdaTerm, occurrences: &mut BTreeMap<String, usize>) {
        match term {
            LambdaTerm::Atom(atom) if atom.starts_with('%') => {
                *occurrences.entry(atom.clone()).or_insert(0) += 1;
            }
            LambdaTerm::Atom(_) => {}
            LambdaTerm::Group(terms) => {
                for term in terms {
                    visit(term, occurrences);
                }
            }
            LambdaTerm::Lambda { body, .. } => visit(body, occurrences),
            LambdaTerm::Let { value, body, .. } => {
                visit(value, occurrences);
                visit(body, occurrences);
            }
        }
    }

    let mut occurrences = BTreeMap::new();
    visit(term, &mut occurrences);
    occurrences
}

fn is_lambda_value(term: &LambdaTerm) -> bool {
    match term {
        LambdaTerm::Atom(_) | LambdaTerm::Lambda { .. } => true,
        LambdaTerm::Group(terms) if terms.len() == 1 => is_lambda_value(&terms[0]),
        LambdaTerm::Group(terms) => matches!(
            terms.first(),
            Some(LambdaTerm::Atom(name)) if name.ends_with("_const") || name == "wasm.ref_null"
        ),
        LambdaTerm::Let { .. } => false,
    }
}

fn is_nontrapping_pure_term(term: &LambdaTerm) -> bool {
    match term {
        LambdaTerm::Atom(_) | LambdaTerm::Lambda { .. } => true,
        LambdaTerm::Group(terms) => {
            let Some(LambdaTerm::Atom(function)) = terms.first() else {
                return terms.len() == 1 && is_nontrapping_pure_term(&terms[0]);
            };
            terms.len() <= 3
                && is_nontrapping_primitive(function)
                && terms[1..].iter().all(is_nontrapping_pure_term)
        }
        LambdaTerm::Let {
            recursive,
            value,
            body,
            ..
        } => !recursive && is_nontrapping_pure_term(value) && is_nontrapping_pure_term(body),
    }
}

fn is_cse_candidate(term: &LambdaTerm) -> bool {
    matches!(
        term,
        LambdaTerm::Group(terms)
            if terms.len() <= 3
                && matches!(terms.first(), Some(LambdaTerm::Atom(name)) if name.starts_with("wasm."))
                && is_nontrapping_pure_term(term)
    )
}

fn lambda_term_key(term: &LambdaTerm) -> String {
    match term {
        LambdaTerm::Atom(atom) => atom.clone(),
        LambdaTerm::Group(terms) => format!(
            "({})",
            terms
                .iter()
                .map(lambda_term_key)
                .collect::<Vec<_>>()
                .join(" ")
        ),
        LambdaTerm::Lambda { parameter, body } => {
            format!("\\{parameter}.{}", lambda_term_key(body))
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => format!(
            "{} {name}={} in {}",
            if *recursive { "letrec" } else { "let" },
            lambda_term_key(value),
            lambda_term_key(body)
        ),
    }
}

fn estimate_ski_nodes(term: &LambdaTerm) -> usize {
    match term {
        LambdaTerm::Atom(_) => 1,
        LambdaTerm::Group(terms) => {
            terms.iter().map(estimate_ski_nodes).sum::<usize>() + terms.len().saturating_sub(1)
        }
        LambdaTerm::Lambda { parameter, body } => estimate_abstraction_nodes(parameter, body),
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            if *recursive {
                estimate_ski_nodes(value) + estimate_ski_nodes(body) + 12
            } else {
                estimate_abstraction_nodes(name, body) + estimate_ski_nodes(value) + 1
            }
        }
    }
}

fn estimate_abstraction_nodes(parameter: &str, body: &LambdaTerm) -> usize {
    let uses = variable_uses(body, parameter);
    if uses == 0 {
        estimate_ski_nodes(body) + 2
    } else if matches!(body, LambdaTerm::Atom(atom) if atom == parameter) {
        1
    } else {
        estimate_ski_nodes(body) + uses.saturating_mul(4) + 3
    }
}

fn fold_primitive_application(terms: &[LambdaTerm]) -> Option<LambdaTerm> {
    let LambdaTerm::Atom(function) = terms.first()? else {
        return None;
    };

    if function == "wasm.i32_to_church_bool" && terms.len() >= 4 {
        let condition = i32_constant(&terms[1])?;
        let mut selected = if condition != 0 {
            terms[2].clone()
        } else {
            terms[3].clone()
        };
        if terms.len() > 4 {
            let mut application = vec![selected];
            application.extend_from_slice(&terms[4..]);
            selected = LambdaTerm::Group(application);
        }
        return Some(selected);
    }

    if terms.len() == 2 {
        if function == "wasm.i32_eqz" {
            return Some(i32_constant_term(i32::from(i32_constant(&terms[1])? == 0)));
        }
        if function == "wasm.i64_eqz" {
            return Some(i32_constant_term(i32::from(i64_constant(&terms[1])? == 0)));
        }
        if function == "wasm.i32_wrap_i64" {
            return Some(i32_constant_term(i64_constant(&terms[1])? as i32));
        }
        if function == "wasm.i64_extend_i32_s" {
            return Some(i64_constant_term(i32_constant(&terms[1])? as i64));
        }
        if function == "wasm.i64_extend_i32_u" {
            return Some(i64_constant_term(i32_constant(&terms[1])? as u32 as i64));
        }
    }

    if terms.len() != 3 {
        return None;
    }
    if function.starts_with("wasm.i32_") {
        return fold_i32_binary(function, &terms[1], &terms[2]);
    }
    if function.starts_with("wasm.i64_") {
        return fold_i64_binary(function, &terms[1], &terms[2]);
    }
    None
}

fn fold_i32_binary(function: &str, left: &LambdaTerm, right: &LambdaTerm) -> Option<LambdaTerm> {
    let left_constant = i32_constant(left);
    let right_constant = i32_constant(right);

    match (function, right_constant) {
        ("wasm.i32_add" | "wasm.i32_sub" | "wasm.i32_or" | "wasm.i32_xor", Some(0))
        | ("wasm.i32_mul", Some(1))
        | (
            "wasm.i32_shl" | "wasm.i32_shr_s" | "wasm.i32_shr_u" | "wasm.i32_rotl"
            | "wasm.i32_rotr",
            Some(0),
        ) => return Some(left.clone()),
        ("wasm.i32_mul" | "wasm.i32_and", Some(0)) => {
            return Some(i32_constant_term(0));
        }
        ("wasm.i32_and", Some(-1)) => return Some(left.clone()),
        _ => {}
    }
    if lambda_term_key(left) == lambda_term_key(right) {
        match function {
            "wasm.i32_sub" | "wasm.i32_xor" | "wasm.i32_ne" | "wasm.i32_lt_s" | "wasm.i32_lt_u"
            | "wasm.i32_gt_s" | "wasm.i32_gt_u" => {
                return Some(i32_constant_term(0));
            }
            "wasm.i32_eq" | "wasm.i32_le_s" | "wasm.i32_le_u" | "wasm.i32_ge_s"
            | "wasm.i32_ge_u" => return Some(i32_constant_term(1)),
            _ => {}
        }
    }

    let (left, right) = (left_constant?, right_constant?);
    let shift = (right as u32) & 31;
    let value = match function {
        "wasm.i32_add" => left.wrapping_add(right),
        "wasm.i32_sub" => left.wrapping_sub(right),
        "wasm.i32_mul" => left.wrapping_mul(right),
        "wasm.i32_div_s" => left.checked_div(right)?,
        "wasm.i32_div_u" => ((left as u32).checked_div(right as u32)?) as i32,
        "wasm.i32_rem_s" => left.checked_rem(right)?,
        "wasm.i32_rem_u" => ((left as u32).checked_rem(right as u32)?) as i32,
        "wasm.i32_and" => left & right,
        "wasm.i32_or" => left | right,
        "wasm.i32_xor" => left ^ right,
        "wasm.i32_shl" => left.wrapping_shl(shift),
        "wasm.i32_shr_s" => left.wrapping_shr(shift),
        "wasm.i32_shr_u" => ((left as u32).wrapping_shr(shift)) as i32,
        "wasm.i32_rotl" => left.rotate_left(shift),
        "wasm.i32_rotr" => left.rotate_right(shift),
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
        _ => return None,
    };
    Some(i32_constant_term(value))
}

fn fold_i64_binary(function: &str, left: &LambdaTerm, right: &LambdaTerm) -> Option<LambdaTerm> {
    let left_constant = i64_constant(left);
    let right_constant = i64_constant(right);
    match (function, right_constant) {
        ("wasm.i64_add" | "wasm.i64_sub" | "wasm.i64_or" | "wasm.i64_xor", Some(0))
        | ("wasm.i64_mul", Some(1))
        | (
            "wasm.i64_shl" | "wasm.i64_shr_s" | "wasm.i64_shr_u" | "wasm.i64_rotl"
            | "wasm.i64_rotr",
            Some(0),
        ) => return Some(left.clone()),
        ("wasm.i64_mul" | "wasm.i64_and", Some(0)) => {
            return Some(i64_constant_term(0));
        }
        ("wasm.i64_and", Some(-1)) => return Some(left.clone()),
        _ => {}
    }
    if lambda_term_key(left) == lambda_term_key(right) {
        match function {
            "wasm.i64_sub" | "wasm.i64_xor" | "wasm.i64_ne" | "wasm.i64_lt_s" | "wasm.i64_lt_u"
            | "wasm.i64_gt_s" | "wasm.i64_gt_u" => {
                return Some(i32_constant_term(0));
            }
            "wasm.i64_eq" | "wasm.i64_le_s" | "wasm.i64_le_u" | "wasm.i64_ge_s"
            | "wasm.i64_ge_u" => return Some(i32_constant_term(1)),
            _ => {}
        }
    }
    let (left, right) = (left_constant?, right_constant?);
    let shift = (right as u32) & 63;
    let value = match function {
        "wasm.i64_add" => return Some(i64_constant_term(left.wrapping_add(right))),
        "wasm.i64_sub" => return Some(i64_constant_term(left.wrapping_sub(right))),
        "wasm.i64_mul" => return Some(i64_constant_term(left.wrapping_mul(right))),
        "wasm.i64_div_s" => return Some(i64_constant_term(left.checked_div(right)?)),
        "wasm.i64_div_u" => {
            return Some(i64_constant_term(
                ((left as u64).checked_div(right as u64)?) as i64,
            ));
        }
        "wasm.i64_rem_s" => return Some(i64_constant_term(left.checked_rem(right)?)),
        "wasm.i64_rem_u" => {
            return Some(i64_constant_term(
                ((left as u64).checked_rem(right as u64)?) as i64,
            ));
        }
        "wasm.i64_and" => return Some(i64_constant_term(left & right)),
        "wasm.i64_or" => return Some(i64_constant_term(left | right)),
        "wasm.i64_xor" => return Some(i64_constant_term(left ^ right)),
        "wasm.i64_shl" => return Some(i64_constant_term(left.wrapping_shl(shift))),
        "wasm.i64_shr_s" => return Some(i64_constant_term(left.wrapping_shr(shift))),
        "wasm.i64_shr_u" => {
            return Some(i64_constant_term(
                ((left as u64).wrapping_shr(shift)) as i64,
            ));
        }
        "wasm.i64_rotl" => return Some(i64_constant_term(left.rotate_left(shift))),
        "wasm.i64_rotr" => return Some(i64_constant_term(left.rotate_right(shift))),
        "wasm.i64_eq" => i32::from(left == right),
        "wasm.i64_ne" => i32::from(left != right),
        "wasm.i64_lt_s" => i32::from(left < right),
        "wasm.i64_lt_u" => i32::from((left as u64) < right as u64),
        "wasm.i64_gt_s" => i32::from(left > right),
        "wasm.i64_gt_u" => i32::from((left as u64) > right as u64),
        "wasm.i64_le_s" => i32::from(left <= right),
        "wasm.i64_le_u" => i32::from((left as u64) <= right as u64),
        "wasm.i64_ge_s" => i32::from(left >= right),
        "wasm.i64_ge_u" => i32::from((left as u64) >= right as u64),
        _ => return None,
    };
    Some(i32_constant_term(value))
}

fn i32_constant(term: &LambdaTerm) -> Option<i32> {
    let LambdaTerm::Group(terms) = term else {
        return None;
    };
    match terms.as_slice() {
        [LambdaTerm::Atom(function), LambdaTerm::Atom(value)] if function == "wasm.i32_const" => {
            value.parse().ok()
        }
        _ => None,
    }
}

fn i64_constant(term: &LambdaTerm) -> Option<i64> {
    let LambdaTerm::Group(terms) = term else {
        return None;
    };
    match terms.as_slice() {
        [LambdaTerm::Atom(function), LambdaTerm::Atom(value)] if function == "wasm.i64_const" => {
            value.parse().ok()
        }
        _ => None,
    }
}

fn i32_constant_term(value: i32) -> LambdaTerm {
    LambdaTerm::Group(vec![
        LambdaTerm::Atom("wasm.i32_const".to_owned()),
        LambdaTerm::Atom(value.to_string()),
    ])
}

fn i64_constant_term(value: i64) -> LambdaTerm {
    LambdaTerm::Group(vec![
        LambdaTerm::Atom("wasm.i64_const".to_owned()),
        LambdaTerm::Atom(value.to_string()),
    ])
}

fn hoist_loop_invariants(term: LambdaTerm) -> LambdaTerm {
    let LambdaTerm::Let {
        recursive: true,
        name,
        value,
        body,
    } = term
    else {
        return term;
    };
    let mut bound = BTreeSet::from([name.clone()]);
    let (hoisted, value) = extract_loop_invariants(*value, &mut bound);
    let mut loop_term = LambdaTerm::Let {
        recursive: true,
        name,
        value: Box::new(value),
        body,
    };
    for (name, value) in hoisted.into_iter().rev() {
        loop_term = LambdaTerm::Let {
            recursive: false,
            name,
            value: Box::new(value),
            body: Box::new(loop_term),
        };
    }
    loop_term
}

fn extract_loop_invariants(
    term: LambdaTerm,
    bound: &mut BTreeSet<String>,
) -> (Vec<(String, LambdaTerm)>, LambdaTerm) {
    match term {
        LambdaTerm::Group(mut terms) if terms.len() == 1 => {
            let (hoisted, term) = extract_loop_invariants(terms.remove(0), bound);
            (hoisted, LambdaTerm::Group(vec![term]))
        }
        LambdaTerm::Lambda { parameter, body } => {
            bound.insert(parameter.clone());
            let (hoisted, body) = extract_loop_invariants(*body, bound);
            bound.remove(&parameter);
            (
                hoisted,
                LambdaTerm::Lambda {
                    parameter,
                    body: Box::new(body),
                },
            )
        }
        mut body => {
            let mut hoisted = Vec::new();
            loop {
                let LambdaTerm::Let {
                    recursive: false,
                    name,
                    value,
                    body: rest,
                } = body
                else {
                    break;
                };
                let free = value.free_variables();
                if !is_nontrapping_pure_term(&value) || free.iter().any(|name| bound.contains(name))
                {
                    body = LambdaTerm::Let {
                        recursive: false,
                        name,
                        value,
                        body: rest,
                    };
                    break;
                }
                hoisted.push((name, *value));
                body = *rest;
            }
            (hoisted, body)
        }
    }
}

/// Bracket-abstract the optimized applied-lambda IR into S/K/I. Applications
/// are evaluated call-by-value by the target runtime, preserving the strict
/// semantics of effectful and potentially trapping `let` bindings.
fn lower_lambda_term_to_ski(term: LambdaTerm) -> Ski {
    match term {
        LambdaTerm::Atom(atom) => Ski::Atom(atom),
        LambdaTerm::Group(terms) => {
            let mut terms = terms.into_iter();
            let function = lower_lambda_term_to_ski(
                terms
                    .next()
                    .expect("lambda application groups are never empty"),
            );
            terms.fold(function, |function, argument| {
                Ski::app(function, lower_lambda_term_to_ski(argument))
            })
        }
        LambdaTerm::Lambda { parameter, body } => {
            abstract_var(&parameter, lower_lambda_term_to_ski(*body))
        }
        LambdaTerm::Let {
            recursive,
            name,
            value,
            body,
        } => {
            let value = lower_lambda_term_to_ski(*value);
            let value = if recursive {
                let recursive_value = abstract_var(&name, value);
                Ski::app(cbv_fixpoint_ski().clone(), recursive_value)
            } else {
                value
            };
            let body = abstract_var(&name, lower_lambda_term_to_ski(*body));
            Ski::app(body, value)
        }
    }
}

struct Renderer<'a> {
    output: &'a mut dyn Write,
    names: &'a BTreeMap<u32, String>,
    types: &'a [FuncType],
    function_types: &'a [u32],
    global_types: &'a [ValType],
    format: WasmBodyFormat,
    next_name: usize,
    local_types: Vec<ValType>,
}

impl<'a> Renderer<'a> {
    fn new(
        output: &'a mut dyn Write,
        names: &'a BTreeMap<u32, String>,
        types: &'a [FuncType],
        function_types: &'a [u32],
        global_types: &'a [ValType],
        format: WasmBodyFormat,
    ) -> Self {
        Self {
            output,
            names,
            types,
            function_types,
            global_types,
            format,
            next_name: 0,
            local_types: Vec::new(),
        }
    }

    fn fresh(&mut self, prefix: &str) -> String {
        let name = format!("%{prefix}.{}", self.next_name);
        self.next_name += 1;
        name
    }

    fn write_function(&mut self, function: &Function) -> Result<(), WasmLambdaError> {
        self.next_name = 0;
        let name = function_symbol(function.index, self.names);
        let function_type = self.function_type(function.type_index)?.clone();
        self.local_types = function_type.params().to_vec();
        for (count, ty) in &function.locals {
            self.local_types
                .extend(std::iter::repeat_n(*ty, *count as usize));
        }
        let arguments = function_type
            .params()
            .iter()
            .map(|ty| Value {
                name: self.fresh("arg"),
                ty: *ty,
            })
            .collect::<Vec<_>>();
        let world = self.fresh("world");
        let return_name = "%return".to_owned();
        let mut locals = arguments.clone();
        let mut zero_bindings = Vec::new();
        for (count, ty) in &function.locals {
            for _ in 0..*count {
                let value = self.fresh_value(*ty, "local.zero");
                zero_bindings.push((value.clone(), zero_expression(*ty)?));
                locals.push(value);
            }
        }
        let state = State {
            stack: Vec::new(),
            locals,
            world: world.clone(),
        };
        let labels = vec![Target::Return {
            types: function_type.results().to_vec(),
        }];
        let body = self
            .capture_sequence(&function.body, state, &labels, &labels[0], 1)?
            .optimise()?;
        let referenced = body.free_variables();

        match self.format {
            WasmBodyFormat::Lambda => {
                write!(self.output, "func {name} : $t{} = (", function.type_index)?;
                for argument in &arguments {
                    write!(self.output, "\\{}.", argument.name)?;
                }
                writeln!(self.output, "\\{world}. \\{return_name}.")?;
                for (value, expression) in zero_bindings {
                    if referenced.contains(&value.name) {
                        self.write_let(&value.name, &expression, 1)?;
                    }
                }
                self.output.write_all(&body.text)?;
                writeln!(self.output, ")")?;
            }
            WasmBodyFormat::Ski => {
                let mut term = body.term;
                for (value, expression) in zero_bindings.into_iter().rev() {
                    if referenced.contains(&value.name) {
                        term = LambdaTerm::Let {
                            recursive: false,
                            name: value.name,
                            value: Box::new(LambdaParser::new(expression.as_bytes()).parse()?),
                            body: Box::new(term),
                        };
                    }
                }
                term = LambdaTerm::Lambda {
                    parameter: return_name,
                    body: Box::new(term),
                };
                term = LambdaTerm::Lambda {
                    parameter: world,
                    body: Box::new(term),
                };
                for argument in arguments.into_iter().rev() {
                    term = LambdaTerm::Lambda {
                        parameter: argument.name,
                        body: Box::new(term),
                    };
                }
                let free = term.free_variables();
                if !free.is_empty() {
                    return Err(WasmLambdaError::new(format!(
                        "free lambda variables remained before SKI abstraction: {}",
                        free.into_iter().collect::<Vec<_>>().join(", ")
                    )));
                }
                let ski = lower_lambda_term_to_ski(term);
                writeln!(
                    self.output,
                    "func {name} : $t{} = {ski}",
                    function.type_index
                )?;
            }
        }
        writeln!(self.output)?;
        Ok(())
    }

    fn write_sequence(
        &mut self,
        instructions: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let mut offset = 0;
        while let Some(Instr::Plain(primitive)) = instructions.get(offset) {
            self.write_plain(primitive, &mut state, indent)?;
            offset += 1;
        }

        let Some((instruction, rest)) = instructions[offset..].split_first() else {
            return self.write_target(exit, &state, indent);
        };

        match instruction {
            Instr::Plain(_) => unreachable!("plain prefix was consumed"),
            Instr::Call(index) => {
                self.write_call(*index, rest, state, labels, exit, indent)?;
            }
            Instr::CallIndirect {
                type_index,
                table_index,
            } => {
                self.write_indirect_call(
                    *type_index,
                    *table_index,
                    rest,
                    state,
                    labels,
                    exit,
                    indent,
                )?;
            }
            Instr::Block { block_type, body } => {
                self.write_block(*block_type, body, rest, state, labels, exit, indent)?;
            }
            Instr::Loop { block_type, body } => {
                self.write_loop(*block_type, body, rest, state, labels, exit, indent)?;
            }
            Instr::If {
                block_type,
                if_true,
                if_false,
            } => {
                self.write_if(
                    *block_type,
                    if_true,
                    if_false,
                    rest,
                    state,
                    labels,
                    exit,
                    indent,
                )?;
            }
            Instr::Br(depth) => {
                let target = branch_target(*depth, labels)?;
                self.write_target(target, &state, indent)?;
            }
            Instr::BrIf(depth) => {
                let condition = pop_one(&mut state, "br_if condition")?;
                let target = branch_target(*depth, labels)?.clone();
                self.write_conditional(
                    &condition,
                    |renderer, branch_indent| renderer.write_target(&target, &state, branch_indent),
                    |renderer, branch_indent| {
                        renderer.write_sequence(rest, state.clone(), labels, exit, branch_indent)
                    },
                    indent,
                )?;
            }
            Instr::BrTable { targets, default } => {
                let selector = pop_one(&mut state, "br_table selector")?;
                self.write_br_table(targets, *default, &selector, &state, labels, indent)?;
            }
            Instr::Return => {
                let return_target = labels
                    .last()
                    .ok_or_else(|| WasmLambdaError::new("missing function return target"))?;
                self.write_target(return_target, &state, indent)?;
            }
            Instr::ReturnCall(index) => {
                self.write_tail_call(*index, state, indent)?;
            }
            Instr::ReturnCallIndirect {
                type_index,
                table_index,
            } => {
                self.write_indirect_tail_call(*type_index, *table_index, state, indent)?;
            }
            Instr::Unreachable => {
                write_indent(self.output, indent)?;
                writeln!(self.output, "(wasm.trap {})", state.world)?;
            }
        }
        Ok(())
    }

    fn write_plain(
        &mut self,
        primitive: &PrimitiveCall,
        state: &mut State,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        match primitive.name.as_str() {
            "wasm.nop" => return Ok(()),
            "wasm.drop" => {
                pop_one(state, "drop")?;
                return Ok(());
            }
            "wasm.select" | "wasm.typed_select" => {
                let condition = pop_one(state, "select condition")?;
                let if_false = pop_one(state, "select false value")?;
                let if_true = pop_one(state, "select true value")?;
                let value = self.fresh_value(if_true.ty, "select");
                self.write_let(
                    &value.name,
                    &format!(
                        "(((wasm.i32_to_church_bool {}) {}) {})",
                        condition.name, if_true.name, if_false.name
                    ),
                    indent,
                )?;
                state.stack.push(value);
                return Ok(());
            }
            "wasm.local_get" => {
                let index = argument_index(primitive, 0, "local.get")?;
                let value = state.locals.get(index).cloned().ok_or_else(|| {
                    WasmLambdaError::new(format!("local.get index {index} is out of range"))
                })?;
                state.stack.push(value);
                return Ok(());
            }
            "wasm.local_set" | "wasm.local_tee" => {
                let value = pop_one(state, &primitive.name)?;
                let index = argument_index(primitive, 0, &primitive.name)?;
                let expected = *self.local_types.get(index).ok_or_else(|| {
                    WasmLambdaError::new(format!("local.set index {index} is out of range"))
                })?;
                if value.ty != expected {
                    return Err(WasmLambdaError::new(format!(
                        "local.set index {index} expects {expected}, got {}",
                        value.ty
                    )));
                }
                state.locals[index] = value.clone();
                if primitive.name == "wasm.local_tee" {
                    state.stack.push(value);
                }
                return Ok(());
            }
            "wasm.global_get" => {
                let index = argument_index(primitive, 0, "global.get")?;
                let ty = *self.global_types.get(index).ok_or_else(|| {
                    WasmLambdaError::new(format!("global.get index {index} is out of range"))
                })?;
                let value = self.fresh_value(ty, "global");
                self.write_let(
                    &value.name,
                    &format!(
                        "(wasm.global_get {} {})",
                        primitive.arguments[0], state.world
                    ),
                    indent,
                )?;
                state.stack.push(value);
                return Ok(());
            }
            "wasm.global_set" => {
                let value = pop_one(state, "global.set")?;
                let world = self.fresh("world");
                self.write_let(
                    &world,
                    &format!(
                        "(wasm.global_set {} {} {})",
                        primitive.arguments[0], value.name, state.world
                    ),
                    indent,
                )?;
                state.world = world;
                return Ok(());
            }
            _ => {}
        }

        let (inputs, outputs) = primitive.arity.ok_or_else(|| {
            WasmLambdaError::new(format!(
                "cannot stack-elaborate operator {} with custom arity",
                primitive.name
            ))
        })?;
        let operands = pop_values(state, inputs, &primitive.name)?;
        let mut arguments = primitive.arguments.clone();
        arguments.extend(operands.iter().map(|value| value.name.clone()));

        if is_world_effect(&primitive.name) {
            arguments.push(state.world.clone());
            if outputs == 0 {
                let world = self.fresh("world");
                self.write_let(
                    &world,
                    &format_application(&primitive.name, &arguments),
                    indent,
                )?;
                state.world = world;
                return Ok(());
            }
            if outputs == 1 {
                let effect = self.fresh("effect");
                self.write_let(
                    &effect,
                    &format_application(&primitive.name, &arguments),
                    indent,
                )?;
                let world = self.fresh("world");
                self.write_let(&world, &format!("(wasm.effect_world {effect})"), indent)?;
                let value = self.fresh_value(result_type(&primitive.name)?, "value");
                self.write_let(
                    &value.name,
                    &format!("(wasm.effect_value {effect})"),
                    indent,
                )?;
                state.world = world;
                state.stack.push(value);
                return Ok(());
            }
        }

        if is_memory_load(&primitive.name) || primitive.name == "wasm.memory_size" {
            arguments.push(state.world.clone());
        }
        match outputs {
            0 => {
                write_indent(self.output, indent)?;
                writeln!(
                    self.output,
                    "let %_ = {} in",
                    format_application(&primitive.name, &arguments)
                )?;
            }
            1 => {
                let value = self.fresh_value(result_type(&primitive.name)?, "value");
                self.write_let(
                    &value.name,
                    &format_application(&primitive.name, &arguments),
                    indent,
                )?;
                state.stack.push(value);
            }
            count => {
                return Err(WasmLambdaError::new(format!(
                    "operator {} has unsupported result arity {count}",
                    primitive.name
                )));
            }
        }
        Ok(())
    }

    fn write_block(
        &mut self,
        block_type: BlockType,
        body: &[Instr],
        rest: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let (params, results) = self.block_signature(block_type)?;
        let arguments = pop_values(&mut state, params.len(), "block parameters")?;
        ensure_types(&arguments, &params, "block parameters")?;
        let prefix = state.stack.clone();
        let join = if rest.is_empty() {
            exit.clone()
        } else {
            let join_name = self.fresh("block.join");
            self.write_join_continuation(
                join_name,
                &results,
                &prefix,
                rest,
                labels,
                exit,
                "block.result",
                indent,
            )?
        };
        let mut body_state = state;
        body_state.stack.extend(arguments);
        let mut body_labels = vec![join.clone()];
        body_labels.extend_from_slice(labels);
        self.write_sequence(body, body_state, &body_labels, &join, indent)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_join_continuation(
        &mut self,
        name: String,
        result_types: &[ValType],
        stack_prefix: &[Value],
        rest: &[Instr],
        labels: &[Target],
        exit: &Target,
        value_prefix: &str,
        indent: usize,
    ) -> Result<Target, WasmLambdaError> {
        let result_values = result_types
            .iter()
            .map(|ty| self.fresh_value(*ty, value_prefix))
            .collect::<Vec<_>>();
        let local_types = self.local_types.clone();
        let local_values = local_types
            .iter()
            .map(|ty| self.fresh_value(*ty, "local"))
            .collect::<Vec<_>>();
        let world = self.fresh("world");
        let mut joined_state = State {
            stack: stack_prefix.to_vec(),
            locals: local_values.clone(),
            world: world.clone(),
        };
        joined_state.stack.extend(result_values.clone());
        let body = self.capture_sequence(rest, joined_state, labels, exit, indent + 1)?;
        let referenced = body.free_variables();
        let live_results = result_values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| referenced.contains(&value.name).then_some(index))
            .collect::<Vec<_>>();
        let live_locals = local_values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| referenced.contains(&value.name).then_some(index))
            .collect::<Vec<_>>();

        write_indent(self.output, indent)?;
        write!(self.output, "let {name} = (")?;
        for &index in &live_results {
            write!(self.output, "\\{}.", result_values[index].name)?;
        }
        for &index in &live_locals {
            write!(self.output, "\\{}.", local_values[index].name)?;
        }
        writeln!(self.output, "\\{world}.")?;
        self.output.write_all(&body.text)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, ") in")?;

        Ok(Target::Continuation {
            name,
            types: result_types.to_vec(),
            live_results,
            live_locals,
        })
    }

    fn capture_sequence(
        &mut self,
        instructions: &[Instr],
        state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<LambdaFragment, WasmLambdaError> {
        let mut buffer = Vec::new();
        let next_name;
        {
            let mut renderer = Renderer {
                output: &mut buffer,
                names: self.names,
                types: self.types,
                function_types: self.function_types,
                global_types: self.global_types,
                format: self.format,
                next_name: self.next_name,
                local_types: self.local_types.clone(),
            };
            renderer.write_sequence(instructions, state, labels, exit, indent)?;
            next_name = renderer.next_name;
        }
        self.next_name = next_name;
        LambdaFragment::parse(eliminate_dead_pure_lets(buffer))
    }

    fn write_loop(
        &mut self,
        block_type: BlockType,
        body: &[Instr],
        rest: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let (params, results) = self.block_signature(block_type)?;
        let arguments = pop_values(&mut state, params.len(), "loop parameters")?;
        ensure_types(&arguments, &params, "loop parameters")?;
        let prefix = state.stack.clone();
        let join = if rest.is_empty() {
            exit.clone()
        } else {
            let join_name = self.fresh("loop.break");
            self.write_join_continuation(
                join_name,
                &results,
                &prefix,
                rest,
                labels,
                exit,
                "loop.result",
                indent,
            )?
        };

        let loop_name = self.fresh("loop");
        let loop_values = params
            .iter()
            .map(|ty| self.fresh_value(*ty, "loop.param"))
            .collect::<Vec<_>>();
        let local_types = self.local_types.clone();
        let loop_locals = local_types
            .iter()
            .map(|ty| self.fresh_value(*ty, "local"))
            .collect::<Vec<_>>();
        let loop_world = self.fresh("world");
        let body_next_name = self.next_name;
        let mut live_results = Vec::new();
        let mut live_locals = Vec::new();
        let body = loop {
            self.next_name = body_next_name;
            let mut body_state = State {
                stack: prefix.clone(),
                locals: loop_locals.clone(),
                world: loop_world.clone(),
            };
            body_state.stack.extend(loop_values.clone());
            let loop_target = Target::Continuation {
                name: loop_name.clone(),
                types: params.clone(),
                live_results: live_results.clone(),
                live_locals: live_locals.clone(),
            };
            let mut body_labels = vec![loop_target];
            body_labels.extend_from_slice(labels);
            let rendered =
                self.capture_sequence(body, body_state, &body_labels, &join, indent + 1)?;
            let referenced = rendered.free_variables();
            let next_live_results = loop_values
                .iter()
                .enumerate()
                .filter_map(|(index, value)| referenced.contains(&value.name).then_some(index))
                .collect::<Vec<_>>();
            let next_live_locals = loop_locals
                .iter()
                .enumerate()
                .filter_map(|(index, value)| referenced.contains(&value.name).then_some(index))
                .collect::<Vec<_>>();
            if next_live_results == live_results && next_live_locals == live_locals {
                break rendered;
            }
            live_results = next_live_results;
            live_locals = next_live_locals;
        };

        write_indent(self.output, indent)?;
        write!(self.output, "letrec {loop_name} = (")?;
        for &index in &live_results {
            write!(self.output, "\\{}.", loop_values[index].name)?;
        }
        for &index in &live_locals {
            write!(self.output, "\\{}.", loop_locals[index].name)?;
        }
        writeln!(self.output, "\\{loop_world}.")?;
        self.output.write_all(&body.text)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, ") in")?;
        let mut initial_arguments = live_results
            .iter()
            .map(|&index| arguments[index].name.clone())
            .collect::<Vec<_>>();
        initial_arguments.extend(
            live_locals
                .iter()
                .map(|&index| state.locals[index].name.clone()),
        );
        initial_arguments.push(state.world);
        write_indent(self.output, indent)?;
        writeln!(
            self.output,
            "{}",
            format_application(&loop_name, &initial_arguments)
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_if(
        &mut self,
        block_type: BlockType,
        if_true: &[Instr],
        if_false: &[Instr],
        rest: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let condition = pop_one(&mut state, "if condition")?;
        let (params, results) = self.block_signature(block_type)?;
        let arguments = pop_values(&mut state, params.len(), "if parameters")?;
        ensure_types(&arguments, &params, "if parameters")?;
        let prefix = state.stack.clone();
        let join = if rest.is_empty() {
            exit.clone()
        } else {
            let join_name = self.fresh("if.join");
            self.write_join_continuation(
                join_name,
                &results,
                &prefix,
                rest,
                labels,
                exit,
                "if.result",
                indent,
            )?
        };

        let mut branch_state = state;
        branch_state.stack.extend(arguments);
        let mut branch_labels = vec![join.clone()];
        branch_labels.extend_from_slice(labels);
        self.write_conditional(
            &condition,
            |renderer, branch_indent| {
                renderer.write_sequence(
                    if_true,
                    branch_state.clone(),
                    &branch_labels,
                    &join,
                    branch_indent,
                )
            },
            |renderer, branch_indent| {
                renderer.write_sequence(
                    if_false,
                    branch_state.clone(),
                    &branch_labels,
                    &join,
                    branch_indent,
                )
            },
            indent,
        )
    }

    fn write_call(
        &mut self,
        index: u32,
        rest: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let ty = self.function_type_for_index(index)?.clone();
        let arguments = pop_values(&mut state, ty.params().len(), "call arguments")?;
        ensure_types(&arguments, ty.params(), "call arguments")?;
        let result_values = ty
            .results()
            .iter()
            .map(|ty| self.fresh_value(*ty, "call.result"))
            .collect::<Vec<_>>();
        let returned_world = self.fresh("world");
        write_indent(self.output, indent)?;
        let mut application_arguments = arguments
            .iter()
            .map(|value| value.name.clone())
            .collect::<Vec<_>>();
        application_arguments.push(state.world.clone());
        write!(self.output, "({}", function_symbol(index, self.names))?;
        for argument in &application_arguments {
            write!(self.output, " {argument}")?;
        }
        write!(self.output, " (")?;
        for result in &result_values {
            write!(self.output, "\\{}.", result.name)?;
        }
        writeln!(self.output, "\\{returned_world}.")?;
        state.stack.extend(result_values);
        state.world = returned_world;
        self.write_sequence(rest, state, labels, exit, indent + 1)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, "))")?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_indirect_call(
        &mut self,
        type_index: u32,
        table_index: u32,
        rest: &[Instr],
        mut state: State,
        labels: &[Target],
        exit: &Target,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let table_offset = pop_one(&mut state, "call_indirect table offset")?;
        let ty = self.function_type(type_index)?.clone();
        let arguments = pop_values(&mut state, ty.params().len(), "call_indirect arguments")?;
        ensure_types(&arguments, ty.params(), "call_indirect arguments")?;
        let callee = self.fresh("callee");
        self.write_let(
            &callee,
            &format!(
                "(wasm.table_get_funcref $t{type_index} $table{table_index} {} {})",
                table_offset.name, state.world
            ),
            indent,
        )?;
        let result_values = ty
            .results()
            .iter()
            .map(|ty| self.fresh_value(*ty, "call.result"))
            .collect::<Vec<_>>();
        let returned_world = self.fresh("world");
        write_indent(self.output, indent)?;
        write!(self.output, "({callee}")?;
        for argument in &arguments {
            write!(self.output, " {}", argument.name)?;
        }
        write!(self.output, " {} (", state.world)?;
        for result in &result_values {
            write!(self.output, "\\{}.", result.name)?;
        }
        writeln!(self.output, "\\{returned_world}.")?;
        state.stack.extend(result_values);
        state.world = returned_world;
        self.write_sequence(rest, state, labels, exit, indent + 1)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, "))")?;
        Ok(())
    }

    fn write_tail_call(
        &mut self,
        index: u32,
        mut state: State,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let ty = self.function_type_for_index(index)?.clone();
        let arguments = pop_values(&mut state, ty.params().len(), "tail-call arguments")?;
        ensure_types(&arguments, ty.params(), "tail-call arguments")?;
        let mut names = arguments
            .iter()
            .map(|value| value.name.clone())
            .collect::<Vec<_>>();
        names.push(state.world);
        names.push("%return".to_owned());
        write_indent(self.output, indent)?;
        writeln!(
            self.output,
            "{}",
            format_application(&function_symbol(index, self.names), &names)
        )?;
        Ok(())
    }

    fn write_indirect_tail_call(
        &mut self,
        type_index: u32,
        table_index: u32,
        mut state: State,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let table_offset = pop_one(&mut state, "return_call_indirect table offset")?;
        let ty = self.function_type(type_index)?.clone();
        let arguments = pop_values(
            &mut state,
            ty.params().len(),
            "return_call_indirect arguments",
        )?;
        ensure_types(&arguments, ty.params(), "return_call_indirect arguments")?;
        let callee = self.fresh("callee");
        self.write_let(
            &callee,
            &format!(
                "(wasm.table_get_funcref $t{type_index} $table{table_index} {} {})",
                table_offset.name, state.world
            ),
            indent,
        )?;
        let mut names = arguments
            .iter()
            .map(|value| value.name.clone())
            .collect::<Vec<_>>();
        names.push(state.world);
        names.push("%return".to_owned());
        write_indent(self.output, indent)?;
        writeln!(self.output, "{}", format_application(&callee, &names))?;
        Ok(())
    }

    fn write_br_table(
        &mut self,
        targets: &[u32],
        default: u32,
        selector: &Value,
        state: &State,
        labels: &[Target],
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        self.write_br_table_case(targets, default, selector, state, labels, 0, indent)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_br_table_case(
        &mut self,
        targets: &[u32],
        default: u32,
        selector: &Value,
        state: &State,
        labels: &[Target],
        case_index: usize,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let Some(depth) = targets.get(case_index) else {
            return self.write_target(branch_target(default, labels)?, state, indent);
        };
        let test = self.fresh_value(ValType::I32, "br_table.test");
        self.write_let(
            &test.name,
            &format!(
                "(wasm.i32_eq {} (wasm.i32_const {case_index}))",
                selector.name
            ),
            indent,
        )?;
        let target = branch_target(*depth, labels)?.clone();
        self.write_conditional(
            &test,
            |renderer, branch_indent| renderer.write_target(&target, state, branch_indent),
            |renderer, branch_indent| {
                renderer.write_br_table_case(
                    targets,
                    default,
                    selector,
                    state,
                    labels,
                    case_index + 1,
                    branch_indent,
                )
            },
            indent,
        )
    }

    fn write_conditional<True, False>(
        &mut self,
        condition: &Value,
        write_true: True,
        write_false: False,
        indent: usize,
    ) -> Result<(), WasmLambdaError>
    where
        True: FnOnce(&mut Self, usize) -> Result<(), WasmLambdaError>,
        False: FnOnce(&mut Self, usize) -> Result<(), WasmLambdaError>,
    {
        let unit_true = self.fresh("unit");
        let unit_false = self.fresh("unit");
        write_indent(self.output, indent)?;
        writeln!(
            self.output,
            "((((wasm.i32_to_church_bool {}) (\\{unit_true}.",
            condition.name
        )?;
        write_true(self, indent + 1)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, ")) (\\{unit_false}.")?;
        write_false(self, indent + 1)?;
        write_indent(self.output, indent)?;
        writeln!(self.output, ")) wasm.unit)")?;
        Ok(())
    }

    fn write_target(
        &mut self,
        target: &Target,
        state: &State,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        let (name, types, live_results, live_locals) = match target {
            Target::Continuation {
                name,
                types,
                live_results,
                live_locals,
            } => (
                name.as_str(),
                types,
                Some(live_results.as_slice()),
                Some(live_locals.as_slice()),
            ),
            Target::Return { types } => ("%return", types, None, None),
        };
        let values = top_values(state, types.len(), name)?;
        ensure_types(&values, types, name)?;
        let mut arguments = if let Some(live_results) = live_results {
            live_results
                .iter()
                .map(|&index| values[index].name.clone())
                .collect::<Vec<_>>()
        } else {
            values
                .iter()
                .map(|value| value.name.clone())
                .collect::<Vec<_>>()
        };
        if let Some(live_locals) = live_locals {
            arguments.extend(
                live_locals
                    .iter()
                    .map(|&index| state.locals[index].name.clone()),
            );
        }
        arguments.push(state.world.clone());
        write_indent(self.output, indent)?;
        writeln!(self.output, "{}", format_application(name, &arguments))?;
        Ok(())
    }

    fn write_let(
        &mut self,
        name: &str,
        expression: &str,
        indent: usize,
    ) -> Result<(), WasmLambdaError> {
        write_indent(self.output, indent)?;
        writeln!(self.output, "let {name} = {expression} in")?;
        Ok(())
    }

    fn fresh_value(&mut self, ty: ValType, prefix: &str) -> Value {
        Value {
            name: self.fresh(prefix),
            ty,
        }
    }

    fn block_signature(
        &self,
        block_type: BlockType,
    ) -> Result<(Vec<ValType>, Vec<ValType>), WasmLambdaError> {
        match block_type {
            BlockType::Empty => Ok((Vec::new(), Vec::new())),
            BlockType::Type(ty) => Ok((Vec::new(), vec![ty])),
            BlockType::FuncType(index) => {
                let ty = self.function_type(index)?;
                Ok((ty.params().to_vec(), ty.results().to_vec()))
            }
        }
    }

    fn function_type(&self, index: u32) -> Result<&FuncType, WasmLambdaError> {
        self.types
            .get(index as usize)
            .ok_or_else(|| WasmLambdaError::new(format!("type index {index} is out of range")))
    }

    fn function_type_for_index(&self, index: u32) -> Result<&FuncType, WasmLambdaError> {
        let type_index = *self.function_types.get(index as usize).ok_or_else(|| {
            WasmLambdaError::new(format!("function index {index} is out of range"))
        })?;
        self.function_type(type_index)
    }
}

fn branch_target(depth: u32, labels: &[Target]) -> Result<&Target, WasmLambdaError> {
    labels
        .get(depth as usize)
        .ok_or_else(|| WasmLambdaError::new(format!("branch depth {depth} is out of range")))
}

fn pop_one(state: &mut State, context: &str) -> Result<Value, WasmLambdaError> {
    state
        .stack
        .pop()
        .ok_or_else(|| WasmLambdaError::new(format!("stack underflow while elaborating {context}")))
}

fn pop_values(
    state: &mut State,
    count: usize,
    context: &str,
) -> Result<Vec<Value>, WasmLambdaError> {
    if state.stack.len() < count {
        return Err(WasmLambdaError::new(format!(
            "stack underflow while elaborating {context}: need {count}, have {}",
            state.stack.len()
        )));
    }
    Ok(state.stack.split_off(state.stack.len() - count))
}

fn top_values(state: &State, count: usize, context: &str) -> Result<Vec<Value>, WasmLambdaError> {
    if state.stack.len() < count {
        return Err(WasmLambdaError::new(format!(
            "stack underflow at {context}: need {count}, have {}",
            state.stack.len()
        )));
    }
    Ok(state.stack[state.stack.len() - count..].to_vec())
}

fn ensure_types(values: &[Value], types: &[ValType], context: &str) -> Result<(), WasmLambdaError> {
    if values.len() != types.len()
        || values
            .iter()
            .zip(types)
            .any(|(value, expected)| value.ty != *expected)
    {
        return Err(WasmLambdaError::new(format!(
            "type mismatch while elaborating {context}: values={:?}, expected={types:?}",
            values.iter().map(|value| value.ty).collect::<Vec<_>>()
        )));
    }
    Ok(())
}

fn argument_index(
    primitive: &PrimitiveCall,
    argument: usize,
    context: &str,
) -> Result<usize, WasmLambdaError> {
    primitive
        .arguments
        .get(argument)
        .ok_or_else(|| WasmLambdaError::new(format!("missing index for {context}")))?
        .parse()
        .map_err(|_| WasmLambdaError::new(format!("invalid index for {context}")))
}

fn format_application(function: &str, arguments: &[String]) -> String {
    if arguments.is_empty() {
        format!("({function})")
    } else {
        format!("({function} {})", arguments.join(" "))
    }
}

fn referenced_variables(text: &[u8]) -> BTreeSet<String> {
    let mut variables = BTreeSet::new();
    let mut offset = 0;
    while offset < text.len() {
        if text[offset] != b'%' {
            offset += 1;
            continue;
        }
        let start = offset;
        offset += 1;
        while offset < text.len()
            && (text[offset].is_ascii_alphanumeric()
                || matches!(text[offset], b'_' | b'.' | b'-' | b'$'))
        {
            offset += 1;
        }
        variables.insert(String::from_utf8_lossy(&text[start..offset]).into_owned());
    }
    variables
}

fn variable_occurrences(text: &[u8]) -> BTreeMap<String, usize> {
    let mut occurrences = BTreeMap::new();
    let mut offset = 0;
    while offset < text.len() {
        if text[offset] != b'%' {
            offset += 1;
            continue;
        }
        let start = offset;
        offset += 1;
        while offset < text.len()
            && (text[offset].is_ascii_alphanumeric()
                || matches!(text[offset], b'_' | b'.' | b'-' | b'$'))
        {
            offset += 1;
        }
        *occurrences
            .entry(String::from_utf8_lossy(&text[start..offset]).into_owned())
            .or_insert(0) += 1;
    }
    occurrences
}

#[derive(Debug)]
struct PureLet {
    name: String,
    expression_variables: Vec<String>,
}

fn eliminate_dead_pure_lets(text: Vec<u8>) -> Vec<u8> {
    let lines = text
        .split_inclusive(|byte| *byte == b'\n')
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let mut occurrences = variable_occurrences(&text);
    let bindings = lines
        .iter()
        .map(|line| parse_pure_let(line))
        .collect::<Vec<_>>();
    let binding_lines = bindings
        .iter()
        .enumerate()
        .filter_map(|(line, binding)| binding.as_ref().map(|binding| (binding.name.clone(), line)))
        .collect::<BTreeMap<_, _>>();
    let mut worklist = bindings
        .iter()
        .enumerate()
        .filter_map(|(line, binding)| {
            binding
                .as_ref()
                .and_then(|binding| (occurrences.get(&binding.name) == Some(&1)).then_some(line))
        })
        .collect::<Vec<_>>();
    let mut removed = vec![false; lines.len()];

    while let Some(line) = worklist.pop() {
        if removed[line] {
            continue;
        }
        let Some(binding) = &bindings[line] else {
            continue;
        };
        if occurrences.get(&binding.name) != Some(&1) {
            continue;
        }
        removed[line] = true;
        for variable in &binding.expression_variables {
            let Some(count) = occurrences.get_mut(variable) else {
                continue;
            };
            *count = count.saturating_sub(1);
            if *count == 1 {
                if let Some(&dependency_line) = binding_lines.get(variable) {
                    worklist.push(dependency_line);
                }
            }
        }
    }

    let mut output = Vec::with_capacity(text.len());
    for (line, bytes) in lines.into_iter().enumerate() {
        if !removed[line] {
            output.extend(bytes);
        }
    }
    output
}

fn parse_pure_let(line: &[u8]) -> Option<PureLet> {
    let line = std::str::from_utf8(line).ok()?.trim();
    let binding = line.strip_prefix("let %")?;
    let (suffix, expression) = binding.split_once(" = ")?;
    let name = format!("%{suffix}");
    if name == "%_" {
        return None;
    }
    let expression = expression.strip_suffix(" in")?;
    if !is_nontrapping_pure_expression(expression) {
        return None;
    }
    Some(PureLet {
        name,
        expression_variables: referenced_variables(expression.as_bytes())
            .into_iter()
            .collect(),
    })
}

fn is_nontrapping_pure_expression(expression: &str) -> bool {
    let Some(primitive) = expression
        .strip_prefix("(wasm.")
        .and_then(|expression| expression.split([' ', ')']).next())
    else {
        return false;
    };
    is_nontrapping_primitive(primitive)
}

fn is_nontrapping_primitive(primitive: &str) -> bool {
    let primitive = primitive.strip_prefix("wasm.").unwrap_or(primitive);
    // A global read is observationally pure only while the world is unchanged.
    // Treating it like arithmetic lets the optimiser inline or duplicate the
    // read past a global.set.  With lazy graph reduction that reads the new
    // value instead of the value at the original Wasm instruction, which is
    // especially destructive for __stack_pointer.
    if primitive == "effect_value" || primitive == "i32_to_church_bool" {
        return true;
    }
    let numeric = ["i32_", "i64_", "f32_", "f64_", "v128_"]
        .iter()
        .any(|prefix| primitive.starts_with(prefix));
    numeric
        && !primitive.contains("load")
        && !primitive.contains("store")
        && !primitive.starts_with("i32_div")
        && !primitive.starts_with("i64_div")
        && !primitive.starts_with("i32_rem")
        && !primitive.starts_with("i64_rem")
        && !(primitive.contains("trunc_") && !primitive.contains("trunc_sat"))
}

fn is_memory_load(name: &str) -> bool {
    name.contains("_load")
}

fn is_world_effect(name: &str) -> bool {
    name.contains("_store")
        || name == "wasm.memory_grow"
        || name == "wasm.memory_init"
        || name == "wasm.memory_copy"
        || name == "wasm.memory_fill"
        || name == "wasm.data_drop"
        || name == "wasm.table_init"
        || name == "wasm.elem_drop"
        || name == "wasm.table_copy"
        || name == "wasm.table_fill"
        || name == "wasm.table_set"
        || name == "wasm.table_grow"
}

fn zero_primitive_name(ty: ValType) -> Option<&'static str> {
    match ty {
        ValType::I32 => Some("wasm.i32_const"),
        ValType::I64 => Some("wasm.i64_const"),
        ValType::F32 => Some("wasm.f32_const"),
        ValType::F64 => Some("wasm.f64_const"),
        ValType::V128 => Some("wasm.v128_const"),
        ValType::Ref(reference_type) if reference_type.is_nullable() => Some("wasm.ref_null"),
        ValType::Ref(_) => None,
    }
}

fn zero_expression(ty: ValType) -> Result<String, WasmLambdaError> {
    let expression = match ty {
        ValType::I32 => "(wasm.i32_const 0)".to_owned(),
        ValType::I64 => "(wasm.i64_const 0)".to_owned(),
        ValType::F32 => "(wasm.f32_const 0x00000000)".to_owned(),
        ValType::F64 => "(wasm.f64_const 0x0000000000000000)".to_owned(),
        ValType::V128 => "(wasm.v128_const 0x00000000000000000000000000000000)".to_owned(),
        ValType::Ref(reference_type) if reference_type.is_nullable() => {
            format!("(wasm.ref_null \"{:?}\")", reference_type.heap_type())
        }
        ValType::Ref(reference_type) => {
            return Err(WasmLambdaError::new(format!(
                "non-nullable local type {reference_type} has no default value"
            )));
        }
    };
    Ok(expression)
}

fn result_type(name: &str) -> Result<ValType, WasmLambdaError> {
    if name == "wasm.ref_func" || name == "wasm.ref_null" || name == "wasm.table_get" {
        return Ok(ValType::FUNCREF);
    }
    if name == "wasm.memory_size"
        || name == "wasm.memory_grow"
        || name == "wasm.table_size"
        || name == "wasm.table_grow"
        || name.ends_with("_eqz")
        || name.ends_with("_eq")
        || name.ends_with("_ne")
        || name.contains("_lt")
        || name.contains("_gt")
        || name.contains("_le")
        || name.contains("_ge")
        || name == "wasm.ref_is_null"
    {
        return Ok(ValType::I32);
    }
    for (prefix, ty) in [
        ("wasm.i32", ValType::I32),
        ("wasm.i64", ValType::I64),
        ("wasm.f32", ValType::F32),
        ("wasm.f64", ValType::F64),
    ] {
        if name.starts_with(prefix) {
            return Ok(ty);
        }
    }
    Err(WasmLambdaError::new(format!(
        "cannot infer result type for {name}"
    )))
}

fn function_symbol(index: u32, names: &BTreeMap<u32, String>) -> String {
    let suffix = names
        .get(&index)
        .map(|name| format!(".{}", sanitize_symbol(name)))
        .unwrap_or_default();
    format!("@f{index}{suffix}")
}

fn sanitize_symbol(name: &str) -> String {
    name.chars()
        .map(|character| match character {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' | '.' | '$' | '-' => character,
            _ => '_',
        })
        .collect()
}

fn escape_string(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{{{:x}}}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped
}

fn write_indent(output: &mut dyn Write, depth: usize) -> Result<(), WasmLambdaError> {
    for _ in 0..depth {
        output.write_all(b"  ")?;
    }
    Ok(())
}

fn write_hex(output: &mut dyn Write, bytes: &[u8]) -> Result<(), WasmLambdaError> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = [0u8; 2];
    for &byte in bytes {
        encoded[0] = HEX[(byte >> 4) as usize];
        encoded[1] = HEX[(byte & 0x0f) as usize];
        output.write_all(&encoded)?;
    }
    Ok(())
}

impl From<std::io::Error> for WasmLambdaError {
    fn from(error: std::io::Error) -> Self {
        Self::new(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LambdaParser, LambdaTerm, lambda_term_key, lower_lambda_term_to_ski, optimise_lambda_term,
        transpile_wasm_to_lambda, transpile_wasm_to_ski, write_lambda_term,
    };

    fn optimise_lambda(input: &str) -> String {
        let term = LambdaParser::new(input.as_bytes()).parse().unwrap();
        let term = optimise_lambda_term(term);
        let mut output = Vec::new();
        write_lambda_term(&term, &mut output, 0).unwrap();
        String::from_utf8(output).unwrap()
    }

    fn assert_control_and_locals_are_lambda(output: &str) {
        for forbidden in [
            "wasm.block_enter",
            "wasm.block_exit",
            "wasm.br",
            "wasm.call_indirect",
            "wasm.func_enter",
            "wasm.func_return",
            "wasm.if",
            "wasm.loop_enter",
            "wasm.return_call",
            "wasm.unreachable",
            "wasm.locals_new",
            "wasm.local_get",
            "wasm.local_set",
            "wasm.local_tee",
        ] {
            assert!(
                !output.contains(forbidden),
                "found forbidden control primitive {forbidden}"
            );
        }
    }

    fn module_with_body(function_type: &[u8], body: &[u8]) -> Vec<u8> {
        let mut module = b"\0asm\x01\0\0\0".to_vec();
        module.extend([1, (function_type.len() + 1) as u8, 1]);
        module.extend(function_type);
        module.extend([3, 2, 1, 0]);
        module.extend([10, (body.len() + 2) as u8, 1, body.len() as u8]);
        module.extend(body);
        module
    }

    #[test]
    fn lowers_straight_line_wasm_to_lambda_and_primitives() {
        // (func (param i32) (result i32)) { local.get 0; i32.const 1; i32.add }
        let module = module_with_body(
            &[0x60, 1, 0x7f, 1, 0x7f],
            &[0, 0x20, 0, 0x41, 1, 0x6a, 0x0b],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(output.contains("func @f0 : $t0 = (\\%arg."));
        assert!(output.contains("\\%world."));
        assert!(output.contains("\\%return."));
        assert!(output.contains("%return (wasm.i32_add %arg."));
        assert!(output.contains("(wasm.i32_const 1)"));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn lowers_if_arms_to_lambda_continuations() {
        // (func (result i32)) { i32.const 1; if (result i32) 7 else 9 end }
        let module = module_with_body(
            &[0x60, 0, 1, 0x7f],
            &[0, 0x41, 1, 0x04, 0x7f, 0x41, 7, 0x05, 0x41, 9, 0x0b, 0x0b],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(!output.contains("let %if.join."));
        assert!(!output.contains("\\%unit."));
        assert!(output.contains("%return (wasm.i32_const 7)"));
        assert!(!output.contains("(wasm.i32_const 9)"));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn lowers_loops_to_recursive_lambdas_and_branches_to_continuations() {
        // (func) { block { loop { br 1 } } }
        let module = module_with_body(
            &[0x60, 0, 0],
            &[0, 0x02, 0x40, 0x03, 0x40, 0x0c, 1, 0x0b, 0x0b, 0x0b],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(!output.contains("letrec %loop."));
        assert!(!output.contains("%block.join."));
        assert!(output.contains("(%return %world."));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn retains_genuinely_recursive_loop_lambdas() {
        // (func) { loop { br 0 } }
        let module = module_with_body(&[0x60, 0, 0], &[0, 0x03, 0x40, 0x0c, 0, 0x0b, 0x0b]);
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(output.contains("letrec %loop."));
        assert!(output.matches("%loop.").count() >= 3);
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn elaborates_local_get_set_and_tee_without_runtime_primitives() {
        // (func (param i32) (result i32) (local i32))
        //   local.get 0; local.set 1; local.get 1
        let module = module_with_body(
            &[0x60, 1, 0x7f, 1, 0x7f],
            &[1, 1, 0x7f, 0x20, 0, 0x21, 1, 0x20, 1, 0x0b],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(!output.contains("let %local.zero."));
        assert!(output.contains("(%return %arg."));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn initializes_unset_wasm_locals_to_zero() {
        // (func (result i32) (local i32)) { local.get 0 }
        let module = module_with_body(&[0x60, 0, 1, 0x7f], &[1, 1, 0x7f, 0x20, 0, 0x0b]);
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(output.contains("let %local.zero."));
        assert!(output.contains("(wasm.i32_const 0)"));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn passes_elaborated_locals_through_block_join_parameters() {
        // (func (param i32) (result i32) (local i32))
        //   local.get 0; local.set 1; block; end; local.get 1
        let module = module_with_body(
            &[0x60, 1, 0x7f, 1, 0x7f],
            &[
                1, 1, 0x7f, 0x20, 0, 0x21, 1, 0x02, 0x40, 0x0b, 0x20, 1, 0x0b,
            ],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(!output.contains("let %block.join."));
        assert!(output.contains("%return %arg."));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn eliminates_dead_nontrapping_primitive_bindings() {
        // (func) { i32.const 7; drop }
        let module = module_with_body(&[0x60, 0, 0], &[0, 0x41, 7, 0x1a, 0x0b]);
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(!output.contains("(wasm.i32_const 7)"));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn retains_dead_bindings_that_can_trap() {
        // (func (param i32 i32)) { local.get 0; local.get 1; i32.div_s; drop }
        let module = module_with_body(
            &[0x60, 2, 0x7f, 0x7f, 0],
            &[0, 0x20, 0, 0x20, 1, 0x6d, 0x1a, 0x0b],
        );
        let output = transpile_wasm_to_lambda(&module).unwrap();

        assert!(output.contains("let %value."));
        assert!(output.contains("(wasm.i32_div_s %arg."));
        assert_control_and_locals_are_lambda(&output);
    }

    #[test]
    fn folds_integer_constants_and_algebraic_identities() {
        // (func (result i32)) { i32.const 2; i32.const 3; i32.add }
        let constants = module_with_body(&[0x60, 0, 1, 0x7f], &[0, 0x41, 2, 0x41, 3, 0x6a, 0x0b]);
        let constants = transpile_wasm_to_lambda(&constants).unwrap();
        assert!(constants.contains("%return (wasm.i32_const 5)"));
        assert!(!constants.contains("(wasm.i32_add"));

        // (func (param i32) (result i32)) { local.get 0; i32.const 0; i32.add }
        let identity = module_with_body(
            &[0x60, 1, 0x7f, 1, 0x7f],
            &[0, 0x20, 0, 0x41, 0, 0x6a, 0x0b],
        );
        let identity = transpile_wasm_to_lambda(&identity).unwrap();
        assert!(identity.contains("%return %arg."));
        assert!(!identity.contains("(wasm.i32_add"));
    }

    #[test]
    fn performs_beta_eta_and_copy_reduction_without_moving_effects() {
        assert_eq!(optimise_lambda("((\\%x. %x) %y)"), "%y");
        assert_eq!(optimise_lambda("\\%x. (%f %x)"), "%f");
        assert_eq!(
            optimise_lambda("let %x = %y in (%pair %x %x %x %x)"),
            "(%pair %y %y %y %y)"
        );

        let effectful =
            optimise_lambda("((\\%x. (%pair %x %x)) (wasm.i32_div_s %numerator %denominator))");
        assert!(effectful.starts_with("(\\%x. "));
        assert_eq!(effectful.matches("wasm.i32_div_s").count(), 1);
    }

    #[test]
    fn does_not_inline_or_duplicate_world_dependent_global_reads() {
        let output = optimise_lambda(
            "let %before = (wasm.global_get 0 %world.0) in \
             let %world.1 = (wasm.global_set 0 %new %world.0) in \
             (%sink %before %before %world.1)",
        );

        assert!(output.starts_with("let %before = (wasm.global_get 0 %world.0) in"));
        assert_eq!(output.matches("wasm.global_get").count(), 1);
    }

    #[test]
    fn eliminates_common_pure_subexpressions() {
        let output = optimise_lambda(
            "let %a = (wasm.i32_add %x %y) in \
             let %b = (wasm.i32_add %x %y) in \
             (%sink %a %a %a %a %b %b %b %b)",
        );

        assert_eq!(output.matches("wasm.i32_add").count(), 1);
        assert!(!output.contains("let %b ="));
    }

    #[test]
    fn uses_estimated_ski_cost_for_small_multi_use_inlining() {
        let output = optimise_lambda("let %sum = (wasm.i32_add %x %y) in (%pair %sum %sum)");

        assert!(!output.contains("let %sum ="));
        assert_eq!(output.matches("wasm.i32_add").count(), 2);
    }

    #[test]
    fn outer_substitution_precedes_inner_multi_use_inlining() {
        let output = optimise_lambda(
            "let %constant = (wasm.i32_const -1) in \
             let %sum = (wasm.i32_add %x %constant) in \
             (%pair %sum %sum)",
        );

        assert!(!output.contains("%constant"));
        assert!(!output.contains("%sum"));
        assert_eq!(output.matches("(wasm.i32_const -1)").count(), 2);
    }

    #[test]
    fn hoists_only_safe_loop_invariants() {
        let pure = LambdaParser::new(
            b"letrec %loop = \\%x. \\%world. \
              let %invariant = (wasm.i32_add %a %b) in \
              (%sink %invariant %invariant %invariant %invariant %loop %x %world) in \
              (%loop %arg %world0)",
        )
        .parse()
        .unwrap();
        let pure = lambda_term_key(&optimise_lambda_term(pure));
        assert!(pure.starts_with("let %invariant=(wasm.i32_add %a %b) in letrec %loop="));

        let load = LambdaParser::new(
            b"letrec %loop = \\%x. \\%world. \
              let %load = (wasm.i32_load %address %world) in \
              (%sink %load %load %load %load %loop %x %world) in \
              (%loop %arg %world0)",
        )
        .parse()
        .unwrap();
        let load = lambda_term_key(&optimise_lambda_term(load));
        assert!(load.starts_with("letrec %loop="));
        assert!(load.contains("let %load=(wasm.i32_load %address %world)"));
    }

    #[test]
    fn bracket_abstracts_lambda_and_recursive_bindings_to_ski() {
        let identity = lower_lambda_term_to_ski(LambdaTerm::Lambda {
            parameter: "%x".to_owned(),
            body: Box::new(LambdaTerm::Atom("%x".to_owned())),
        });
        assert_eq!(identity.to_string(), "I");

        let recursive =
            LambdaParser::new(b"letrec %loop = \\%world. (%loop %world) in (%loop %world0)")
                .parse()
                .unwrap();
        let recursive = LambdaTerm::Lambda {
            parameter: "%world0".to_owned(),
            body: Box::new(recursive),
        };
        let recursive = lower_lambda_term_to_ski(recursive);
        assert!(recursive.atoms().is_empty());
        assert!(
            recursive
                .to_string()
                .chars()
                .all(|character| matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' '))
        );
    }

    #[test]
    fn ski_lowering_keeps_strict_trapping_let_arguments() {
        let term = LambdaParser::new(b"let %unused = (wasm.i32_div_s %a %b) in wasm.unit")
            .parse()
            .unwrap();
        let term = LambdaTerm::Lambda {
            parameter: "%a".to_owned(),
            body: Box::new(LambdaTerm::Lambda {
                parameter: "%b".to_owned(),
                body: Box::new(term),
            }),
        };
        let ski = lower_lambda_term_to_ski(term).to_string();

        assert_eq!(ski.matches("wasm.i32_div_s").count(), 1);
        assert!(ski.contains("wasm.unit"));
        assert!(!ski.contains('%'));
    }

    #[test]
    fn lowers_complete_wasm_functions_to_ski_plus_primitives() {
        // (func (param i32) (result i32)) { local.get 0; i32.const 1; i32.add }
        let module = module_with_body(
            &[0x60, 1, 0x7f, 1, 0x7f],
            &[0, 0x20, 0, 0x41, 1, 0x6a, 0x0b],
        );
        let output = transpile_wasm_to_ski(&module).unwrap();
        let function = output
            .lines()
            .find(|line| line.starts_with("func "))
            .unwrap();

        assert!(output.starts_with("wasm-ski 0\n"));
        assert!(function.contains("wasm.i32_add"));
        assert!(function.contains('S'));
        assert!(!function.contains('\\'));
        assert!(!function.contains("let"));
        assert!(!function.contains('%'));
        assert_control_and_locals_are_lambda(&output);
    }
}
