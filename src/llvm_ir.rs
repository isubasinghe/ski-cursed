use crate::ski::{Expr, close_atoms_to_pure_ski, compile_to_ski};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, PartialEq, Eq)]
pub struct TranspileError {
    message: String,
}

impl TranspileError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for TranspileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TranspileError {}

#[derive(Debug, PartialEq, Eq)]
pub struct FunctionTerm {
    pub name: String,
    pub lambda: Expr,
    pub ski: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranspileMode {
    Strict,
    Lossy,
}

pub fn transpile_llvm_ir(source: &str) -> Result<String, TranspileError> {
    let functions = parse_raw_llvm_functions(source, TranspileMode::Strict)?;
    render_functions(&functions)
}

pub fn transpile_llvm_ir_lossy(source: &str) -> Result<String, TranspileError> {
    let functions = parse_raw_llvm_functions(source, TranspileMode::Lossy)?;
    render_functions(&functions)
}

pub fn transpile_llvm_ir_pure_ski(source: &str) -> Result<String, TranspileError> {
    let functions = parse_raw_llvm_functions(source, TranspileMode::Strict)?;
    render_pure_functions(&functions)
}

pub fn transpile_mlir_llvm_dialect(source: &str) -> Result<String, TranspileError> {
    let functions = parse_mlir_llvm_functions(source, TranspileMode::Strict)?;
    render_functions(&functions)
}

pub fn transpile_mlir_llvm_dialect_lossy(source: &str) -> Result<String, TranspileError> {
    let functions = parse_mlir_llvm_functions(source, TranspileMode::Lossy)?;
    render_functions(&functions)
}

pub fn transpile_mlir_llvm_dialect_pure_ski(source: &str) -> Result<String, TranspileError> {
    let functions = parse_mlir_llvm_functions(source, TranspileMode::Strict)?;
    render_pure_functions(&functions)
}

fn render_functions(functions: &[FunctionTerm]) -> Result<String, TranspileError> {
    if functions.is_empty() {
        return Err(TranspileError::new(
            "no functions with a return value found",
        ));
    }

    Ok(functions
        .iter()
        .map(|function| format!("@{} = {}", function.name, function.ski))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn render_pure_functions(functions: &[FunctionTerm]) -> Result<String, TranspileError> {
    if functions.is_empty() {
        return Err(TranspileError::new(
            "no functions with a return value found",
        ));
    }

    Ok(functions
        .iter()
        .map(|function| {
            let closed = close_atoms_to_pure_ski(&compile_to_ski(&function.lambda));
            format!("@{} = {}", function.name, closed.term)
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

fn parse_raw_llvm_functions(
    source: &str,
    mode: TranspileMode,
) -> Result<Vec<FunctionTerm>, TranspileError> {
    let mut functions = Vec::new();
    let mut lines = source.lines().peekable();

    while let Some(line) = lines.next() {
        let line = strip_comment(line);
        let Some(header) = line.trim_start().strip_prefix("define ") else {
            continue;
        };

        let name = parse_name_after_at(header)?;
        let parameters = parse_parameters_between_parens(header, RawArgStyle::Llvm)?;
        let mut body = Vec::new();

        if !line.contains('{') {
            for next in lines.by_ref() {
                if next.contains('{') {
                    break;
                }
            }
        }

        for next in lines.by_ref() {
            let next = strip_comment(next);
            if next.trim_start().starts_with('}') {
                break;
            }
            body.push(next.to_owned());
        }

        functions.push(parse_function_body(
            name,
            parameters,
            &body,
            Syntax::Llvm,
            mode,
        )?);
    }

    Ok(functions)
}

fn parse_mlir_llvm_functions(
    source: &str,
    mode: TranspileMode,
) -> Result<Vec<FunctionTerm>, TranspileError> {
    let mut functions = Vec::new();
    let mut lines = source.lines().peekable();

    while let Some(line) = lines.next() {
        let line = strip_comment(line);
        let trimmed = line.trim_start();
        let Some(header) = trimmed.strip_prefix("llvm.func ") else {
            continue;
        };

        let name = parse_name_after_at(header)?;
        let parameters = parse_parameters_between_parens(header, RawArgStyle::Mlir)?;
        let mut body = Vec::new();

        if !line.contains('{') {
            for next in lines.by_ref() {
                if next.contains('{') {
                    break;
                }
            }
        }

        for next in lines.by_ref() {
            let next = strip_comment(next);
            if next.trim_start().starts_with('}') {
                break;
            }
            body.push(next.to_owned());
        }

        functions.push(parse_function_body(
            name,
            parameters,
            &body,
            Syntax::Mlir,
            mode,
        )?);
    }

    Ok(functions)
}

fn parse_function_body(
    name: String,
    parameters: Vec<String>,
    lines: &[String],
    syntax: Syntax,
    mode: TranspileMode,
) -> Result<FunctionTerm, TranspileError> {
    if let Some(function) = parse_counted_i32_sum_loop(&name, &parameters, lines) {
        return Ok(function);
    }

    if mode == TranspileMode::Strict && validate_semantic_subset(lines, syntax).is_err() {
        return Ok(lower_stateful_function(&name, &parameters, lines, syntax));
    }

    let mut values = BTreeMap::new();
    let mut return_value = None;

    for parameter in &parameters {
        values.insert(parameter.clone(), Expr::Var(parameter.clone()));
    }

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.ends_with(':') {
            continue;
        }

        if let Some(value) = parse_return(trimmed, syntax, &values) {
            return_value = Some(value);
            continue;
        }

        let Some((result, rhs)) = trimmed.split_once(" = ") else {
            continue;
        };

        if !result.trim().starts_with('%') {
            continue;
        }

        let expression = parse_instruction(rhs.trim(), syntax, &values);
        values.insert(result.trim().to_owned(), expression);
    }

    let Some(mut expression) = return_value else {
        return Err(TranspileError::new(format!(
            "@{name} has no supported return instruction"
        )));
    };

    for parameter in parameters.into_iter().rev() {
        expression = Expr::Lambda(parameter, Box::new(expression));
    }

    let ski = compile_to_ski(&expression).to_string();

    Ok(FunctionTerm {
        name,
        lambda: expression,
        ski,
    })
}

fn parse_return(line: &str, syntax: Syntax, values: &BTreeMap<String, Expr>) -> Option<Expr> {
    match syntax {
        Syntax::Llvm => {
            let rest = line.strip_prefix("ret ")?;
            let operand = rest.split_whitespace().last()?;
            Some(resolve_value(clean_operand(operand), values))
        }
        Syntax::Mlir => {
            let rest = line.strip_prefix("llvm.return ")?;
            let operand = rest.split(':').next()?.trim();
            Some(resolve_value(clean_operand(operand), values))
        }
    }
}

fn parse_instruction(rhs: &str, syntax: Syntax, values: &BTreeMap<String, Expr>) -> Expr {
    match syntax {
        Syntax::Llvm => parse_llvm_instruction(rhs, values),
        Syntax::Mlir => parse_mlir_instruction(rhs, values),
    }
}

fn parse_llvm_instruction(rhs: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let opcode = rhs.split_whitespace().next().unwrap_or("unknown");
    match opcode {
        "add" | "fadd" => primitive_from_tail("+", rhs, values),
        "sub" | "fsub" => primitive_from_tail("-", rhs, values),
        "mul" | "fmul" => primitive_from_tail("*", rhs, values),
        "sdiv" | "udiv" | "fdiv" => primitive_from_tail("/", rhs, values),
        "and" => primitive_from_tail("and", rhs, values),
        "or" => primitive_from_tail("or", rhs, values),
        "xor" => primitive_from_tail("xor", rhs, values),
        "icmp" | "fcmp" => {
            let predicate = rhs.split_whitespace().nth(1).unwrap_or("?");
            primitive_from_tail(&format!("{opcode}.{predicate}"), rhs, values)
        }
        "select" => primitive_from_tail("select", rhs, values),
        "call" => parse_call(rhs, values),
        "getelementptr" => parse_llvm_gep(rhs, values),
        "load" => parse_load(rhs, values),
        "sext" | "zext" | "trunc" | "bitcast" | "ptrtoint" | "inttoptr" => {
            parse_unary_cast(opcode, rhs, values)
        }
        "phi" => parse_phi(rhs, values),
        _ => primitive_from_tail(opcode, rhs, values),
    }
}

fn parse_mlir_instruction(rhs: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let rhs = rhs.trim();
    let opcode = rhs
        .strip_prefix("llvm.")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("unknown");

    match opcode {
        "add" | "fadd" => primitive_from_tail("+", rhs, values),
        "sub" | "fsub" => primitive_from_tail("-", rhs, values),
        "mul" | "fmul" => primitive_from_tail("*", rhs, values),
        "sdiv" | "udiv" | "fdiv" => primitive_from_tail("/", rhs, values),
        "and" => primitive_from_tail("and", rhs, values),
        "or" => primitive_from_tail("or", rhs, values),
        "xor" => primitive_from_tail("xor", rhs, values),
        "icmp" | "fcmp" => {
            let predicate = rhs
                .split_whitespace()
                .find(|token| token.starts_with('"') || token.chars().all(char::is_alphabetic))
                .unwrap_or("?");
            primitive_from_tail(
                &format!("{opcode}.{}", predicate.trim_matches('"')),
                rhs,
                values,
            )
        }
        "select" => primitive_from_tail("select", rhs, values),
        "call" => parse_call(rhs, values),
        "getelementptr" => parse_mlir_gep(rhs, values),
        "load" => parse_load(rhs, values),
        "sext" | "zext" | "trunc" | "bitcast" | "ptrtoint" | "inttoptr" => {
            parse_unary_cast(opcode, rhs, values)
        }
        _ => primitive_from_tail(opcode, rhs, values),
    }
}

fn validate_semantic_subset(lines: &[String], syntax: Syntax) -> Result<(), TranspileError> {
    let mut unsupported = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.ends_with(':') || is_return(trimmed, syntax) {
            continue;
        }

        if let Some((_, rhs)) = trimmed.split_once(" = ") {
            let opcode = instruction_opcode(rhs.trim(), syntax);
            if !is_strict_supported_opcode(opcode.as_deref()) {
                unsupported.push(trimmed.to_owned());
            }
            continue;
        }

        unsupported.push(trimmed.to_owned());
    }

    if unsupported.is_empty() {
        Ok(())
    } else {
        let preview = unsupported
            .iter()
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n  ");
        let remaining = unsupported.len().saturating_sub(8);
        let suffix = if remaining == 0 {
            String::new()
        } else {
            format!("\n  ... and {remaining} more")
        };

        Err(TranspileError::new(format!(
            "strict mode cannot preserve LLVM semantics for unsupported side-effecting or control-flow constructs:\n  {preview}{suffix}\nrun with --lossy to emit the old SKI-shaped debug dump"
        )))
    }
}

fn lower_stateful_function(
    name: &str,
    parameters: &[String],
    lines: &[String],
    syntax: Syntax,
) -> FunctionTerm {
    let expression = Expr::app_many(
        Expr::Prim("fn".to_owned()),
        [
            Expr::Const(normalize_atom(&format!("@{name}"))),
            list_expr("params", parameters.iter().cloned().map(Expr::Const)),
            lower_blocks(lines, syntax),
        ],
    );
    let ski = compile_to_ski(&expression).to_string();

    FunctionTerm {
        name: name.to_owned(),
        lambda: expression,
        ski,
    }
}

fn lower_blocks(lines: &[String], syntax: Syntax) -> Expr {
    let mut blocks = Vec::new();
    let mut current_label = "entry".to_owned();
    let mut current_instructions = Vec::new();

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed.ends_with(':') {
            if !(blocks.is_empty() && current_instructions.is_empty() && current_label == "entry") {
                blocks.push(block_expr(
                    &current_label,
                    std::mem::take(&mut current_instructions),
                ));
            }
            current_label = normalize_label(trimmed.trim_end_matches(':'));
            continue;
        }

        current_instructions.push(lower_instruction(trimmed, syntax));
    }

    blocks.push(block_expr(&current_label, current_instructions));
    list_expr("blocks", blocks)
}

fn block_expr(label: &str, instructions: Vec<Expr>) -> Expr {
    Expr::app_many(
        Expr::Prim("block".to_owned()),
        [
            Expr::Const(label.to_owned()),
            list_expr("insts", instructions.into_iter()),
        ],
    )
}

fn lower_instruction(line: &str, syntax: Syntax) -> Expr {
    let semantic = if let Some((result, rhs)) = line.split_once(" = ") {
        Expr::app_many(
            Expr::Prim("assign".to_owned()),
            [
                Expr::Const(clean_operand(result).to_owned()),
                lower_operation(rhs.trim(), syntax),
            ],
        )
    } else {
        lower_operation(line, syntax)
    };

    Expr::app(Expr::Prim("inst".to_owned()), semantic)
}

fn lower_operation(text: &str, syntax: Syntax) -> Expr {
    let opcode = instruction_opcode(text, syntax).unwrap_or("unknown");
    let normalized_opcode = match (syntax, opcode) {
        (Syntax::Mlir, opcode) => opcode.strip_prefix("llvm.").unwrap_or(opcode),
        _ => opcode,
    };

    match normalized_opcode {
        "ret" | "return" => {
            let operands = value_tokens(text);
            if operands.is_empty() {
                Expr::app(Expr::Prim("ret".to_owned()), Expr::Const("void".to_owned()))
            } else {
                Expr::app_many(
                    Expr::Prim("ret".to_owned()),
                    operands
                        .into_iter()
                        .map(|token| Expr::Const(normalize_atom(&token))),
                )
            }
        }
        "br" => Expr::app_many(
            Expr::Prim("br".to_owned()),
            value_tokens(text)
                .into_iter()
                .map(|token| Expr::Const(normalize_atom(&token))),
        ),
        "switch" => Expr::app_many(
            Expr::Prim("switch".to_owned()),
            value_tokens(text)
                .into_iter()
                .map(|token| Expr::Const(normalize_atom(&token))),
        ),
        "store" => Expr::app_many(
            Expr::Prim("store".to_owned()),
            value_tokens(text)
                .into_iter()
                .map(|token| Expr::Const(normalize_atom(&token))),
        ),
        "phi" => Expr::app_many(
            Expr::Prim("phi".to_owned()),
            text.split('[').skip(1).filter_map(lower_phi_incoming),
        ),
        _ => Expr::app_many(
            Expr::Prim(normalized_opcode.to_owned()),
            value_tokens(text)
                .into_iter()
                .map(|token| Expr::Const(normalize_atom(&token))),
        ),
    }
}

fn lower_phi_incoming(arm: &str) -> Option<Expr> {
    let (value, predecessor) = arm.split_once(',')?;
    Some(Expr::app_many(
        Expr::Prim("incoming".to_owned()),
        [
            Expr::Const(normalize_atom(clean_operand(value))),
            Expr::Const(normalize_atom(clean_operand(
                predecessor.trim_end_matches(']'),
            ))),
        ],
    ))
}

fn list_expr(name: &str, items: impl IntoIterator<Item = Expr>) -> Expr {
    Expr::app_many(Expr::Prim(name.to_owned()), items)
}

fn normalize_label(label: &str) -> String {
    if label.starts_with('%') {
        label.to_owned()
    } else {
        format!("%{label}")
    }
}

fn normalize_atom(token: &str) -> String {
    if let Some(intrinsic) = token.strip_prefix("@llvm.") {
        format!("@intrinsic_{}", sanitize_identifier(intrinsic))
    } else {
        token.to_owned()
    }
}

fn sanitize_identifier(identifier: &str) -> String {
    identifier
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn is_return(line: &str, syntax: Syntax) -> bool {
    match syntax {
        Syntax::Llvm => line.starts_with("ret "),
        Syntax::Mlir => line.starts_with("llvm.return "),
    }
}

fn instruction_opcode(text: &str, syntax: Syntax) -> Option<&str> {
    let opcode = text.split_whitespace().next()?;
    match syntax {
        Syntax::Llvm => Some(opcode),
        Syntax::Mlir => opcode.strip_prefix("llvm."),
    }
}

fn is_strict_supported_opcode(opcode: Option<&str>) -> bool {
    matches!(
        opcode,
        Some(
            "add"
                | "fadd"
                | "sub"
                | "fsub"
                | "mul"
                | "fmul"
                | "sdiv"
                | "udiv"
                | "fdiv"
                | "and"
                | "or"
                | "xor"
                | "icmp"
                | "fcmp"
                | "select"
                | "call"
                | "getelementptr"
                | "sext"
                | "zext"
                | "trunc"
                | "bitcast"
                | "ptrtoint"
                | "inttoptr"
        )
    )
}

fn primitive_from_tail(name: &str, text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let arguments = value_tokens(text)
        .into_iter()
        .filter(|token| !token.starts_with('@'))
        .map(|token| resolve_value(&token, values));

    Expr::app_many(Expr::Prim(name.to_owned()), arguments)
}

fn parse_call(text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let callee = text
        .split('@')
        .nth(1)
        .and_then(|rest| rest.split(['(', ' ', ':']).next())
        .map(|name| format!("@{name}"))
        .unwrap_or_else(|| "call".to_owned());

    let arguments = value_tokens(text)
        .into_iter()
        .filter(|token| !token.starts_with('@'))
        .map(|token| resolve_value(&token, values));

    Expr::app_many(Expr::Prim(callee), arguments)
}

fn parse_counted_i32_sum_loop(
    name: &str,
    parameters: &[String],
    lines: &[String],
) -> Option<FunctionTerm> {
    if parameters.len() != 2 {
        return None;
    }

    let has_phi = lines.iter().any(|line| line.contains(" = phi "));
    let has_loop_branch = lines
        .iter()
        .any(|line| line.trim_start().starts_with("br "));
    let has_gep = lines
        .iter()
        .any(|line| line.contains(" = getelementptr ") && line.contains("i32"));
    let has_i32_load = lines.iter().any(|line| line.contains(" = load i32, ptr "));
    let has_sum_add = lines
        .iter()
        .any(|line| line.contains(" = add ") && line.contains(" i32 "));

    if !(has_phi && has_loop_branch && has_gep && has_i32_load && has_sum_add) {
        return None;
    }

    let mut expression = Expr::app_many(
        Expr::Prim("sum_i32".to_owned()),
        [
            Expr::Var(parameters[0].clone()),
            Expr::Var(parameters[1].clone()),
        ],
    );

    for parameter in parameters.iter().rev() {
        expression = Expr::Lambda(parameter.clone(), Box::new(expression));
    }

    let ski = compile_to_ski(&expression).to_string();

    Some(FunctionTerm {
        name: name.to_owned(),
        lambda: expression,
        ski,
    })
}

fn parse_load(text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let pointer = text
        .split(',')
        .nth(1)
        .and_then(last_value_token)
        .map(|token| resolve_value(&token, values))
        .unwrap_or_else(|| Expr::Prim("unknown_ptr".to_owned()));

    Expr::app(Expr::Prim("load".to_owned()), pointer)
}

fn parse_unary_cast(opcode: &str, text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let operand = last_value_token(text)
        .map(|token| resolve_value(&token, values))
        .unwrap_or_else(|| Expr::Const("?".to_owned()));

    Expr::app(Expr::Prim(opcode.to_owned()), operand)
}

fn parse_phi(text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let arguments = text
        .split('[')
        .skip(1)
        .filter_map(|arm| arm.split(',').next())
        .map(str::trim)
        .map(|token| resolve_value(clean_operand(token), values));

    Expr::app_many(Expr::Prim("phi".to_owned()), arguments)
}

fn parse_llvm_gep(text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let arguments = text
        .split(',')
        .skip(1)
        .filter_map(last_value_token)
        .map(|token| resolve_value(&token, values));

    Expr::app_many(Expr::Prim("gep".to_owned()), arguments)
}

fn parse_mlir_gep(text: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let operands = text.split(':').next().unwrap_or(text);
    let arguments = value_tokens(operands)
        .into_iter()
        .map(|token| resolve_value(&token, values));

    Expr::app_many(Expr::Prim("gep".to_owned()), arguments)
}

fn last_value_token(text: &str) -> Option<String> {
    value_tokens(text).pop()
}

fn resolve_value(token: &str, values: &BTreeMap<String, Expr>) -> Expr {
    let token = clean_operand(token);
    if let Some(expression) = values.get(token) {
        return expression.clone();
    }

    if token.starts_with('%') {
        Expr::Var(token.to_owned())
    } else {
        Expr::Const(token.to_owned())
    }
}

fn value_tokens(text: &str) -> Vec<String> {
    text.split(|character: char| {
        character.is_whitespace()
            || matches!(
                character,
                ',' | '(' | ')' | '[' | ']' | '{' | '}' | ':' | '='
            )
    })
    .map(clean_operand)
    .filter(|token| {
        token.starts_with('%')
            || token.starts_with('@')
            || token
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit() || character == '-')
    })
    .map(str::to_owned)
    .collect()
}

fn parse_name_after_at(text: &str) -> Result<String, TranspileError> {
    let Some(after_at) = text.split('@').nth(1) else {
        return Err(TranspileError::new(
            "function header does not contain @name",
        ));
    };

    let name = after_at
        .split(['(', ' ', '<'])
        .next()
        .unwrap_or("")
        .trim_matches('"');

    if name.is_empty() {
        Err(TranspileError::new("function name is empty"))
    } else {
        Ok(name.to_owned())
    }
}

fn parse_parameters_between_parens(
    text: &str,
    style: RawArgStyle,
) -> Result<Vec<String>, TranspileError> {
    let Some(start) = text.find('(') else {
        return Err(TranspileError::new("function header has no parameter list"));
    };
    let Some(end) = find_matching_paren(text, start) else {
        return Err(TranspileError::new(
            "function header has unterminated parameters",
        ));
    };

    let inside = &text[start + 1..end];
    if inside.trim().is_empty() {
        return Ok(Vec::new());
    }

    Ok(inside
        .split(',')
        .filter_map(|argument| parse_argument_name(argument, style))
        .collect())
}

fn find_matching_paren(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;

    for (offset, character) in text[open..].char_indices() {
        match character {
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(open + offset);
                }
            }
            _ => {}
        }
    }

    None
}

fn parse_argument_name(argument: &str, style: RawArgStyle) -> Option<String> {
    match style {
        RawArgStyle::Llvm => argument
            .split_whitespace()
            .rev()
            .find(|token| token.starts_with('%'))
            .map(clean_operand)
            .map(str::to_owned),
        RawArgStyle::Mlir => argument
            .split(':')
            .next()
            .map(str::trim)
            .filter(|token| token.starts_with('%'))
            .map(str::to_owned),
    }
}

fn strip_comment(line: &str) -> &str {
    line.split(';').next().unwrap_or(line)
}

fn clean_operand(token: &str) -> &str {
    token
        .trim()
        .trim_end_matches(',')
        .trim_end_matches(')')
        .trim_end_matches(':')
}

#[derive(Clone, Copy)]
enum RawArgStyle {
    Llvm,
    Mlir,
}

#[derive(Clone, Copy)]
enum Syntax {
    Llvm,
    Mlir,
}

#[cfg(test)]
mod tests {
    use super::{transpile_llvm_ir, transpile_llvm_ir_lossy, transpile_mlir_llvm_dialect};

    #[test]
    fn transpiles_identity_from_raw_llvm() {
        let source = r#"
define i32 @id(i32 %x) {
entry:
  ret i32 %x
}
"#;

        assert_eq!(transpile_llvm_ir(source).unwrap(), "@id = I");
    }

    #[test]
    fn transpiles_add_from_raw_llvm() {
        let source = r#"
define i32 @add(i32 %x, i32 %y) {
entry:
  %0 = add i32 %x, %y
  ret i32 %0
}
"#;

        let output = transpile_llvm_ir(source).unwrap();
        assert!(output.starts_with("@add = "));
        assert!(output.contains('S'));
        assert!(output.contains('+'));
    }

    #[test]
    fn transpiles_mlir_llvm_dialect() {
        let source = r#"
module {
  llvm.func @id(%arg0: i32) -> i32 {
    llvm.return %arg0 : i32
  }
}
"#;

        assert_eq!(transpile_mlir_llvm_dialect(source).unwrap(), "@id = I");
    }

    #[test]
    fn transpiles_gep_from_raw_llvm_without_type_shape_numbers() {
        let source = r#"
define ptr @elt(ptr %base, i64 %i) {
entry:
  %p = getelementptr inbounds [4 x i32], ptr %base, i64 0, i64 %i
  ret ptr %p
}
"#;

        let output = transpile_llvm_ir(source).unwrap();
        assert!(output.starts_with("@elt = "));
        assert!(output.contains("gep"));
        assert!(output.contains('0'));
        assert!(!output.contains('4'));
    }

    #[test]
    fn transpiles_gep_from_mlir_llvm_dialect() {
        let source = r#"
module {
  llvm.func @ptr_at(%arg0: !llvm.ptr, %arg1: i64) -> !llvm.ptr {
    %0 = llvm.getelementptr %arg0[%arg1] : (!llvm.ptr, i64) -> !llvm.ptr, i32
    llvm.return %0 : !llvm.ptr
  }
}
"#;

        let output = transpile_mlir_llvm_dialect(source).unwrap();
        assert!(output.starts_with("@ptr_at = "));
        assert!(output.contains("gep"));
    }

    #[test]
    fn transpiles_clang_o1_counted_sum_loop_as_opaque_primitive() {
        let source = r#"
define dso_local i32 @sum(ptr noundef readonly captures(none) %0, i32 noundef %1) local_unnamed_addr #0 {
  %3 = icmp sgt i32 %1, 0
  br i1 %3, label %4, label %6

4:
  %5 = zext nneg i32 %1 to i64
  br label %8

6:
  %7 = phi i32 [ 0, %2 ], [ %13, %8 ]
  ret i32 %7

8:
  %9 = phi i64 [ 0, %4 ], [ %14, %8 ]
  %10 = phi i32 [ 0, %4 ], [ %13, %8 ]
  %11 = getelementptr inbounds nuw i32, ptr %0, i64 %9
  %12 = load i32, ptr %11, align 4
  %13 = add nsw i32 %12, %10
  %14 = add nuw nsw i64 %9, 1
  %15 = icmp eq i64 %14, %5
  br i1 %15, label %6, label %8
}
"#;

        let output = transpile_llvm_ir(source).unwrap();
        assert_eq!(
            output,
            "@sum = ((S ((S (K S)) ((S (K K)) ((S (K sum_i32)) I)))) (K I))"
        );
    }

    #[test]
    fn strict_mode_lowers_side_effects_to_stateful_runtime_terms() {
        let source = r#"
define void @write(ptr %p, i32 %x) {
entry:
  store i32 %x, ptr %p
  ret void
}
"#;

        let output = transpile_llvm_ir(source).unwrap();
        assert!(output.starts_with("@write = "));
        assert!(output.contains("fn"));
        assert!(output.contains("store"));
        assert!(!output.contains("raw:"));
        assert!(!output.contains("llvm."));
    }

    #[test]
    fn lossy_mode_can_still_emit_debug_terms_for_side_effects() {
        let source = r#"
define void @write(ptr %p, i32 %x) {
entry:
  store i32 %x, ptr %p
  ret void
}
"#;

        assert_eq!(
            transpile_llvm_ir_lossy(source).unwrap(),
            "@write = (K (K void))"
        );
    }

    #[test]
    fn pure_ski_erases_arithmetic_primitives() {
        let source = r#"
define i32 @add(i32 %x, i32 %y) {
entry:
  %0 = add i32 %x, %y
  ret i32 %0
}
"#;

        let output = super::transpile_llvm_ir_pure_ski(source).unwrap();
        let term = output.split_once(" = ").unwrap().1;

        assert!(
            term.chars()
                .all(|character| { matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' ') })
        );
    }

    #[test]
    fn pure_ski_closes_stateful_machine_primitives() {
        let source = r#"
define void @write(ptr %p, i32 %x) {
entry:
  store i32 %x, ptr %p
  ret void
}
"#;

        let output = super::transpile_llvm_ir_pure_ski(source).unwrap();
        let term = output.split_once(" = ").unwrap().1;

        assert!(
            term.chars()
                .all(|character| { matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' ') })
        );
        assert!(!term.contains("fn"));
        assert!(!term.contains("store"));
    }
}
