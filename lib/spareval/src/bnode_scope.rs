//! Per-solution scope of `BNODE(label)`.
//!
//! [SPARQL gives](https://www.w3.org/TR/sparql11-query/#func-bnode) equal labels one blank node within the expressions
//! of one solution and different blank nodes in different solutions. Expressions are evaluated one operator at a time,
//! so this pass binds a fresh blank node to every solution whose expressions call `BNODE(label)`
//! and hands it to these calls as a second parameter.

use oxrdf::Variable;
use rand::random;
use spargebra::algebra::Function;
use sparopt::algebra::{AggregateExpression, Expression, GraphPattern, OrderExpression};
use std::mem::replace;

pub fn scope_blank_node_labels(pattern: &mut GraphPattern) {
    scope_solution(pattern, &mut None)
}

/// `solution` is the variable identifying the current solution, set when an expression evaluated on it needs one.
fn scope_solution(pattern: &mut GraphPattern, solution: &mut Option<Variable>) {
    match pattern {
        // These keep working on the same solution
        GraphPattern::Extend {
            inner, expression, ..
        }
        | GraphPattern::Filter { inner, expression } => {
            scope_expression(expression, solution);
            return scope_solution(inner, solution);
        }
        GraphPattern::OrderBy { inner, expression } => {
            for e in expression {
                match e {
                    OrderExpression::Asc(e) | OrderExpression::Desc(e) => {
                        scope_expression(e, solution)
                    }
                }
            }
            return scope_solution(inner, solution);
        }
        // Aggregated expressions are evaluated on the solutions before grouping
        GraphPattern::Group {
            inner, aggregates, ..
        } => {
            let mut inner_solution = None;
            for (_, aggregate) in aggregates.iter_mut() {
                if let AggregateExpression::FunctionCall { expr, .. } = aggregate {
                    scope_expression(expr, &mut inner_solution);
                }
            }
            scope_solution(inner, &mut inner_solution);
            if let Some(inner_solution) = inner_solution {
                let counts_distinct_solutions = aggregates.iter().any(|(_, aggregate)| {
                    matches!(aggregate, AggregateExpression::CountSolutions { distinct } if *distinct)
                });
                if counts_distinct_solutions {
                    hide(inner, &inner_solution, aggregates);
                }
            }
        }
        // The expression of an OPTIONAL is a scope of its own: the blank nodes it builds cannot leave it
        GraphPattern::LeftJoin {
            left,
            right,
            expression,
            ..
        } => {
            scope_exists(expression);
            scope_blank_node_labels(left);
            scope_blank_node_labels(right);
        }
        GraphPattern::Join { left, right, .. } | GraphPattern::Minus { left, right, .. } => {
            scope_blank_node_labels(left);
            scope_blank_node_labels(right);
        }
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { left, right } => {
            scope_blank_node_labels(left);
            scope_blank_node_labels(right);
        }
        GraphPattern::Union { inner } => {
            for inner in inner {
                scope_blank_node_labels(inner);
            }
        }
        GraphPattern::Graph { inner, .. }
        | GraphPattern::Project { inner, .. }
        | GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. } => scope_blank_node_labels(inner),
        // A SERVICE is evaluated elsewhere
        GraphPattern::Service { .. }
        | GraphPattern::QuadPattern { .. }
        | GraphPattern::Path { .. }
        | GraphPattern::Values { .. } => (),
    }
    if let Some(solution) = solution {
        *pattern = GraphPattern::Extend {
            inner: Box::new(replace(pattern, GraphPattern::empty())),
            variable: solution.clone(),
            expression: Expression::FunctionCall(Function::BNode, Vec::new()),
        };
    }
}

fn scope_expression(expression: &mut Expression, solution: &mut Option<Variable>) {
    visit(expression, &mut |expression| match expression {
        Expression::FunctionCall(Function::BNode, parameters) if parameters.len() == 1 => {
            let solution = solution
                .get_or_insert_with(|| Variable::new_unchecked(format!("{:x}", random::<u128>())));
            parameters.push(solution.clone().into());
        }
        Expression::Exists(pattern) => scope_blank_node_labels(pattern),
        _ => (),
    })
}

fn scope_exists(expression: &mut Expression) {
    visit(expression, &mut |expression| {
        if let Expression::Exists(pattern) = expression {
            scope_blank_node_labels(pattern)
        }
    })
}

/// `COUNT(DISTINCT *)` compares whole solutions, the variable identifying them must not take part.
///
/// TODO: it does if another aggregate of the same group calls `BNODE(label)`, because this aggregate needs the variable.
fn hide(
    inner: &mut GraphPattern,
    solution: &Variable,
    aggregates: &[(Variable, AggregateExpression)],
) {
    let labelled_aggregate = aggregates.iter().any(|(_, aggregate)| {
        matches!(aggregate, AggregateExpression::FunctionCall { expr, .. } if expr.used_variables().contains(solution))
    });
    if labelled_aggregate {
        return;
    }
    let mut variables = Vec::new();
    inner.lookup_used_variables(&mut |variable| {
        if variable != solution && !variables.contains(variable) {
            variables.push(variable.clone());
        }
    });
    *inner = GraphPattern::Project {
        inner: Box::new(replace(inner, GraphPattern::empty())),
        variables,
    };
}

fn visit(expression: &mut Expression, callback: &mut impl FnMut(&mut Expression)) {
    match expression {
        Expression::NamedNode(_)
        | Expression::Literal(_)
        | Expression::Variable(_)
        | Expression::Bound(_)
        | Expression::Exists(_) => (),
        Expression::Or(inner)
        | Expression::And(inner)
        | Expression::Coalesce(inner)
        | Expression::FunctionCall(_, inner) => {
            for e in inner {
                visit(e, callback);
            }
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
        | Expression::Divide(a, b) => {
            visit(a, callback);
            visit(b, callback);
        }
        Expression::UnaryPlus(e) | Expression::UnaryMinus(e) | Expression::Not(e) => {
            visit(e, callback)
        }
        Expression::If(a, b, c) => {
            visit(a, callback);
            visit(b, callback);
            visit(c, callback);
        }
    }
    callback(expression)
}

#[cfg(test)]
mod tests {
    use crate::{QueryEvaluator, QueryResults};
    use oxrdf::{Dataset, Term};
    use spargebra::SparqlParser;

    fn solutions(query: &str) -> Vec<Vec<Option<Term>>> {
        let query = SparqlParser::new().parse_query(query).unwrap();
        let evaluator = QueryEvaluator::new();
        let dataset = Dataset::new();
        let QueryResults::Solutions(solutions) =
            evaluator.prepare(&query).execute(&dataset).unwrap()
        else {
            unreachable!("the test queries are SELECT queries")
        };
        solutions
            .map(|solution| solution.unwrap().values().to_vec())
            .collect()
    }

    #[test]
    fn labels_are_shared_inside_of_a_solution_only() {
        for query in [
            "SELECT (BNODE('a') AS ?x) (BNODE('a') AS ?y) (BNODE('b') AS ?z) { VALUES ?v { 1 2 } }",
            "SELECT ?x ?y ?z { VALUES ?v { 1 2 } BIND(BNODE('a') AS ?x) BIND(BNODE('a') AS ?y) BIND(BNODE('b') AS ?z) }",
        ] {
            let solutions = solutions(query);
            assert_eq!(solutions.len(), 2);
            for solution in &solutions {
                assert!(matches!(solution[0], Some(Term::BlankNode(_))));
                assert_eq!(solution[0], solution[1]);
                assert_ne!(solution[0], solution[2]);
            }
            assert_ne!(solutions[0][0], solutions[1][0]);
        }
    }

    #[test]
    fn no_label_is_always_a_new_blank_node() {
        let solutions = solutions("SELECT (BNODE() AS ?x) (BNODE() AS ?y) {}");
        assert_ne!(solutions[0][0], solutions[0][1]);
    }

    #[test]
    fn the_evaluations_do_not_share_blank_nodes() {
        let query = "SELECT (BNODE('a') AS ?x) {}";
        assert_ne!(solutions(query), solutions(query));
    }

    #[test]
    fn labels_in_filters_and_aggregates() {
        let query = "SELECT ?v { VALUES ?v { 1 2 } FILTER(sameTerm(BNODE('a'), BNODE('a'))) }";
        assert_eq!(solutions(query).len(), 2);
        let query = "SELECT ?v { VALUES ?v { 1 2 } FILTER(sameTerm(BNODE('a'), BNODE('b'))) }";
        assert_eq!(solutions(query).len(), 0);
        let one = "SELECT (COUNT(DISTINCT BNODE('a')) AS ?c) { VALUES ?v { 1 1 } }";
        let two = "SELECT (COUNT(DISTINCT ?v) + 1 AS ?c) { VALUES ?v { 1 1 } }";
        assert_eq!(solutions(one), solutions(two));
    }

    #[test]
    fn the_solution_variable_stays_hidden() {
        let query = "SELECT * { VALUES ?v { 1 } BIND(BNODE('a') AS ?x) }";
        assert_eq!(solutions(query)[0].len(), 2);
        let with_label =
            "SELECT (COUNT(DISTINCT *) AS ?c) { VALUES ?v { 1 1 } FILTER(isBlank(BNODE('a'))) }";
        let without_label =
            "SELECT (COUNT(DISTINCT *) AS ?c) { VALUES ?v { 1 1 } FILTER(isBlank(BNODE())) }";
        assert_eq!(solutions(with_label), solutions(without_label));
    }
}
