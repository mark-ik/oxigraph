#![cfg(test)]

use spargebra::{Query, SparqlParser};
use sparopt::Optimizer;
use std::fmt::Write;
use std::thread;
use std::time::{Duration, Instant};

fn repeat(count: usize, element: impl Fn(usize) -> String) -> String {
    (0..count).fold(String::new(), |mut output, i| {
        write!(&mut output, "{} ", element(i)).unwrap();
        output
    })
}

/// The optimization can't be cancelled, so it must be fast even for the largest queries allowed by the parser.
///
/// The time limit is very high, optimizing them takes minutes or more if the complexity is wrong.
#[test]
fn large_queries_are_quickly_optimized() {
    let nested = |count, start: fn(usize) -> String| {
        format!("?v0 ?p ?o {} {}", repeat(count, start), "}".repeat(count))
    };
    let queries = [
        (
            "star",
            repeat(150, |i| format!("?s <http://e/{i}> ?o{i} .")),
        ),
        (
            "chain",
            repeat(150, |i| format!("?v{i} <http://e/p> ?v{} .", i + 1)),
        ),
        (
            "product",
            repeat(150, |i| format!("?s{i} <http://e/p> ?o{i} .")),
        ),
        (
            "optionals",
            format!(
                "?s ?p ?o {}",
                repeat(150, |i| format!("OPTIONAL {{ ?s <http://e/{i}> ?o{i} }}"))
            ),
        ),
        (
            "unions",
            format!(
                "?s ?p ?o {} {{}}",
                repeat(500, |i| format!("{{ ?s <http://e/{i}> ?o{i} }} UNION"))
            ),
        ),
        (
            "filters",
            format!("?s ?p ?o {}", repeat(500, |i| format!("FILTER(?o != {i})"))),
        ),
        (
            "nested optionals",
            nested(50, |i| {
                format!("OPTIONAL {{ ?v{i} <http://e/p> ?v{} .", i + 1)
            }),
        ),
        (
            "nested optionals with products",
            nested(50, |i| {
                format!(
                    "OPTIONAL {{ ?v{i} <http://e/p> ?v{} . ?x{i} <http://e/p> ?y{i} .",
                    i + 1
                )
            }),
        ),
        (
            "nested unions",
            nested(50, |i| {
                format!(
                    "{{ ?v{i} <http://e/p> ?v{0} }} UNION {{ ?v{i} <http://e/q> ?v{0} .",
                    i + 1
                )
            }),
        ),
    ];
    // The debug mode uses a lot of stack
    let optimize = || {
        for (name, pattern) in queries {
            let query = SparqlParser::new().parse_query(&format!("SELECT * {{ {pattern} }}"));
            let Query::Select { pattern, .. } = query.unwrap() else {
                unreachable!()
            };
            let start = Instant::now();
            Optimizer::optimize_graph_pattern((&pattern).into());
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{name}: {:?}",
                start.elapsed()
            );
        }
    };
    thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(optimize)
        .unwrap()
        .join()
        .unwrap();
}
