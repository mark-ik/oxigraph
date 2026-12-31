#![cfg(test)]
use oxrdf::{Dataset, GraphName, Literal, NamedNode, Quad};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;
use std::fmt::Write;

fn iri(value: &'static str) -> NamedNode {
    NamedNode::new(value).unwrap()
}
fn check(body: &str, expected: i64) {
    let q = format!("SELECT (COUNT(*) AS ?count) WHERE {{ {body} }}");
    let query = SparqlParser::new().parse_query(&q).unwrap();
    let data = Dataset::from_iter([1, 2].map(|n| {
        Quad::new(
            iri("urn:s"),
            iri("urn:p"),
            Literal::from(n),
            GraphName::DefaultGraph,
        )
    }));
    for evaluator in [
        QueryEvaluator::new(),
        QueryEvaluator::new().without_optimizations(),
    ] {
        let QueryResults::Solutions(mut rows) = evaluator.prepare(&query).execute(&data).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(
            rows.next().unwrap().unwrap().get("count"),
            Some(&Literal::from(expected).into())
        );
        assert!(rows.next().is_none());
    }
}

#[test]
fn flat_groups_keep_multiplicities_across_join_batches() {
    for n in [31, 32, 33, 65, 320] {
        let body = "?s <urn:p> ?value . ".repeat(n);
        check(&body, 2);
        check(&format!("{body}?s <urn:p> ?other ."), 4);
        check(&format!("{body}?s <urn:absent> ?other ."), 0);
        check(&format!("{body} VALUES ?n {{1 1 1}}"), 6);
    }
}

#[test]
fn long_filter_runs_still_constrain_the_answer() {
    let body = format!("?s <urn:p> ?value . {}", "FILTER(?value >= 1) ".repeat(320));
    check(&body, 2);
    check(&format!("{body}FILTER(?value = 2)"), 1);
    check(&format!("{body}FILTER(?value > 2)"), 0);
}

#[test]
fn sequential_binds_keep_dependencies_scope_and_errors() {
    let mut body = "?s <urn:p> ?v0 . BIND(BNODE('a') AS ?first) ".to_owned();
    for n in 1..=320 {
        write!(body, "BIND(?v{} + 1 AS ?v{n}) ", n - 1).unwrap();
    }
    body.push_str("BIND(1/0 AS ?invalid) BIND(BNODE('a') AS ?last) ");
    check(
        &format!("{body}FILTER(!BOUND(?invalid) && sameTerm(?first,?last))"),
        2,
    );
    check(&format!("{body}FILTER(?v320 = 322)"), 1);
    let query = format!("SELECT * WHERE {{ {body}BIND(1 AS ?v3) }}");
    let err = SparqlParser::new().parse_query(&query).unwrap_err();
    assert!(err.message().contains("overridden"));
}

#[test]
fn long_branches_and_tables_preserve_duplicate_solutions() {
    let branches = std::iter::repeat_n("{ ?s <urn:p> ?v }", 320)
        .collect::<Vec<_>>()
        .join(" UNION ");
    check(&branches, 640);
    let tables = "VALUES ?v { 1 } ".repeat(320);
    check(&format!("{tables}VALUES ?v {{ 1 1 2 }}"), 2);
    let conditions = "FILTER(?v >= 1) ".repeat(320);
    check(
        &format!("VALUES ?x {{ 0 }} OPTIONAL {{ ?s <urn:p> ?v . {conditions} }}"),
        2,
    );
}
