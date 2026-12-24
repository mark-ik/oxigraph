//! What is a solution and what is not
#![cfg(test)]

use oxrdf::{Dataset, GraphName, NamedNode, Quad};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;

fn evaluators() -> [QueryEvaluator; 2] {
    [
        QueryEvaluator::new(),
        QueryEvaluator::new().without_optimizations(),
    ]
}

/// The quads are given by the names of their nodes, `-` is the default graph
fn solutions(evaluator: &QueryEvaluator, quads: &[&str], query: &str) -> Vec<String> {
    let node = |name: &str| NamedNode::new_unchecked(format!("http://example.com/{name}"));
    let dataset = quads
        .iter()
        .map(|quad| {
            let names = quad.split(' ').collect::<Vec<_>>();
            let graph_name = match names[3] {
                "-" => GraphName::DefaultGraph,
                name => node(name).into(),
            };
            Quad::new(node(names[0]), node(names[1]), node(names[2]), graph_name)
        })
        .collect::<Dataset>();
    let query = SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(query)
        .unwrap();
    let QueryResults::Solutions(solutions) = evaluator.prepare(&query).execute(&dataset).unwrap()
    else {
        unreachable!()
    };
    let mut solutions = solutions
        .map(|solution| format!("{:?}", solution.unwrap()))
        .collect::<Vec<_>>();
    solutions.sort_unstable();
    solutions
}

#[test]
fn a_graph_that_is_named_twice_is_read_once() {
    let quads = ["a p c g", "b p c g", "a p c h"];
    for (graphs, pattern, count) in [
        ("FROM :g", "?s ?p ?o", 2),
        ("FROM :g FROM :h", "?s ?p ?o", 2),
        ("FROM NAMED :g", "GRAPH ?g { ?s ?p ?o }", 2),
        ("FROM NAMED :g FROM NAMED :h", "GRAPH ?g { ?s ?p ?o }", 3),
        ("FROM NAMED :g", "GRAPH ?g { ?s :p* ?o }", 5),
        ("FROM NAMED :g", "GRAPH ?g { VALUES ?o { 1 } }", 1),
    ] {
        for evaluator in evaluators() {
            let once = format!("SELECT * {graphs} {{ {pattern} }}");
            let twice = format!("SELECT * {graphs} {graphs} {{ {pattern} }}");
            let expected = solutions(&evaluator, &quads, &once);
            assert_eq!(expected.len(), count, "{once}");
            assert_eq!(solutions(&evaluator, &quads, &twice), expected, "{twice}");
        }
    }
}
