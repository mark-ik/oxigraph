//! What `=` compares, to find equal terms without comparing each one with all the others

use crate::dataset::ExpressionTerm;
use crate::error::QueryEvaluationError;
use crate::eval::InternalTuple;
use crate::expression::{CustomFunctionRegistry, ExpressionEvaluator};
use spargebra::vocab::sparql;
use sparopt::algebra::{Expression, QueryExpression};

pub(crate) type ValueEvaluator<'a, T> =
    ExpressionEvaluator<'a, InternalTuple<T>, ValueHash, QueryEvaluationError>;

/// A value index is only a candidate filter. Evaluate the original
/// condition as well, including type promotion, unbound terms and errors.
pub(crate) fn value_pair<'a>(
    left: &QueryExpression,
    right: &QueryExpression,
    expression: &'a Expression,
    functions: &CustomFunctionRegistry,
) -> Option<(&'a Expression, &'a Expression, bool)> {
    let Expression::FunctionCall(name, args) = expression else {
        return None;
    };
    if *name != sparql::EQUALS && *name != sparql::SAME_TERM {
        return None;
    }
    let [a, b] = args.as_slice() else { return None };
    // A caller can replace even a built-in. Then the ordinary hashes
    // may omit matches or change the number of calls to an operand.
    if functions.contains_key(name) || !scalar(a, functions) || !scalar(b, functions) {
        return None;
    }
    let mut lhs = std::collections::HashSet::new();
    left.lookup_used_variables(&mut |v| {
        lhs.insert(v);
    });
    let mut rhs = std::collections::HashSet::new();
    right.lookup_used_variables(&mut |v| {
        rhs.insert(v);
    });
    let side = |e: &Expression| {
        let vars = e.used_variables();
        if vars.is_empty() {
            None
        } else if vars.iter().all(|v| lhs.contains(v) && !rhs.contains(v)) {
            Some(true)
        } else if vars.iter().all(|v| rhs.contains(v) && !lhs.contains(v)) {
            Some(false)
        } else {
            None
        }
    };
    let same = *name == sparql::SAME_TERM;
    match (side(a)?, side(b)?) {
        (true, false) => Some((a, b, same)),
        (false, true) => Some((b, a, same)),
        _ => None,
    }
}

pub(crate) fn correlated_equality<'a>(
    outer: &QueryExpression,
    test: &'a Expression,
    functions: &CustomFunctionRegistry,
) -> Option<(
    &'a QueryExpression,
    &'a Expression,
    &'a Expression,
    &'a Expression,
    bool,
    bool,
)> {
    let (expression, positive) = if let Expression::FunctionCall(f, args) = test
        && *f == sparql::LOGICAL_NOT
        && !functions.contains_key(f)
        && let [arg] = args.as_slice()
    {
        (arg, false)
    } else {
        (test, true)
    };
    let Expression::Exists(plan) = expression else {
        return None;
    };
    let QueryExpression::Filter { inner, expression } = plan.as_ref() else {
        return None;
    };
    if !matches!(inner.as_ref(), QueryExpression::QuadPattern { .. }) {
        return None;
    }
    let mut vars = std::collections::HashSet::new();
    outer.lookup_used_variables(&mut |v| {
        vars.insert(v);
    });
    let mut common = false;
    inner.lookup_used_variables(&mut |v| {
        common |= vars.contains(v);
    });
    if common {
        return None;
    }
    let (a, b, same) = value_pair(outer, inner, expression, functions)?;
    Some((inner, expression, a, b, same, positive))
}

fn scalar(e: &Expression, functions: &CustomFunctionRegistry) -> bool {
    match e {
        Expression::Variable(_) | Expression::Literal(_) | Expression::NamedNode(_) => true,
        Expression::FunctionCall(f, args)
            if *f == sparql::ADD
                || *f == sparql::SUBTRACT
                || *f == sparql::MULTIPLY
                || *f == sparql::DIVIDE
                || *f == sparql::LCASE =>
        {
            !functions.contains_key(f) && args.iter().all(|arg| scalar(arg, functions))
        }
        _ => false,
    }
}
#[cfg(feature = "sep-0002")]
use oxsdatatypes::Duration;
use oxsdatatypes::{Double, Float};
use rustc_hash::FxHasher;
use std::hash::{Hash, Hasher};

/// The hashes of a term. If `=` or `sameTerm` is true for two terms then they have a hash in common:
/// - the one of both
/// - or `as_float` of the one and `hash` of the other one that is a float.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ValueHash {
    pub hash: u32,
    /// An integer or a decimal is converted before it is compared with a float, and that might round it.
    ///
    /// It is only there if it is not the same as `hash`.
    pub as_float: Option<u32>,
    pub is_float: bool,
}

impl ValueHash {
    /// `None` if nothing is equal to the term, not even itself
    pub fn new(term: &ExpressionTerm, is_same_term: bool) -> Option<Self> {
        let double = |value: Double| {
            let value = f64::from(value);
            if value.is_nan() {
                return is_same_term.then(|| hash(f64::NAN.to_bits()));
            }
            // 0 is equal to -0
            Some(hash(if value == 0. { 0 } else { value.to_bits() }))
        };
        let exact_number = |value: Double, as_float: Float| {
            let hash = double(value)?;
            Some(Self {
                hash,
                as_float: double(as_float.into())
                    .filter(|as_float| !is_same_term && *as_float != hash),
                is_float: false,
            })
        };
        match term {
            ExpressionTerm::IntegerLiteral(value) => exact_number((*value).into(), (*value).into()),
            ExpressionTerm::DecimalLiteral(value) => exact_number((*value).into(), (*value).into()),
            ExpressionTerm::DoubleLiteral(value) => double(*value).map(Self::single),
            ExpressionTerm::FloatLiteral(value) => Some(Self {
                is_float: !is_same_term,
                ..Self::single(double((*value).into())?)
            }),
            // The three kinds of durations are compared with each other
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::DurationLiteral(value) => Some(Self::single(hash(value))),
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::YearMonthDurationLiteral(value) => {
                Some(Self::single(hash(Duration::from(*value))))
            }
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::DayTimeDurationLiteral(value) => {
                Some(Self::single(hash(Duration::from(*value))))
            }
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::Triple(triple) => {
                let object = Self::new(&triple.object, is_same_term)?;
                let with_object = |object| hash((&triple.subject, &triple.predicate, object));
                Some(Self {
                    hash: with_object(object.hash),
                    as_float: object.as_float.map(with_object),
                    is_float: object.is_float,
                })
            }
            _ => Some(Self::single(hash(term))),
        }
    }

    fn single(hash: u32) -> Self {
        Self {
            hash,
            as_float: None,
            is_float: false,
        }
    }
}

#[expect(clippy::cast_possible_truncation)]
fn hash(value: impl Hash) -> u32 {
    let mut hasher = FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish() as u32
}

#[cfg(test)]
#[cfg(all(feature = "sparql-12", feature = "sep-0002"))]
mod tests {
    use super::*;
    use crate::CancellationToken;
    use crate::eval::InternalTuple;
    use crate::expression::equals;
    use crate::limits::Limits;
    use crate::rows::JoinTable;
    use oxrdf::Term;

    fn terms() -> Vec<ExpressionTerm> {
        const NUMBERS: &str = "0 -0 1 01 1.0 0.1 0.10 -2.5 16777216 16777217 16777218.0 9007199254740992 \
            9007199254740993 9007199254740993.5 9223372036854775807 -9223372036854775808 0.000000000000000001 \
            1e0 1E10 0.1e0 1e-18 16777217e0 9007199254740992e0 9223372036854775807e0 1e300 INF -INF NaN";
        let typed = [
            ("integer decimal double float", NUMBERS),
            ("boolean", "true 1 false 0"),
            (
                "dateTime",
                "2000-01-01T00:00:00Z 2000-01-01T01:00:00+01:00 2000-01-01T00:00:00 1999-12-31T24:00:00",
            ),
            ("time", "00:00:00Z 01:00:00+01:00 00:00:00 24:00:00"),
            ("date", "2000-01-01 2000-01-01Z 2000-01-01+01:00"),
            (
                "duration yearMonthDuration dayTimeDuration",
                "P0D P0Y PT0S P1Y P12M P1D PT24H P1Y1D P12MT24H -P1M PT0.1S PT0.10S",
            ),
            ("gYear", "2000 2000Z 2000+01:00 1999"),
            ("gYearMonth", "2000-01 2000-01Z 2000-01+01:00"),
            ("gMonthDay", "--01-01 --01-01Z --01-01+01:00"),
            ("gMonth", "--01 --01Z --01+01:00"),
            ("gDay", "---01 ---01Z ---01+01:00"),
            ("string anyURI", "a A 1"),
        ];
        let mut terms = Vec::new();
        for (datatypes, values) in typed {
            for datatype in datatypes.split(' ') {
                for value in values.split_whitespace() {
                    terms.push(format!(
                        "\"{value}\"^^<http://www.w3.org/2001/XMLSchema#{datatype}>"
                    ));
                }
            }
        }
        for term in [
            "<http://example.com/a>",
            "_:a",
            "\"a\"@en",
            "\"a\"@EN",
            "\"a\"@en--ltr",
        ] {
            terms.push(term.to_owned());
        }
        let triples = terms.iter().map(|object| {
            format!("<<( <http://example.com/a> <http://example.com/b> {object} )>>")
        });
        let terms = terms.iter().cloned().chain(triples).collect::<Vec<_>>();
        (terms.iter())
            .map(|term| term.parse::<Term>().unwrap().into())
            .collect()
    }

    #[test]
    fn equal_terms_find_each_other_once() {
        let terms = terms();
        let limits = Limits::new(CancellationToken::new(), None);
        let mut equal_pairs = 0;
        for is_same_term in [false, true] {
            // Also with so few places that different hashes have to share them
            for size in [1, 2, 3, 7, terms.len()] {
                for part in 0..terms.len().div_ceil(size) {
                    let rows = part * size..((part + 1) * size).min(terms.len());
                    let mut table = JoinTable::new(&[], &limits);
                    for row in rows.clone() {
                        if let Some(value) = ValueHash::new(&terms[row], is_same_term) {
                            table.push_with_value(&[Some(row)], value).unwrap();
                        }
                    }
                    table.index().unwrap();
                    for a in &terms {
                        let mut found = Vec::new();
                        if let Some(value) = ValueHash::new(a, is_same_term) {
                            let tuple = InternalTuple::with_capacity(0);
                            let mut candidates = table.candidates_with_value(&tuple, value);
                            while let Some(row) = table.next(&mut candidates) {
                                found.push(row[0].unwrap());
                            }
                        }
                        for row in rows.clone() {
                            let b = &terms[row];
                            let is_equal = if is_same_term {
                                a == b
                            } else {
                                equals(a, b) == Some(true)
                            };
                            let times = found.iter().filter(|found| **found == row).count();
                            assert!(
                                times <= 1,
                                "{:?} finds {:?} {times} times",
                                name(a),
                                name(b)
                            );
                            assert!(
                                times == 1 || !is_equal,
                                "{:?} does not find {:?}",
                                name(a),
                                name(b)
                            );
                            equal_pairs += usize::from(is_equal && a != b);
                        }
                    }
                }
            }
        }
        assert!(equal_pairs > 1000, "Only {equal_pairs} equal pairs");
    }

    #[test]
    fn only_a_few_other_terms_have_the_same_hash() {
        let terms = terms();
        let hashes = (terms.iter())
            .filter_map(|term| Some((term, ValueHash::new(term, false)?.hash)))
            .collect::<Vec<_>>();
        for (a, hash) in &hashes {
            let others = hashes
                .iter()
                .filter(|(b, other)| hash == other && equals(a, b) != Some(true))
                .count();
            assert!(others < 10, "{:?} has the hash of {others} others", name(a));
        }
    }

    #[test]
    fn only_what_needs_a_second_hash_has_one() {
        let hash = |value: &str, datatype: &str, is_same_term| {
            let term = format!("\"{value}\"^^<http://www.w3.org/2001/XMLSchema#{datatype}>");
            ValueHash::new(&term.parse::<Term>().unwrap().into(), is_same_term)
        };
        for (value, datatype, is_rounded) in [
            ("1", "integer", false),
            ("16777217", "integer", true),
            ("0.5", "decimal", false),
            ("0.1", "decimal", true),
            ("0.1", "double", false),
            ("0.1", "float", false),
        ] {
            let has_second = |is_same_term| {
                hash(value, datatype, is_same_term).is_some_and(|hash| hash.as_float.is_some())
            };
            assert_eq!(has_second(false), is_rounded, "{value} {datatype}");
            assert!(!has_second(true), "{value} {datatype}");
        }
        // NaN has none, it is not even equal to itself
        for datatype in ["double", "float"] {
            assert_eq!(hash("NaN", datatype, false), None);
            assert!(hash("NaN", datatype, true).is_some());
        }
    }

    #[test]
    fn second_hashes_are_a_part_of_the_memory() {
        let count = 10_000;
        let is_enough = |memory: usize, as_float: Option<u32>| {
            let limits = Limits::new(CancellationToken::new(), Some(memory));
            let mut table = JoinTable::new(&[], &limits);
            (0..count).all(|row| {
                let value = ValueHash {
                    hash: 0,
                    as_float,
                    is_float: false,
                };
                table.push_with_value(&[Some(row)], value).is_ok()
            })
        };
        let needed = |as_float| {
            (0..1_000)
                .map(|i| i * count)
                .find(|memory| is_enough(*memory, as_float))
        };
        let hashes = count * size_of::<(u32, u32)>();
        assert!(needed(Some(1)).unwrap() >= needed(None).unwrap() + hashes);
    }

    fn name(term: &ExpressionTerm) -> String {
        Term::from(term.clone()).to_string()
    }
}
