//! A query must end as soon as it is cancelled or as it needs too much memory, with an error
#![cfg(test)]

use oxrdf::{Dataset, GraphName, Literal, NamedNode, Quad};
use spareval::{CancellationToken, QueryEvaluationError, QueryEvaluator, QueryResults};
use spargebra::{Query, SparqlParser};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const PEOPLE: usize = 4000;

/// Everyone knows the next one and has one of 40 ages
fn people() -> Dataset {
    let person = |i: usize| NamedNode::new_unchecked(format!("http://example.com/{i}"));
    let mut dataset = Dataset::new();
    for i in 0..PEOPLE {
        dataset.insert(&Quad::new(
            person(i),
            NamedNode::new_unchecked("http://example.com/knows"),
            person((i + 1) % PEOPLE),
            GraphName::DefaultGraph,
        ));
        dataset.insert(&Quad::new(
            person(i),
            NamedNode::new_unchecked("http://example.com/age"),
            Literal::from(i64::try_from(i * 7 % 40).unwrap()),
            GraphName::DefaultGraph,
        ));
    }
    dataset
}

fn parse(query: &str) -> Query {
    SparqlParser::new()
        .with_base_iri("http://example.com/")
        .unwrap()
        .parse_query(query)
        .unwrap()
}

/// The number of rows, or the first error
fn count(
    evaluator: &QueryEvaluator,
    dataset: &Dataset,
    query: &str,
) -> Result<usize, QueryEvaluationError> {
    let mut rows = 0;
    match evaluator.prepare(&parse(query)).execute(dataset)? {
        QueryResults::Solutions(solutions) => {
            for solution in solutions {
                solution?;
                rows += 1;
            }
        }
        QueryResults::Graph(triples) => {
            for triple in triples {
                triple?;
                rows += 1;
            }
        }
        QueryResults::Boolean(value) => rows = value.into(),
    }
    Ok(rows)
}

/// Each query has to keep solutions, here with its number of rows
const QUERIES: [(&str, usize); 17] = [
    (
        "SELECT * { { SELECT ?a ?b { ?a <knows> ?b } LIMIT 5000 } { SELECT ?b ?c { ?b <knows> ?c } LIMIT 5000 } }",
        PEOPLE,
    ),
    (
        "SELECT * { { SELECT ?a { ?a <age> 1 } LIMIT 500 } { SELECT ?b { ?b <age> 2 } LIMIT 500 } }",
        10_000,
    ),
    (
        "SELECT * { ?a <knows> ?b OPTIONAL { SELECT ?b ?c { ?b <age> ?c } LIMIT 5000 } }",
        PEOPLE,
    ),
    (
        "SELECT * { ?a <knows> ?b MINUS { SELECT ?b { ?b <age> 3 } LIMIT 500 } }",
        PEOPLE - 100,
    ),
    ("SELECT DISTINCT ?a { ?a ?p ?o }", PEOPLE),
    ("SELECT ?a { ?a <age> ?b } ORDER BY DESC(?b) ?a", PEOPLE),
    (
        "SELECT ?a { ?a <age> ?b } ORDER BY ?b LIMIT 2000 OFFSET 1000",
        2000,
    ),
    (
        "SELECT ?b (COUNT(*) AS ?c) { ?a <knows> ?b } GROUP BY ?b",
        PEOPLE,
    ),
    ("SELECT (COUNT(DISTINCT ?a) AS ?c) { ?a ?p ?o }", 1),
    (
        "SELECT ?b (GROUP_CONCAT(STR(?a)) AS ?c) { ?a <age> ?b } GROUP BY ?b",
        40,
    ),
    ("SELECT ?a { <0> <knows>+ ?a }", PEOPLE),
    ("SELECT * { ?a (<knows>|<age>) ?b }", 2 * PEOPLE),
    ("CONSTRUCT { ?a <old> ?b } { ?a <age> ?b }", PEOPLE),
    ("ASK { <0> <knows>* <none> }", 0),
    (
        "SELECT * { { SELECT ?a ?b { ?a <age> ?b } LIMIT 5000 } { SELECT ?c ?d { ?c <age> ?d } LIMIT 50 } FILTER(?b = ?d) }",
        5000,
    ),
    (
        "SELECT * { ?a <age> ?b OPTIONAL { ?c <age> ?d FILTER(?d = ?b + 39) } }",
        3900 + 10_000,
    ),
    (
        "SELECT * { ?a <age> ?b FILTER(NOT EXISTS { ?c <age> ?d FILTER(?d = ?b + 35) }) }",
        3500,
    ),
];

#[test]
fn a_query_ends_when_it_needs_too_much_memory() {
    let dataset = people();
    for (query, rows) in QUERIES {
        let limited = |bytes| {
            count(
                &QueryEvaluator::new().with_memory_limit(bytes),
                &dataset,
                query,
            )
        };
        assert_eq!(
            count(&QueryEvaluator::new(), &dataset, query).unwrap(),
            rows,
            "{query}"
        );
        assert_eq!(limited(4_000_000).unwrap(), rows, "{query}");
        assert!(
            matches!(limited(4_000), Err(QueryEvaluationError::MemoryLimit)),
            "{query}"
        );
    }
}

#[test]
fn the_memory_can_be_used_again() {
    let dataset = people();
    let one = "{ SELECT DISTINCT ?a { ?a ?p ?o } }";
    let least = (10..30)
        .map(|i| 1 << i)
        .find(|bytes| {
            count(
                &QueryEvaluator::new().with_memory_limit(*bytes),
                &dataset,
                &format!("SELECT * {one}"),
            )
            .is_ok()
        })
        .unwrap();
    let four = [one; 4].join(" UNION ");
    assert_eq!(
        count(
            &QueryEvaluator::new().with_memory_limit(least),
            &dataset,
            &format!("SELECT * {{ {four} }}")
        )
        .unwrap(),
        4 * PEOPLE
    );
}

/// An evaluator that is cancelled when it asks for the `end`th time, and how often it has asked
fn cancelled_at(end: usize) -> (QueryEvaluator, Arc<AtomicUsize>) {
    let checks = Arc::new(AtomicUsize::new(0));
    let token = CancellationToken::with_check({
        let checks = Arc::clone(&checks);
        move || checks.fetch_add(1, Ordering::Relaxed) + 1 >= end
    });
    (QueryEvaluator::new().with_cancellation_token(token), checks)
}

#[test]
fn a_query_ends_wherever_it_is_cancelled() {
    let dataset = people();
    for (query, rows) in QUERIES {
        let (evaluator, checks) = cancelled_at(usize::MAX);
        assert_eq!(count(&evaluator, &dataset, query).unwrap(), rows, "{query}");
        let all = checks.load(Ordering::Relaxed);
        for end in [1, all / 2, all - 1, all] {
            let (evaluator, checks) = cancelled_at(end);
            assert!(
                matches!(
                    count(&evaluator, &dataset, query),
                    Err(QueryEvaluationError::Cancelled)
                ),
                "{query}, cancelled at {end} of {all}"
            );
            assert_eq!(checks.load(Ordering::Relaxed), end, "{query}");
        }
    }
}

#[test]
fn a_few_values_are_looked_up_without_memory() {
    let query = "SELECT * { VALUES ?b { 1 2 3 } OPTIONAL { ?c <age> ?d FILTER(?d = ?b) } }";
    let evaluator = QueryEvaluator::new().with_memory_limit(4_000);
    assert_eq!(count(&evaluator, &people(), query).unwrap(), 300);
}

#[test]
fn the_cancellation_is_checked_for_each_value() {
    let dataset = people();
    for (pattern, checks_for_one) in [
        // 100 people have the age 1, and none of them fulfils the other condition
        (
            "FILTER(EXISTS { ?c <age> ?d FILTER(?d = ?b && ?c = ?d) })",
            100,
        ),
        // Nothing is read
        ("LATERAL { ?c <age> ?d FILTER(?d = ?b / 0) }", 1),
    ] {
        let checks = |times: usize| {
            let (evaluator, checks) = cancelled_at(usize::MAX);
            let values = "1 ".repeat(times);
            let query = format!("SELECT * {{ VALUES ?b {{ {values} }} {pattern} }}");
            assert_eq!(count(&evaluator, &dataset, &query).unwrap(), 0);
            checks.load(Ordering::Relaxed)
        };
        assert!(checks(20) >= checks(10) + 10 * checks_for_one, "{pattern}");
    }
}

#[test]
fn a_page_is_a_part_of_the_sorted_solutions() {
    let dataset = people();
    let pages = |end: &str| {
        let query = parse(&format!(
            "SELECT ?a ?b {{ ?a <age> ?b }} ORDER BY DESC(?b) {end}"
        ));
        let QueryResults::Solutions(solutions) = QueryEvaluator::new()
            .prepare(&query)
            .execute(&dataset)
            .unwrap()
        else {
            unreachable!()
        };
        solutions
            .map(|solution| solution.unwrap().values().to_vec())
            .collect::<Vec<_>>()
    };
    let all = pages("");
    for (start, length) in [(0, 0), (0, 1), (1, 99), (150, 1000), (3990, 20), (5000, 1)] {
        let end = (start + length).min(PEOPLE);
        assert_eq!(
            pages(&format!("LIMIT {length} OFFSET {start}")),
            all.get(start..end).unwrap_or_default(),
        );
    }
}
