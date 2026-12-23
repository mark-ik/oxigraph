//! Depth of the algebra, to refuse the operations whose evaluation would overflow the stack

use crate::algebra::{
    AggregateExpression, Expression, GraphPattern, OrderExpression, PropertyPathExpression,
};

/// Number of graph patterns, expressions and paths nested in each other.
///
/// Joined patterns are added because they are evaluated nested in each other.
pub fn graph_pattern_depth(pattern: &GraphPattern) -> usize {
    match pattern {
        GraphPattern::Bgp { patterns } => patterns.len(),
        GraphPattern::Path { path, .. } => path_depth(path),
        GraphPattern::Values { .. } => 1,
        GraphPattern::Join { left, right } => {
            graph_pattern_depth(left).saturating_add(graph_pattern_depth(right))
        }
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { left, right } => {
            graph_pattern_depth(left).saturating_add(graph_pattern_depth(right))
        }
        GraphPattern::LeftJoin {
            left,
            right,
            expression,
        } => {
            1 + graph_pattern_depth(left)
                .max(graph_pattern_depth(right))
                .max(expression.as_ref().map_or(0, expression_depth))
        }
        GraphPattern::Union { left, right } | GraphPattern::Minus { left, right } => {
            1 + graph_pattern_depth(left).max(graph_pattern_depth(right))
        }
        GraphPattern::Filter { inner, expr } => {
            1 + graph_pattern_depth(inner).max(expression_depth(expr))
        }
        GraphPattern::Extend {
            inner, expression, ..
        } => 1 + graph_pattern_depth(inner).max(expression_depth(expression)),
        GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::Service { inner, .. } => 1 + graph_pattern_depth(inner),
        GraphPattern::OrderBy { inner, expression } => {
            1 + graph_pattern_depth(inner).max(max_depth(expression.iter().map(|e| match e {
                OrderExpression::Asc(e) | OrderExpression::Desc(e) => e,
            })))
        }
        GraphPattern::Group {
            inner, aggregates, ..
        } => {
            1 + graph_pattern_depth(inner).max(max_depth(aggregates.iter().filter_map(
                |(_, aggregate)| match aggregate {
                    AggregateExpression::CountSolutions { .. } => None,
                    AggregateExpression::FunctionCall { expr, .. } => Some(expr),
                },
            )))
        }
    }
}

pub fn expression_depth(expression: &Expression) -> usize {
    1 + match expression {
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Variable(_)
        | Expression::Bound(_) => 0,
        Expression::Or(a, b)
        | Expression::And(a, b)
        | Expression::Equal(a, b)
        | Expression::SameTerm(a, b)
        | Expression::Greater(a, b)
        | Expression::GreaterOrEqual(a, b)
        | Expression::Less(a, b)
        | Expression::LessOrEqual(a, b)
        | Expression::Add(a, b)
        | Expression::Subtract(a, b)
        | Expression::Multiply(a, b)
        | Expression::Divide(a, b) => expression_depth(a).max(expression_depth(b)),
        Expression::In(a, b) => expression_depth(a).max(max_depth(b)),
        Expression::UnaryPlus(e) | Expression::UnaryMinus(e) | Expression::Not(e) => {
            expression_depth(e)
        }
        Expression::Exists(pattern) => graph_pattern_depth(pattern),
        Expression::If(a, b, c) => expression_depth(a)
            .max(expression_depth(b))
            .max(expression_depth(c)),
        Expression::Coalesce(expressions) | Expression::FunctionCall(_, expressions) => {
            max_depth(expressions)
        }
    }
}

fn max_depth<'a>(expressions: impl IntoIterator<Item = &'a Expression>) -> usize {
    expressions
        .into_iter()
        .map(expression_depth)
        .max()
        .unwrap_or(0)
}

fn path_depth(path: &PropertyPathExpression) -> usize {
    1 + match path {
        PropertyPathExpression::NamedNode(_) | PropertyPathExpression::NegatedPropertySet(_) => 0,
        PropertyPathExpression::Reverse(p)
        | PropertyPathExpression::ZeroOrMore(p)
        | PropertyPathExpression::OneOrMore(p)
        | PropertyPathExpression::ZeroOrOne(p) => path_depth(p),
        PropertyPathExpression::Sequence(a, b) | PropertyPathExpression::Alternative(a, b) => {
            path_depth(a).max(path_depth(b))
        }
    }
}
