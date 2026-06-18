use std::collections::BTreeSet;
use std::fmt;

const MAX_INLINE_CHURCH_NUMERAL: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    Var(String),
    Const(String),
    Prim(String),
    App(Box<Expr>, Box<Expr>),
    Lambda(String, Box<Expr>),
}

impl Expr {
    pub fn app(function: Expr, argument: Expr) -> Self {
        Self::App(Box::new(function), Box::new(argument))
    }

    pub fn app_many(function: Expr, arguments: impl IntoIterator<Item = Expr>) -> Self {
        arguments.into_iter().fold(function, Self::app)
    }

    pub fn free_vars(&self) -> BTreeSet<String> {
        match self {
            Self::Var(name) => BTreeSet::from([name.clone()]),
            Self::Const(_) | Self::Prim(_) => BTreeSet::new(),
            Self::App(function, argument) => {
                let mut names = function.free_vars();
                names.extend(argument.free_vars());
                names
            }
            Self::Lambda(parameter, body) => {
                let mut names = body.free_vars();
                names.remove(parameter);
                names
            }
        }
    }
}

impl fmt::Display for Expr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Var(name) | Self::Const(name) | Self::Prim(name) => formatter.write_str(name),
            Self::App(function, argument) => write!(formatter, "({function} {argument})"),
            Self::Lambda(parameter, body) => write!(formatter, "(\\{parameter}. {body})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ski {
    S,
    K,
    I,
    Atom(String),
    App(Box<Ski>, Box<Ski>),
}

impl Ski {
    pub fn app(function: Ski, argument: Ski) -> Self {
        Self::App(Box::new(function), Box::new(argument))
    }

    fn free_vars(&self) -> BTreeSet<String> {
        match self {
            Self::Atom(name) => BTreeSet::from([name.clone()]),
            Self::S | Self::K | Self::I => BTreeSet::new(),
            Self::App(function, argument) => {
                let mut names = function.free_vars();
                names.extend(argument.free_vars());
                names
            }
        }
    }

    fn atoms(&self) -> BTreeSet<String> {
        match self {
            Self::Atom(name) => BTreeSet::from([name.clone()]),
            Self::S | Self::K | Self::I => BTreeSet::new(),
            Self::App(function, argument) => {
                let mut names = function.atoms();
                names.extend(argument.atoms());
                names
            }
        }
    }
}

impl fmt::Display for Ski {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::S => formatter.write_str("S"),
            Self::K => formatter.write_str("K"),
            Self::I => formatter.write_str("I"),
            Self::Atom(name) => formatter.write_str(name),
            Self::App(function, argument) => write!(formatter, "({function} {argument})"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PureSkiError {
    message: String,
}

impl PureSkiError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for PureSkiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PureSkiError {}

pub fn compile_to_ski(expression: &Expr) -> Ski {
    match expression {
        Expr::Var(name) | Expr::Const(name) | Expr::Prim(name) => Ski::Atom(name.clone()),
        Expr::App(function, argument) => {
            Ski::app(compile_to_ski(function), compile_to_ski(argument))
        }
        Expr::Lambda(parameter, body) => abstract_var(parameter, compile_to_ski(body)),
    }
}

pub fn erase_atoms_to_pure_ski(ski: &Ski) -> Result<Ski, PureSkiError> {
    match ski {
        Ski::S | Ski::K | Ski::I => Ok(ski.clone()),
        Ski::App(function, argument) => Ok(Ski::app(
            erase_atoms_to_pure_ski(function)?,
            erase_atoms_to_pure_ski(argument)?,
        )),
        Ski::Atom(atom) => encode_atom(atom),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosedSki {
    pub abstracted_atoms: Vec<String>,
    pub term: Ski,
}

pub fn close_atoms_to_pure_ski(ski: &Ski) -> ClosedSki {
    let encoded = encode_known_atoms(ski);
    let abstracted_atoms = encoded.atoms().into_iter().collect::<Vec<_>>();
    let term = abstracted_atoms
        .iter()
        .rev()
        .fold(encoded, |body, atom| abstract_var(atom, body));

    ClosedSki {
        abstracted_atoms,
        term,
    }
}

fn encode_atom(atom: &str) -> Result<Ski, PureSkiError> {
    if atom.starts_with('%') {
        return Err(PureSkiError::new(format!(
            "free variable {atom} remained after abstraction"
        )));
    }

    try_encode_atom(atom)
        .ok_or_else(|| PureSkiError::new(format!("no pure SKI encoding for atom `{atom}`")))
}

fn encode_known_atoms(ski: &Ski) -> Ski {
    match ski {
        Ski::S | Ski::K | Ski::I => ski.clone(),
        Ski::Atom(atom) => try_encode_core_atom(atom)
            .or_else(|| try_encode_specialized_integer(atom))
            .unwrap_or_else(|| Ski::Atom(atom.clone())),
        Ski::App(function, argument) => {
            Ski::app(encode_known_atoms(function), encode_known_atoms(argument))
        }
    }
}

fn try_encode_atom(atom: &str) -> Option<Ski> {
    try_encode_core_atom(atom).or_else(|| {
        atom.parse::<usize>()
            .ok()
            .map(|value| compile_closed_lambda(church_numeral(value)))
    })
}

fn try_encode_core_atom(atom: &str) -> Option<Ski> {
    match atom {
        "+" => Some(compile_closed_lambda(church_add())),
        "*" => Some(compile_closed_lambda(church_mul())),
        "select" => Some(compile_closed_lambda(church_select())),
        "true" => Some(compile_closed_lambda(church_true())),
        "false" => Some(compile_closed_lambda(church_false())),
        _ => None,
    }
}

fn try_encode_specialized_integer(atom: &str) -> Option<Ski> {
    let literal = parse_integer_literal(atom)?;
    if !literal.negative && literal.fits_usize(MAX_INLINE_CHURCH_NUMERAL) {
        let value = literal.to_usize()?;
        return Some(compile_closed_lambda(church_numeral(value)));
    }

    Some(compile_closed_lambda(binary_integer(literal)))
}

fn compile_closed_lambda(expression: Expr) -> Ski {
    compile_to_ski(&expression)
}

fn var(name: &str) -> Expr {
    Expr::Var(format!("%{name}"))
}

fn app(function: Expr, argument: Expr) -> Expr {
    Expr::app(function, argument)
}

fn lambda(parameter: &str, body: Expr) -> Expr {
    Expr::Lambda(format!("%{parameter}"), Box::new(body))
}

fn church_true() -> Expr {
    lambda("t", lambda("f", var("t")))
}

fn church_false() -> Expr {
    lambda("t", lambda("f", var("f")))
}

fn church_numeral(value: usize) -> Expr {
    let mut body = var("x");
    for _ in 0..value {
        body = app(var("f"), body);
    }

    lambda("f", lambda("x", body))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IntegerLiteral {
    negative: bool,
    bits_lsb_first: Vec<bool>,
}

impl IntegerLiteral {
    fn fits_usize(&self, max: usize) -> bool {
        self.to_usize().is_some_and(|value| value <= max)
    }

    fn to_usize(&self) -> Option<usize> {
        let mut value = 0usize;

        for (index, bit) in self.bits_lsb_first.iter().enumerate() {
            if !bit {
                continue;
            }

            value = value.checked_add(1usize.checked_shl(index.try_into().ok()?)?)?;
        }

        Some(value)
    }
}

fn parse_integer_literal(atom: &str) -> Option<IntegerLiteral> {
    let (negative, digits) = atom
        .strip_prefix('-')
        .map(|digits| (true, digits))
        .unwrap_or((false, atom));

    if digits.is_empty() || !digits.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }

    Some(IntegerLiteral {
        negative,
        bits_lsb_first: decimal_digits_to_bits(digits),
    })
}

fn decimal_digits_to_bits(digits: &str) -> Vec<bool> {
    let mut decimal = digits.bytes().map(|byte| byte - b'0').collect::<Vec<_>>();
    let mut bits = Vec::new();

    while decimal.iter().any(|digit| *digit != 0) {
        let mut carry = 0u8;
        for digit in &mut decimal {
            let value = carry * 10 + *digit;
            *digit = value / 2;
            carry = value % 2;
        }
        bits.push(carry == 1);

        let leading_zeroes = decimal
            .iter()
            .position(|digit| *digit != 0)
            .unwrap_or(decimal.len());
        decimal.drain(..leading_zeroes);
    }

    if bits.is_empty() {
        bits.push(false);
    }

    bits
}

fn binary_integer(literal: IntegerLiteral) -> Expr {
    let sign = if literal.negative { "neg" } else { "pos" };

    lambda(
        "neg",
        lambda("pos", app(var(sign), binary_bits(literal.bits_lsb_first))),
    )
}

fn binary_bits(bits_lsb_first: Vec<bool>) -> Expr {
    let body = bits_lsb_first
        .into_iter()
        .rev()
        .fold(var("nil"), |tail, bit| {
            app(if bit { var("one") } else { var("zero") }, tail)
        });

    lambda("zero", lambda("one", lambda("nil", body)))
}

fn church_add() -> Expr {
    lambda(
        "m",
        lambda(
            "n",
            lambda(
                "f",
                lambda(
                    "x",
                    app(
                        app(var("m"), var("f")),
                        app(app(var("n"), var("f")), var("x")),
                    ),
                ),
            ),
        ),
    )
}

fn church_mul() -> Expr {
    lambda(
        "m",
        lambda("n", lambda("f", app(var("m"), app(var("n"), var("f"))))),
    )
}

fn church_select() -> Expr {
    lambda(
        "condition",
        lambda(
            "if_true",
            lambda(
                "if_false",
                app(app(var("condition"), var("if_true")), var("if_false")),
            ),
        ),
    )
}

fn abstract_var(parameter: &str, body: Ski) -> Ski {
    if body == Ski::Atom(parameter.to_owned()) {
        return Ski::I;
    }

    if !body.free_vars().contains(parameter) {
        return Ski::app(Ski::K, body);
    }

    match body {
        Ski::App(function, argument) => Ski::app(
            Ski::app(Ski::S, abstract_var(parameter, *function)),
            abstract_var(parameter, *argument),
        ),
        other => Ski::app(Ski::K, other),
    }
}

#[cfg(test)]
mod tests {
    use super::{Expr, close_atoms_to_pure_ski, compile_to_ski, erase_atoms_to_pure_ski};

    #[test]
    fn compiles_identity() {
        let expression = Expr::Lambda("%x".into(), Box::new(Expr::Var("%x".into())));

        assert_eq!(compile_to_ski(&expression).to_string(), "I");
    }

    #[test]
    fn compiles_constant_function() {
        let expression = Expr::Lambda("%x".into(), Box::new(Expr::Const("7".into())));

        assert_eq!(compile_to_ski(&expression).to_string(), "(K 7)");
    }

    #[test]
    fn erases_church_numeral_atom_to_pure_ski() {
        let ski = erase_atoms_to_pure_ski(&compile_to_ski(&Expr::Const("2".into()))).unwrap();
        let output = ski.to_string();

        assert!(!output.contains('2'));
        assert!(
            output
                .chars()
                .all(|character| { matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' ') })
        );
    }

    #[test]
    fn rejects_unencoded_atoms_in_pure_ski() {
        let error = erase_atoms_to_pure_ski(&compile_to_ski(&Expr::Prim("load".into())))
            .unwrap_err()
            .to_string();

        assert!(error.contains("load"));
    }

    #[test]
    fn closes_unencoded_atoms_by_abstracting_them() {
        let ski = compile_to_ski(&Expr::app(
            Expr::Prim("load".into()),
            Expr::Const("@memory".into()),
        ));
        let closed = close_atoms_to_pure_ski(&ski);
        let output = closed.term.to_string();

        assert_eq!(closed.abstracted_atoms, ["@memory", "load"]);
        assert!(
            output
                .chars()
                .all(|character| { matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' ') })
        );
    }

    #[test]
    fn specializes_large_integer_atoms_as_compact_binary_data() {
        let closed = close_atoms_to_pure_ski(&compile_to_ski(&Expr::Const("4294967295".into())));
        let output = closed.term.to_string();

        assert!(closed.abstracted_atoms.is_empty());
        assert!(!output.contains("4294967295"));
        assert!(output.len() < 100_000);
        assert!(
            output
                .chars()
                .all(|character| { matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' ') })
        );
    }
}
