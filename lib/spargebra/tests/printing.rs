//! The text of a query gives the same query when it is parsed
#![cfg(test)]

use oxrdf::Variable;
use spargebra::algebra::{Expression, GraphPattern};
use spargebra::{GraphUpdateOperation, Query, SparqlParser};

fn parse(query: &str) -> Query {
    SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(query)
        .unwrap()
}

fn parse_filter(expression: &str) -> Option<Expression> {
    let query = parse(&format!("SELECT * {{ FILTER({expression}) }}"));
    let Query::Select {
        pattern: GraphPattern::Project { inner, .. },
        ..
    } = query
    else {
        return None;
    };
    match *inner {
        GraphPattern::Filter { expr, .. } => Some(expr),
        _ => None,
    }
}

fn operators(parts: &[Expression]) -> Vec<Expression> {
    let mut results = Vec::new();
    for a in parts {
        for operator in [
            Expression::UnaryPlus,
            Expression::UnaryMinus,
            Expression::Not,
        ] {
            results.push(operator(Box::new(a.clone())));
        }
        for b in parts {
            for operator in [
                Expression::Add,
                Expression::Subtract,
                Expression::Multiply,
                Expression::Divide,
                Expression::Equal,
                Expression::And,
            ] {
                results.push(operator(Box::new(a.clone()), Box::new(b.clone())));
            }
        }
        results.push(Expression::In(Box::new(a.clone()), vec![a.clone()]));
        results.push(Expression::Coalesce(vec![a.clone()]));
    }
    results
}

#[test]
fn expressions_keep_their_meaning() {
    let mut parts = vec![
        Expression::Variable(Variable::new_unchecked("a")),
        Expression::Exists(Box::new(GraphPattern::default())),
    ];
    parts.extend(operators(&parts));
    let nested = operators(&parts);
    assert!(nested.len() > 5_000);
    for expression in nested {
        let text = expression.to_string();
        assert_eq!(parse_filter(&text), Some(expression), "{text}");
    }
}

#[test]
fn brackets_only_where_they_are_needed() {
    for (expression, expected) in [
        ("?a + ?b * ?c - ?a / ?b", "?a + ?b * ?c - ?a / ?b"),
        ("(?a + ?b) * ?c", "(?a + ?b) * ?c"),
        ("(?a * ?b) + ?c", "?a * ?b + ?c"),
        ("?a - (?b - ?c)", "?a - (?b - ?c)"),
        ("(?a - ?b) - ?c", "?a - ?b - ?c"),
        ("?a / (?b * ?c)", "?a / (?b * ?c)"),
        ("-(?a + ?b)", "-(?a + ?b)"),
        ("-?a + ?b", "-?a + ?b"),
        ("!(?a = ?b)", "!(?a = ?b)"),
        ("!(?a + ?b)", "!(?a + ?b)"),
        ("!(!?a)", "!(!?a)"),
        ("!EXISTS {}", "NOT EXISTS {  }"),
    ] {
        assert_eq!(parse_filter(expression).unwrap().to_string(), expected);
    }
}

#[test]
fn patterns_keep_their_meaning() {
    for query in [
        // A filter sees what the rest of its group binds
        "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } ?s :q ?x }",
        "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } ?s :q ?o OPTIONAL { ?s :q ?x } }",
        "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } OPTIONAL { ?s :q ?x } }",
        "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } MINUS { ?s :q ?o } ?s :q ?x }",
        "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } BIND(1 AS ?x) }",
        "SELECT * { { ?s :p ?o FILTER NOT EXISTS { ?s :r ?x } } ?s :q ?x }",
        // Inside of an OPTIONAL, it also sees what stands before
        "SELECT * { ?s :p ?o OPTIONAL { { ?s :q ?x FILTER(!BOUND(?o)) } } }",
        "SELECT * { ?s :p ?o OPTIONAL { { ?s :q ?x FILTER(!BOUND(?o)) } FILTER(?s) } }",
        "SELECT * { ?s :p ?o OPTIONAL { { ?s :q ?x FILTER(!BOUND(?o)) } ?s :r ?y } }",
        "SELECT * { ?s :p ?o OPTIONAL { ?s :q ?x FILTER(!BOUND(?o)) } }",
        // Only the elements of the same group are changed
        "SELECT * { ?s :p ?o { { ?s :q ?x OPTIONAL { ?x :r ?y } } { ?s :q ?y } } }",
        "SELECT * { ?s :p ?o { { ?s :q ?x MINUS { ?s :r ?y } } { ?s :q ?y } } }",
        "SELECT * { ?s :p ?o { { ?s :q ?x BIND(BOUND(?o) AS ?y) } { ?s :q ?y } } }",
        // The parts of two SELECT
        "SELECT ?s { SELECT DISTINCT ?s ?o { ?s :p ?o } }",
        "SELECT ?s { SELECT REDUCED ?s ?o { ?s :p ?o } }",
        "SELECT ?s { SELECT ?s ?o { ?s :p ?o } LIMIT 10 } LIMIT 5",
        "SELECT ?s { SELECT ?s ?o { ?s :p ?o } OFFSET 3 } OFFSET 2",
        "SELECT ?s { SELECT ?s ?o { ?s :p ?o } ORDER BY ?o LIMIT 1 } ORDER BY ?s",
        "SELECT DISTINCT ?s { SELECT ?s ?o { ?s :p ?o } LIMIT 10 }",
        "SELECT ?s { { SELECT DISTINCT ?s ?o { ?s :p ?o } LIMIT 3 } ?s :q ?x }",
    ] {
        let query = parse(query);
        assert_eq!(parse(&query.to_string()), query, "{query}");
    }
}

/// USING would leave no graph for the GRAPH of the pattern
#[test]
fn an_update_keeps_its_graphs() {
    for update in [
        "WITH :g DELETE { ?s ?p ?o } WHERE { ?s ?p ?o . GRAPH ?h { ?s ?p ?o } }",
        "WITH :g DELETE { ?s ?p ?o } INSERT { GRAPH :h { ?s ?p ?o } } WHERE { ?s ?p ?o }",
        "DELETE { ?s ?p ?o } USING :g WHERE { ?s ?p ?o . GRAPH ?h { ?s ?p ?o } }",
        "INSERT { GRAPH :g { ?s ?p ?o } } USING :g USING NAMED :h WHERE { GRAPH ?h { ?s ?p ?o } }",
        "WITH :g INSERT { ?s ?p ?o } USING :h WHERE { ?s ?p ?o . GRAPH ?i { ?s ?p ?o } }",
        "WITH :g INSERT { ?s ?p ?o } WHERE { SELECT DISTINCT ?s ?p ?o { ?s ?p ?o, ?x } }",
    ] {
        let update = SparqlParser::new()
            .with_prefix("", "http://example.com/")
            .unwrap()
            .parse_update(update)
            .unwrap();
        let text = update.to_string();
        let parsed = SparqlParser::new().parse_update(&text).unwrap();
        let graphs = |update: &spargebra::Update| match update.operations.as_slice() {
            [
                GraphUpdateOperation::DeleteInsert {
                    delete,
                    insert,
                    using,
                    ..
                },
            ] => (delete.clone(), insert.clone(), using.clone()),
            _ => unreachable!(),
        };
        assert_eq!(graphs(&parsed), graphs(&update), "{text}");
    }
}

#[test]
fn a_filter_stays_where_it_does_no_harm() {
    let query = parse("SELECT * { { ?s :p ?o FILTER(?o > 3) } ?s :q ?x BIND(1 AS ?y) }");
    let text = query.to_string();
    assert_eq!(text.matches('{').count(), 1, "{text}");
}
