//! A query that was written out and parsed again has the same solutions
#![cfg(test)]

use oxrdf::{Dataset, GraphName, NamedNode, Quad};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::{Query, SparqlParser};

fn node(name: &str) -> NamedNode {
    NamedNode::new_unchecked(format!("http://example.com/{name}"))
}

fn solutions(dataset: &Dataset, query: &Query) -> Vec<String> {
    let evaluator = QueryEvaluator::new();
    let QueryResults::Solutions(solutions) = evaluator.prepare(query).execute(dataset).unwrap()
    else {
        unreachable!()
    };
    let mut solutions = solutions
        .map(|solution| {
            let solution = solution.unwrap();
            let mut values = solution
                .iter()
                .map(|(variable, value)| format!("{variable}={value}"))
                .collect::<Vec<_>>();
            values.sort_unstable();
            values.join(" ")
        })
        .collect::<Vec<_>>();
    solutions.sort_unstable();
    solutions
}

/// Each number of solutions is another one if the text is read in another way
#[test]
fn the_text_of_a_query_has_the_same_solutions() {
    let dataset = ["a p b", "a p c", "a q b", "a q d", "b p c", "c r d"]
        .iter()
        .map(|triple| {
            let names = triple.split(' ').map(node).collect::<Vec<_>>();
            let [s, p, o] = <[_; 3]>::try_from(names).unwrap();
            Quad::new(s, p, o, GraphName::DefaultGraph)
        })
        .collect::<Dataset>();
    for (query, count) in [
        ("SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } ?s :q ?x }", 4),
        (
            "SELECT * { { { ?s :p ?o FILTER(!BOUND(?x)) } FILTER(?o != :d) } ?s :q ?x }",
            4,
        ),
        (
            "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } OPTIONAL { ?s :q ?x } }",
            5,
        ),
        (
            "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } MINUS { ?s :q ?o } ?s :q ?x }",
            2,
        ),
        (
            "SELECT * { { ?s :p ?o FILTER(!BOUND(?x)) } BIND(1 AS ?x) ?s :p ?y }",
            5,
        ),
        (
            "SELECT * { { ?s :p ?o FILTER NOT EXISTS { ?s :q ?x } } ?s :p ?x }",
            1,
        ),
        (
            "SELECT * { ?s :p ?o OPTIONAL { { ?s :q ?x FILTER(!BOUND(?o)) } } }",
            5,
        ),
        (
            "SELECT * { ?s :p ?o OPTIONAL { { ?s :q ?x FILTER(!BOUND(?o)) } FILTER(?o = :b) } }",
            4,
        ),
        (
            "SELECT * { ?s :p ?o { { ?s :q ?x OPTIONAL { ?o :r ?y } } { ?s :q ?z } } }",
            4,
        ),
        (
            "SELECT * { ?s :p ?o { { ?s :q ?x MINUS { ?o :r ?y } } { ?s :q ?z } } }",
            8,
        ),
        (
            "SELECT * { ?s :p ?o { { ?s :q ?x BIND(BOUND(?o) AS ?y) } { ?s :q ?z } } FILTER(?y) }",
            0,
        ),
        ("SELECT ?s { SELECT DISTINCT ?s ?o { ?s :p ?o } }", 3),
        ("SELECT ?s { SELECT ?s ?o { ?s :p ?o } LIMIT 2 } LIMIT 1", 1),
        (
            "SELECT ?s { SELECT ?s ?o { ?s ?p ?o } OFFSET 3 } OFFSET 2",
            1,
        ),
        ("SELECT * { ?s :p ?o FILTER((1 + 2) * 3 = 9) }", 3),
        ("SELECT * { ?s :p ?o FILTER(5 - (3 - 1) = 3) }", 3),
        ("SELECT * { ?s :p ?o FILTER(-(1 + 2) = -3) }", 3),
    ] {
        let parser = || SparqlParser::new().with_prefix("", "http://example.com/");
        let query = parser().unwrap().parse_query(query).unwrap();
        let text = query.to_string();
        let parsed = parser().unwrap().parse_query(&text).unwrap();
        let expected = solutions(&dataset, &query);
        assert_eq!(expected.len(), count, "{text}");
        assert_eq!(solutions(&dataset, &parsed), expected, "{text}");
    }
}
