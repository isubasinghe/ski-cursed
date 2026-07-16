//! Minimal S/K/I term representation used by the Wasm lambda lowering.

use std::fmt;
use std::sync::OnceLock;

#[cfg(test)]
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ski {
    S,
    K,
    I,
    Atom(String),
    App(Box<Ski>, Box<Ski>),
}

impl Ski {
    pub(crate) fn app(function: Ski, argument: Ski) -> Self {
        Self::App(Box::new(function), Box::new(argument))
    }

    #[cfg(test)]
    pub(crate) fn atoms(&self) -> BTreeSet<String> {
        match self {
            Self::Atom(name) => BTreeSet::from([name.clone()]),
            Self::S | Self::K | Self::I => BTreeSet::new(),
            Self::App(function, argument) => {
                let mut atoms = function.atoms();
                atoms.extend(argument.atoms());
                atoms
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

pub(crate) fn abstract_var(parameter: &str, body: Ski) -> Ski {
    let (term, contains) = abstract_rec(parameter, body);
    if contains {
        term
    } else {
        Ski::app(Ski::K, term)
    }
}

/// Call-by-value fixed point (Z), closed into S/K/I. `letrec` cannot use Y
/// under the strict evaluation needed to preserve Wasm traps and effects.
pub(crate) fn cbv_fixpoint_ski() -> &'static Ski {
    static FIXPOINT: OnceLock<Ski> = OnceLock::new();
    FIXPOINT.get_or_init(|| {
        let variable = |name: &str| Ski::Atom(format!("%{name}"));
        let lambda = |parameter: &str, body| abstract_var(&format!("%{parameter}"), body);
        let half = || {
            lambda(
                "x",
                Ski::app(
                    variable("f"),
                    lambda(
                        "v",
                        Ski::app(Ski::app(variable("x"), variable("x")), variable("v")),
                    ),
                ),
            )
        };
        lambda("f", Ski::app(half(), half()))
    })
}

/// One-pass bracket abstraction. The boolean records whether `parameter`
/// occurred below the node, avoiding repeated free-variable traversals.
fn abstract_rec(parameter: &str, body: Ski) -> (Ski, bool) {
    match body {
        Ski::Atom(name) if name == parameter => (Ski::I, true),
        Ski::Atom(_) | Ski::S | Ski::K | Ski::I => (body, false),
        Ski::App(function, argument) => {
            let (function, in_function) = abstract_rec(parameter, *function);
            let (argument, in_argument) = abstract_rec(parameter, *argument);
            if !in_function && !in_argument {
                return (Ski::app(function, argument), false);
            }
            let left = if in_function {
                function
            } else {
                Ski::app(Ski::K, function)
            };
            let right = if in_argument {
                argument
            } else {
                Ski::app(Ski::K, argument)
            };
            (Ski::app(Ski::app(Ski::S, left), right), true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Ski, abstract_var, cbv_fixpoint_ski};

    #[test]
    fn bracket_abstracts_identity_and_constant() {
        assert_eq!(abstract_var("%x", Ski::Atom("%x".into())), Ski::I);
        assert_eq!(
            abstract_var("%x", Ski::Atom("value".into())),
            Ski::app(Ski::K, Ski::Atom("value".into()))
        );
    }

    #[test]
    fn cbv_fixpoint_is_closed_ski() {
        let output = cbv_fixpoint_ski().to_string();
        assert!(!output.contains('%'));
        assert!(
            output
                .chars()
                .all(|character| matches!(character, 'S' | 'K' | 'I' | '(' | ')' | ' '))
        );
    }
}
