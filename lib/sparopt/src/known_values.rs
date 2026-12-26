//! Filters like `?v = <http://example.com/>` or `?v = ?w` tell which value a variable has.
//!
//! If the variable is one of a quad pattern or of a path, only what has this value needs to be read.

use crate::algebra::{EqualValues, Expression, GraphPattern, JoinAlgorithm};
use crate::optimizer::{can_match_zero_length_path, is_ground};
use oxrdf::Variable;
use oxrdf::vocab::xsd;
use spargebra::algebra::Function;
use spargebra::term::{GroundTermPattern, NamedNodePattern};

const XML_SCHEMA: &str = "http://www.w3.org/2001/XMLSchema#";

/// What a condition tells about a variable of the pattern it is applied to
#[derive(Debug)]
pub struct KnownValue<'a> {
    pub variable: &'a Variable,
    /// The variable has the value of one of these expressions, which do not use the variables of the pattern.
    ///
    /// If there are several ones, they are different constants.
    pub values: Vec<&'a Expression>,
    /// If only the same term fits and not all the ones that are equal to it.
    pub is_same_term: bool,
    pub condition: &'a Expression,
}

/// Splits a filter on a pattern into the values of the variables it tells, and the other conditions.
///
/// Each variable has at most one value, and at most the last one of them has several possible ones.
pub fn split_known_values<'a>(
    pattern: &GraphPattern,
    filter: &'a Expression,
) -> (Vec<KnownValue<'a>>, Vec<&'a Expression>) {
    let variables = variables_with_index(pattern);
    let mut known = Vec::<KnownValue<'a>>::new();
    let mut others = Vec::new();
    for condition in conditions(filter) {
        match find_known_value(pattern, &variables, condition) {
            Some(new)
                if !known.iter().any(|old| {
                    old.variable == new.variable || old.values.len() > 1 && new.values.len() > 1
                }) =>
            {
                known.push(new);
            }
            _ => others.push(condition),
        }
    }
    known.sort_by_key(|known| known.values.len());
    (known, others)
}

/// What a single condition tells about a variable of a quad pattern or of a path
pub(crate) fn known_value<'a>(
    pattern: &GraphPattern,
    condition: &'a Expression,
) -> Option<KnownValue<'a>> {
    find_known_value(pattern, &variables_with_index(pattern), condition)
}

/// The conditions that must all be true
pub(crate) fn conditions(filter: &Expression) -> Vec<&Expression> {
    match filter {
        Expression::And(conditions) => conditions.iter().collect(),
        _ => vec![filter],
    }
}

/// If the pattern only returns solutions that fulfil this condition, or only a few other ones
pub(crate) fn is_applied(pattern: &GraphPattern, condition: &Expression) -> bool {
    match pattern {
        GraphPattern::Filter { inner, expression } => {
            conditions(expression).contains(&condition) || is_applied(inner, condition)
        }
        GraphPattern::Join {
            left,
            right,
            algorithm,
        } => {
            let JoinAlgorithm::HashBuildLeftProbeRight { equal_values, .. } = algorithm;
            equal_values.as_ref().is_some_and(|equal| match condition {
                Expression::Equal(a, b) => !equal.is_same_term && equal.compares(a, b),
                Expression::SameTerm(a, b) => equal.is_same_term && equal.compares(a, b),
                _ => false,
            }) || is_applied(left, condition)
                || is_applied(right, condition)
        }
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { left, right } => {
            is_applied(left, condition) || is_applied(right, condition)
        }
        GraphPattern::Union { inner } => inner.iter().all(|inner| is_applied(inner, condition)),
        GraphPattern::LeftJoin { left: inner, .. }
        | GraphPattern::Minus { left: inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Graph { inner, .. }
        | GraphPattern::OrderBy { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner } => is_applied(inner, condition),
        GraphPattern::Project { inner, variables } => {
            // The other variables of the inner pattern are not the ones of the condition
            (condition.used_variables().into_iter()).all(|v| variables.contains(v))
                && is_applied(inner, condition)
        }
        GraphPattern::QuadPattern { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Values { .. }
        | GraphPattern::Slice { .. }
        | GraphPattern::Group { .. }
        | GraphPattern::Service { .. } => false,
    }
}

impl EqualValues {
    fn compares(&self, a: &Expression, b: &Expression) -> bool {
        self.left == *a && self.right == *b || self.left == *b && self.right == *a
    }
}

/// If the expression has the same value each time it is evaluated on a solution, and `EXISTS` does not make it slow
pub(crate) fn is_repeatable(expression: &Expression) -> bool {
    match expression {
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Variable(_)
        | Expression::Bound(_) => true,
        Expression::Exists(_) => false,
        Expression::Or(inner) | Expression::And(inner) | Expression::Coalesce(inner) => {
            inner.iter().all(is_repeatable)
        }
        Expression::FunctionCall(function, arguments) => {
            (match function {
                Function::Rand | Function::BNode | Function::Uuid | Function::StrUuid => false,
                // Only the casts
                Function::Custom(name) => name.as_str().starts_with(XML_SCHEMA),
                _ => true,
            }) && arguments.iter().all(is_repeatable)
        }
        Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => is_repeatable(a) && is_repeatable(b),
        Expression::UnaryPlus(inner) | Expression::UnaryMinus(inner) | Expression::Not(inner) => {
            is_repeatable(inner)
        }
        Expression::If(a, b, c) => is_repeatable(a) && is_repeatable(b) && is_repeatable(c),
    }
}

/// The variables of a quad pattern or of a path that make it read less if they are bound before
fn variables_with_index(pattern: &GraphPattern) -> Vec<&Variable> {
    fn term(pattern: &GroundTermPattern) -> Option<&Variable> {
        match pattern {
            GroundTermPattern::Variable(variable) => Some(variable),
            _ => None,
        }
    }
    fn name(pattern: &NamedNodePattern) -> Option<&Variable> {
        match pattern {
            NamedNodePattern::Variable(variable) => Some(variable),
            NamedNodePattern::NamedNode(_) => None,
        }
    }
    match pattern {
        GraphPattern::QuadPattern {
            subject,
            predicate,
            object,
            graph_name,
        } => [
            term(subject),
            name(predicate),
            term(object),
            graph_name.as_ref().and_then(name),
        ]
        .into_iter()
        .flatten()
        .collect(),
        GraphPattern::Path {
            subject,
            path,
            object,
        } => {
            // A zero-length path returns the already bound terms even if they are not in the graph
            let is_long = !can_match_zero_length_path(path);
            [
                term(subject).filter(|_| is_long || is_ground(object)),
                term(object).filter(|_| is_long || is_ground(subject)),
            ]
            .into_iter()
            .flatten()
            .collect()
        }
        _ => Vec::new(),
    }
}

fn find_known_value<'a>(
    pattern: &GraphPattern,
    variables: &[&Variable],
    condition: &'a Expression,
) -> Option<KnownValue<'a>> {
    match condition {
        Expression::Equal(a, b) | Expression::SameTerm(a, b) => {
            let has_same_term = matches!(condition, Expression::SameTerm(..));
            [(a, b), (b, a)].into_iter().find_map(|(variable, value)| {
                let Expression::Variable(variable) = &**variable else {
                    return None;
                };
                let is_same_term = has_same_term || is_only_equal_to_itself(value);
                let is_constant = matches!(&**value, Expression::Literal(_));
                (variables.contains(&variable)
                    && (is_same_term || !is_constant)
                    && is_repeatable(value)
                    && !uses_variables_of(value, pattern))
                .then(|| KnownValue {
                    variable,
                    values: vec![&**value],
                    is_same_term,
                    condition,
                })
            })
        }
        Expression::Or(alternatives) => {
            let mut alternatives = alternatives.iter().map(|alternative| {
                find_known_value(pattern, variables, alternative)
                    .filter(|known| known.values.iter().all(|v| is_only_equal_to_itself(v)))
            });
            let mut known = alternatives.next()??;
            for alternative in alternatives {
                let alternative = alternative?;
                if alternative.variable != known.variable {
                    return None;
                }
                for value in alternative.values {
                    if !known.values.contains(&value) {
                        known.values.push(value);
                    }
                }
            }
            known.condition = condition;
            Some(known)
        }
        _ => None,
    }
}

fn uses_variables_of(expression: &Expression, pattern: &GraphPattern) -> bool {
    let used = expression.used_variables();
    if used.is_empty() {
        return false;
    }
    let mut result = false;
    pattern.lookup_used_variables(&mut |v| result = result || used.contains(v));
    result
}

/// If it is a constant for which `=` is the same as `sameTerm`.
///
/// `"1"^^xsd:integer` is not one, `"01"^^xsd:integer` is equal to it.
fn is_only_equal_to_itself(expression: &Expression) -> bool {
    match expression {
        Expression::NamedNode(_) => true,
        Expression::Literal(literal) => {
            let datatype = literal.datatype();
            datatype == xsd::STRING || !datatype.as_str().starts_with(XML_SCHEMA)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spargebra::{Query, SparqlParser};

    fn parse(pattern: &str) -> GraphPattern {
        let query = format!("PREFIX : <http://example.com/> SELECT * {{ {pattern} }}");
        let Query::Select { pattern, .. } = SparqlParser::new().parse_query(&query).unwrap() else {
            unreachable!()
        };
        match GraphPattern::from(&pattern) {
            GraphPattern::Project { inner, .. } => *inner,
            _ => unreachable!(),
        }
    }

    fn condition(condition: &str) -> Expression {
        match parse(&format!("FILTER({condition})")) {
            GraphPattern::Filter { expression, .. } => expression,
            _ => unreachable!(),
        }
    }

    #[test]
    fn a_condition_that_is_already_applied() {
        for (pattern, expected) in [
            ("?s ?p ?o FILTER(?o < 1)", true),
            ("?s ?p ?o FILTER(?o < 1 && ?s != ?p)", true),
            ("{ ?s ?p ?o FILTER(?o < 1) } FILTER(?s != ?p)", true),
            ("{ ?s ?p ?o FILTER(?o < 1) } { ?s :p ?x }", true),
            ("{ ?s :p ?x } { ?s ?p ?o FILTER(?o < 1) }", true),
            ("{ ?s ?p ?o FILTER(?o < 1) } OPTIONAL { ?s :p ?x }", true),
            ("{ ?s ?p ?o FILTER(?o < 1) } MINUS { ?s :p ?x }", true),
            ("{ ?s ?p ?o FILTER(?o < 1) } BIND(?s AS ?x)", true),
            ("GRAPH ?g { ?s ?p ?o FILTER(?o < 1) }", true),
            (
                "{ ?s :p ?o FILTER(?o < 1) } UNION { ?s :q ?o FILTER(?o < 1) }",
                true,
            ),
            ("{ SELECT DISTINCT ?o { ?s ?p ?o FILTER(?o < 1) } }", true),
            (
                "{ SELECT ?o { ?s ?p ?o FILTER(?o < 1) } ORDER BY ?o }",
                true,
            ),
            ("?s ?p ?o", false),
            ("?s ?p ?o FILTER(?o < 2)", false),
            ("?s ?p ?o FILTER(?o < 1 || ?s != ?p)", false),
            ("?s :p ?x OPTIONAL { ?s ?p ?o FILTER(?o < 1) }", false),
            ("?s :p ?x MINUS { ?s ?p ?o FILTER(?o < 1) }", false),
            ("{ ?s :p ?o FILTER(?o < 1) } UNION { ?s :q ?o }", false),
            // The one that it is about is another variable
            ("?s :p ?o { SELECT ?s { ?s ?p ?o FILTER(?o < 1) } }", false),
        ] {
            assert_eq!(
                is_applied(&parse(pattern), &condition("?o < 1")),
                expected,
                "{pattern}"
            );
        }
    }

    #[test]
    fn a_comparison_that_is_already_applied() {
        for (is_same_term, comparison, expected) in [
            (false, "?a = ?b", true),
            (false, "?b = ?a", true),
            (false, "sameTerm(?a, ?b)", false),
            (false, "?a = ?c", false),
            (true, "sameTerm(?a, ?b)", true),
            (true, "?a = ?b", false),
        ] {
            let join = GraphPattern::join(
                parse("?x :p ?a"),
                parse("?y :p ?b"),
                JoinAlgorithm::HashBuildLeftProbeRight {
                    keys: Vec::new(),
                    equal_values: Some(Box::new(EqualValues {
                        left: condition("?a"),
                        right: condition("?b"),
                        is_same_term,
                    })),
                },
            );
            assert_eq!(
                is_applied(&join, &condition(comparison)),
                expected,
                "{is_same_term} {comparison}"
            );
        }
    }
}
