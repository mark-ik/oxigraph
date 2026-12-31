//! The planner chooses how to evaluate a query from what the dataset estimates. No choice may change the solutions.
#![cfg(test)]
#![cfg(feature = "sep-0006")]

mod estimates;

use estimates::{Estimates, WithEstimates};
use oxiri::Iri;
use oxrdf::{Dataset, GraphName, Literal, NamedNode, Quad, Term, Variable};
use sparesults::QuerySolution;
use spareval::{QueryEvaluator, QueryResults, QuerySolutionIter, ServiceHandler};
use spargebra::SparqlParser;
use spargebra::algebra::QueryExpression;
use std::convert::Infallible;
use std::iter::{once, repeat_with};
use std::panic::catch_unwind;
use std::sync::Arc;

const QUERIES: [&str; 44] = [
    // Joins
    "?a :p0 ?b . ?b :p1 ?c . ?c :p2 ?d",
    "?a :p0 ?b . ?b :p1 ?c . ?c :p2 ?a . ?a ?p :n1",
    "?a :p0 ?b . ?c :p1 ?d",
    "?a ?p ?b . ?b ?p ?c . VALUES (?a ?c) { (:n0 UNDEF) (UNDEF :n1) (:n2 :n3) (:n9 :n1) }",
    "?a :p0 ?b . ?b :p0* ?c . ?c :p1 ?d",
    "?a :p0/:p1 ?b . ?a (:p0|:p2)+ ?b . ?b ?p 1",
    "GRAPH ?g { ?a :p0 ?b . ?b ?p ?c } ?c :p1 ?d",
    "GRAPH :n0 { ?a :p0 ?b } GRAPH ?b { ?a ?p ?c }",
    "?a :p0 ?b FILTER(?b = :n1 || ?b < 2) . ?b ?p ?c FILTER(?c != ?a)",
    "{ ?a :p0 ?b } UNION { ?b :p1 ?a } ?b ?p ?c",
    "{ ?a :p0 ?b } UNION { ?a :p1 ?c } ?a ?p ?b",
    "?a :p0 ?b BIND(?b AS ?c) { ?c :p1 ?d BIND(?a AS ?e) }",
    // OPTIONAL
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c } ?c :p2 ?d",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c } OPTIONAL { ?c :p2 ?d } OPTIONAL { ?d ?p ?a }",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c FILTER(?a != ?c) }",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c OPTIONAL { ?a :p2 ?c } }",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c . ?c :p2 ?d . ?d ?p ?e }",
    "?a :p0 ?b OPTIONAL { ?c :p1 ?d OPTIONAL { ?b :p2 ?d } } ?d ?p ?e",
    "OPTIONAL { ?b ?a 1 } OPTIONAL { ?a :p1 ?c . :n2 :p0 :n2 } { ?c :p1 0 } UNION { } ?d :p0 ?a",
    "OPTIONAL { ?a :p0/:p1 1 } :n0 ?c 0 { OPTIONAL { OPTIONAL { :n3 :p1 ?a } ?a :p1 ?c } } UNION { }",
    "{ ?d :p1+ ?b . :n0 :p1 1 } UNION { OPTIONAL { ?e ?c ?a } } { ?a (:p1/:p0)? ?c } UNION { ?b :p0/:p1 ?e . :n3 :p1 ?a }",
    // MINUS and EXISTS
    "?a :p0 ?b MINUS { ?b :p1 ?c . ?c ?p ?a }",
    "?a :p0 ?b MINUS { ?c :p1 ?d }",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c } MINUS { ?c ?p ?a }",
    "?a :p0 ?b FILTER(EXISTS { ?b :p1 ?c . ?c ?p ?a })",
    "?a :p0 ?b FILTER(NOT EXISTS { ?b :p1 ?c MINUS { ?a ?p ?c } })",
    "?a :p0 ?b FILTER(EXISTS { ?b :p1 ?c OPTIONAL { ?a ?p ?c } FILTER(BOUND(?p)) })",
    "?a :p0 ?b OPTIONAL { ?b :p1 ?c FILTER(EXISTS { ?a ?p ?c . ?c :p2 ?d }) }",
    // Subqueries
    "?a :p0 ?b { SELECT DISTINCT ?b { ?b ?p ?c . ?c :p1 ?d } }",
    "?a :p0 ?b { SELECT ?b (COUNT(*) AS ?n) { ?b ?p ?c . ?c ?q ?d } GROUP BY ?b }",
    "?a :p0 ?b { SELECT (COUNT(?c) AS ?n) { ?b ?p ?c . ?c :p1 ?a } }",
    "?a :p0 ?b { SELECT ?b ?c { ?b :p1 ?c } ORDER BY ?b ?c LIMIT 2 }",
    "?a :p0 ?b { SELECT ?b { ?b :p1 ?a . ?a ?p ?c } }",
    "{ SELECT ?a (MAX(?b) AS ?m) { ?a :p0 ?b } GROUP BY ?a } ?a :p0 ?m . ?m ?p ?c",
    "{ SELECT ?a ?c { ?a :p0 ?b } GROUP BY ?a VALUES ?c { 1 2 } }",
    "?d :p1 ?a { SELECT ?a ?c (COUNT(?b) AS ?n) { ?a ?p ?b } GROUP BY ?a VALUES (?a ?c) { (:n0 1) (UNDEF 2) } }",
    "GRAPH :n1 { { SELECT ?a ?c { ?a ?p ?b } GROUP BY ?a VALUES ?c { :n1 :n2 } } ?c ?q ?d }",
    "OPTIONAL { ?a :p0 ?b } { SELECT ?a { ?c :p1 ?d } GROUP BY ?d VALUES (?a ?d) { (1 UNDEF) } }",
    // Several of them
    "GRAPH ?a { OPTIONAL { :n0 :p2 ?c . ?a :p1 ?b } ?c :p0* ?e } OPTIONAL { ?d ?a ?e . ?d :p1 1 . ?c :p1 0 }",
    "{ OPTIONAL { :n3 :p1 ?b . ?b :p1 ?e } ?d :p0|:p1 ?d } ?e ?c 0 . { ?e ?b 2 } UNION { OPTIONAL { :n3 :p0 ?c } }",
    "?a :p0 ?b { ?b :p1 ?c MINUS { ?c :p2 ?a } } UNION { SELECT DISTINCT ?b { ?b :p2 ?a } } ?b ?p ?d",
    "?a :p0 ?b LATERAL { ?b :p1 ?c . ?c ?p ?d OPTIONAL { ?d ?q ?a } }",
    "?a :p0 ?b LATERAL { SELECT ?b ?c { ?b ?p ?c } ORDER BY ?c LIMIT 1 } ?c ?q ?d",
    "GRAPH ?g { ?a :p0 ?b MINUS { ?b ?p ?a } OPTIONAL { ?b :p1 ?c FILTER(?g != ?c) } }",
];

fn dataset() -> Dataset {
    let node = |i: u32| NamedNode::new_unchecked(format!("http://example.com/n{i}"));
    let mut state = 12_345_u32;
    let mut random = |end: u32| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (state >> 16) % end
    };
    let random_quad = || {
        let subject = node(random(4));
        let predicate = NamedNode::new_unchecked(format!("http://example.com/p{}", random(3)));
        let object = if random(5) == 0 {
            Term::from(Literal::from(i64::from(random(3))))
        } else {
            node(random(4)).into()
        };
        let graph_name = match random(8) {
            0 => GraphName::from(node(0)),
            1 => node(1).into(),
            _ => GraphName::DefaultGraph,
        };
        Quad::new(subject, predicate, object, graph_name)
    };
    repeat_with(random_quad).take(34).collect()
}

fn solutions(evaluator: &QueryEvaluator, pattern: &str, dataset: WithEstimates<'_>) -> Vec<String> {
    let query = SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(&format!("SELECT * {{ {pattern} }}"))
        .unwrap();
    let results = evaluator.prepare(&query).execute(dataset).unwrap();
    let QueryResults::Solutions(solutions) = results else {
        unreachable!()
    };
    let mut solutions = solutions
        .map(|solution| format!("{:?}", solution.unwrap()))
        .collect::<Vec<_>>();
    solutions.sort_unstable();
    solutions
}

#[test]
fn estimates_do_not_change_the_solutions() {
    let dataset = dataset();
    let mut not_empty = 0;
    for query in QUERIES {
        let expected = solutions(
            &QueryEvaluator::new().without_optimizations(),
            query,
            WithEstimates::new(&dataset, Estimates::Unknown),
        );
        not_empty += usize::from(!expected.is_empty());
        for estimates in [Estimates::Unknown, Estimates::Exact]
            .into_iter()
            .chain((0..50).map(Estimates::Random))
        {
            let actual = catch_unwind(|| {
                solutions(
                    &QueryEvaluator::new(),
                    query,
                    WithEstimates::new(&dataset, estimates),
                )
            });
            assert_eq!(
                actual.as_ref().ok(),
                Some(&expected),
                "{query} with {estimates:?}"
            );
        }
    }
    assert!(not_empty > 30, "Only {not_empty} queries have solutions");
}

/// Answers ?a = :n0 and ?a = :n1
struct TwoNodes;

impl ServiceHandler for TwoNodes {
    type Error = Infallible;

    fn handle(
        &self,
        _: &QueryExpression,
        _: Option<&Iri<oxstr::OxString>>,
    ) -> Result<QuerySolutionIter<'static>, Infallible> {
        let variables = Arc::from([Variable::new_unchecked("a")]);
        Ok(QuerySolutionIter::new(
            Arc::clone(&variables),
            ["http://example.com/n0", "http://example.com/n1"].map(|node| {
                Ok(QuerySolution::new(
                    Arc::clone(&variables),
                    vec![Some(NamedNode::new_unchecked(node).into())],
                )
                .unwrap())
            }),
        ))
    }
}

#[test]
fn a_service_keeps_the_graph() {
    let node = |name| NamedNode::new_unchecked(format!("http://example.com/{name}"));
    let quad = Quad::new(node("n0"), node("p0"), node("n2"), node("g"));
    let dataset = once(quad).collect::<Dataset>();
    let evaluator = || QueryEvaluator::new().with_service_handler(node("s"), TwoNodes);
    for query in [
        "GRAPH :g { SERVICE :s { ?a ?p ?b } FILTER(EXISTS { ?a :p0 ?c }) }",
        "GRAPH :g { SERVICE :s { ?a ?p ?b } OPTIONAL { ?a :p0 ?c } FILTER(BOUND(?c)) }",
        "GRAPH :g { SERVICE :s { ?a ?p ?b } LATERAL { ?a :p0 ?c } }",
    ] {
        for evaluator in [evaluator(), evaluator().without_optimizations()] {
            let dataset = WithEstimates::new(&dataset, Estimates::Exact);
            assert_eq!(solutions(&evaluator, query, dataset).len(), 1, "{query}");
        }
    }
}

#[test]
fn a_service_does_not_know_the_outer_variables() {
    let node = |name| NamedNode::new_unchecked(format!("http://example.com/{name}"));
    let quad = Quad::new(node("n2"), node("p0"), node("n1"), GraphName::DefaultGraph);
    let dataset = once(quad).collect::<Dataset>();
    let evaluator = || QueryEvaluator::new().with_service_handler(node("s"), TwoNodes);
    // There, ?b has no value, so ?c has none
    for query in [
        "?b :p0 ?a SERVICE :s { ?a ?p ?q BIND(?b AS ?c) } OPTIONAL { ?b :p0 ?c } FILTER(?c = :n1)",
        "?b :p0 ?a LATERAL { SERVICE :s { ?a ?p ?q BIND(?b AS ?c) } } FILTER(!BOUND(?c))",
        "?b :p0 ?c SERVICE SILENT :unknown { ?a ?p ?q } FILTER(!BOUND(?a))",
    ] {
        for evaluator in [evaluator(), evaluator().without_optimizations()] {
            let dataset = WithEstimates::new(&dataset, Estimates::Exact);
            assert_eq!(solutions(&evaluator, query, dataset).len(), 1, "{query}");
        }
    }
}

#[test]
fn volatile_bind_runs_before_the_join_duplicates_rows() {
    let iri = |s: &str| NamedNode::new(format!("http://example.com/{s}")).unwrap();
    let mut dataset = Dataset::new();
    for (s, p, count) in [
        ("s0", "p", 2),
        ("s0", "q", 1),
        ("s1", "q", 1),
        ("s2", "q", 1),
        ("s0", "r", 4),
        ("s", "p", 2),
    ] {
        for i in 0..count {
            dataset.insert(Quad::new(
                iri(s),
                iri(p),
                Literal::from(i64::from(i)),
                GraphName::DefaultGraph,
            ));
        }
    }
    let query = SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(
            "SELECT ?a ?w WHERE { { ?s :p ?a ; :q ?b . BIND(STR(UUID()) AS ?w) } ?s :r ?c }",
        )
        .unwrap();
    for estimates in [Estimates::Unknown, Estimates::Exact]
        .into_iter()
        .chain((0..50).map(Estimates::Random))
    {
        let QueryResults::Solutions(rows) = QueryEvaluator::new()
            .prepare(&query)
            .execute(WithEstimates::new(&dataset, estimates))
            .unwrap()
        else {
            unreachable!()
        };
        let ids: Vec<_> = rows
            .map(|row| {
                let row = row.unwrap();
                (row.get("a").unwrap().clone(), row.get("w").unwrap().clone())
            })
            .collect();
        assert_eq!(ids.len(), 8);
        for (a, id) in &ids {
            for (other, b) in &ids {
                assert_eq!(a == other, id == b, "{estimates:?}");
            }
        }
    }
}

#[test]
fn names_outside_a_subquery_do_not_bind_hidden_variables() {
    let dataset = Dataset::new();
    for (projection, count) in [("?x", 2), ("?n ?x", 0)] {
        let pattern = format!(
            "VALUES ?n {{ 7 }} LATERAL {{ SELECT {projection} {{ VALUES ?x {{ 1 2 }} FILTER(!BOUND(?n)) }} }}"
        );
        let run = |evaluator: QueryEvaluator| {
            solutions(
                &evaluator,
                &pattern,
                WithEstimates::new(&dataset, Estimates::Exact),
            )
        };
        let expected = run(QueryEvaluator::new().without_optimizations());
        assert_eq!(expected.len(), count, "{pattern}");
        assert_eq!(run(QueryEvaluator::new()), expected, "{pattern}");
    }
}
