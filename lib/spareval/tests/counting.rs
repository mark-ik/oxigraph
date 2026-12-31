//! A dataset might count the quads of a pattern without returning each of them. It can't change the solutions.
#![cfg(test)]

use oxrdf::{Dataset, GraphName, Literal, NamedNode, Quad, Term};
use spareval::{
    CancellationToken, InternalQuad, QuadPlace, QueryEvaluationError, QueryEvaluator, QueryResults,
    QueryableDataset,
};
use spargebra::SparqlParser;
use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;

/// These only need numbers of quads
const COUNTED: [&str; 27] = [
    "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }",
    "SELECT (COUNT(*) AS ?n) (COUNT(?o) AS ?m) { ?s :p0 ?o }",
    "SELECT (COUNT(*) AS ?n) { :n0 :p0 :n1 }",
    "SELECT (COUNT(*) AS ?n) { ?s :none ?o }",
    "SELECT (COUNT(DISTINCT *) AS ?n) { ?s ?p :n1 }",
    "SELECT (COUNT(DISTINCT ?s) AS ?n) (COUNT(DISTINCT ?p) AS ?m) (COUNT(?p) AS ?l) { ?s ?p ?o }",
    "SELECT (COUNT(DISTINCT ?s) AS ?n) { ?s :none ?o }",
    "SELECT (COUNT(DISTINCT ?s) AS ?n) { ?s :p0 :n1 }",
    "SELECT (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } }",
    "SELECT (COUNT(DISTINCT ?g) AS ?n) { GRAPH ?g { ?s ?p ?o } }",
    "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p",
    "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p HAVING(?n > 2) ORDER BY DESC(?n) LIMIT 2",
    "SELECT ?o (COUNT(DISTINCT ?s) AS ?n) (COUNT(?s) AS ?m) { ?s :p1 ?o } GROUP BY ?o",
    "SELECT ?g (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } } GROUP BY ?g",
    "SELECT ?s (COUNT(*) AS ?n) { ?s :none ?o } GROUP BY ?s",
    "SELECT ?p { ?s ?p ?o } GROUP BY ?p",
    "SELECT DISTINCT ?p { ?s ?p ?o }",
    "SELECT DISTINCT ?o { GRAPH :n1 { ?s ?p ?o } }",
    "SELECT DISTINCT ?g { GRAPH ?g { ?s ?p ?o } }",
    "SELECT DISTINCT ?s { ?s :none ?o }",
    "SELECT DISTINCT ?p { ?s ?p ?o } ORDER BY ?p",
    "SELECT DISTINCT ?p { ?s ?p ?o } ORDER BY DESC(?p)",
    "SELECT DISTINCT ?p { ?s ?p ?o } ORDER BY DESC(STRLEN(STR(?p))) STR(?p) LIMIT 1",
    "SELECT (COUNT(*) AS ?n) FROM :n1 { ?s ?p ?o }",
    "SELECT ?p (COUNT(*) AS ?n) FROM NAMED :n1 { GRAPH :n1 { ?s ?p ?o } } GROUP BY ?p",
    "SELECT ?q ?n { VALUES ?q { 1 2 } { SELECT (COUNT(*) AS ?n) { ?s ?p ?o } } }",
    "ASK { { SELECT (COUNT(*) AS ?n) { ?s ?p ?o } } FILTER(?n > 9) }",
];

/// These need the quads
const READ: [&str; 23] = [
    "SELECT ?p (COUNT(DISTINCT ?s) AS ?n) { ?s ?p ?o } GROUP BY ?p",
    "SELECT ?s ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s ?p",
    "SELECT (COUNT(*) AS ?n) { ?s ?p ?s }",
    "SELECT (COUNT(DISTINCT *) AS ?n) { { SELECT ?p { ?s ?p ?o } } }",
    "SELECT (COUNT(*) AS ?n) { GRAPH ?g { ?g ?p ?o } }",
    "SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?s } GROUP BY ?s",
    "SELECT (COUNT(*) AS ?n) (SUM(?o) AS ?m) { ?s ?p ?o }",
    "SELECT (COUNT(?x) AS ?n) { ?s ?p ?o }",
    "SELECT (COUNT(?o + 1) AS ?n) { ?s ?p ?o }",
    "SELECT ?x (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?x",
    "SELECT (COUNT(*) AS ?n) { ?s :p0 ?o . ?o ?p ?t }",
    "SELECT (COUNT(*) AS ?n) { ?s ?p ?o FILTER(isLiteral(?o)) }",
    "SELECT DISTINCT ?s ?p { ?s ?p ?o }",
    "SELECT DISTINCT ?s { ?s ?p ?s }",
    "SELECT DISTINCT ?p { ?s ?p ?o } ORDER BY ?o",
    "SELECT DISTINCT ?p { ?s ?p ?o FILTER(isLiteral(?o)) } ORDER BY ?p",
    "SELECT DISTINCT ?x { ?s ?p ?o }",
    "SELECT (COUNT(*) AS ?n) FROM :n0 FROM :n1 { ?s ?p ?o }",
    "SELECT DISTINCT ?p FROM :n0 FROM :n1 { ?s ?p ?o }",
    "SELECT ?p (COUNT(*) AS ?n) FROM :n0 FROM :n1 { ?s ?p ?o } GROUP BY ?p",
    "SELECT (COUNT(*) AS ?n) FROM NAMED :n1 { GRAPH ?g { ?s ?p ?o } }",
    "SELECT DISTINCT ?g FROM NAMED :n0 FROM NAMED :n1 { GRAPH ?g { ?s ?p ?o } }",
    "SELECT ?s ?n { ?s :p0 :n1 { SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s } }",
];

/// In these a dataset might count for each solution of something else
#[cfg(feature = "sep-0006")]
const IN_A_FOR_LOOP: [&str; 8] = [
    "SELECT * { VALUES ?p { :p0 :p1 :none } LATERAL { SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p } }",
    "SELECT * { VALUES ?p { :p0 :none } LATERAL { SELECT ?o (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?o } }",
    "SELECT * { ?p :p0 ?s LATERAL { SELECT ?s ?p ?n { { SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s } ?s ?p ?o } } }",
    "SELECT * { VALUES ?p { :p0 :p1 :none } LATERAL { SELECT DISTINCT ?p { ?s ?p ?o } } }",
    "SELECT * { ?s :p0 ?o LATERAL { SELECT DISTINCT ?p { ?s ?p ?o } } }",
    "SELECT * { VALUES ?g { :n0 :n1 :none } LATERAL { GRAPH ?g { SELECT DISTINCT ?p { ?s ?p ?o } } } }",
    "SELECT * { VALUES ?g { :n0 :n1 :none } LATERAL { GRAPH ?g { SELECT (COUNT(*) AS ?n) { ?s ?p ?o } } } }",
    "SELECT * { ?s :p0 ?t FILTER(EXISTS { { SELECT ?s (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?s } FILTER(?n > 2) }) }",
];

type InternalTerm<'a> = <&'a Dataset as QueryableDataset<'a>>::InternalTerm;

#[derive(Clone, Copy)]
struct Counting<'a> {
    dataset: &'a Dataset,
    can_count: bool,
    /// How often quads are read
    reads: &'a Cell<usize>,
    cancel_on_end: Option<&'a CancellationToken>,
}

impl<'a> QueryableDataset<'a> for Counting<'a> {
    type InternalTerm = InternalTerm<'a>;
    type Error = Infallible;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&InternalTerm<'a>>,
        predicate: Option<&InternalTerm<'a>>,
        object: Option<&InternalTerm<'a>>,
        graph_name: Option<Option<&InternalTerm<'a>>>,
    ) -> impl Iterator<Item = Result<InternalQuad<InternalTerm<'a>>, Infallible>> + use<'a> {
        self.reads.set(self.reads.get() + 1);
        (self.dataset).internal_quads_for_pattern(subject, predicate, object, graph_name)
    }

    fn internalize_term(&self, term: Term) -> Result<InternalTerm<'a>, Infallible> {
        self.dataset.internalize_term(term)
    }

    fn externalize_term(&self, term: InternalTerm<'a>) -> Result<Term, Infallible> {
        self.dataset.externalize_term(term)
    }

    fn count_internal_quads(
        &self,
        subject: Option<&InternalTerm<'a>>,
        predicate: Option<&InternalTerm<'a>>,
        object: Option<&InternalTerm<'a>>,
        graph_name: Option<Option<&InternalTerm<'a>>>,
    ) -> Option<Result<u64, Infallible>> {
        let quads =
            (self.dataset).internal_quads_for_pattern(subject, predicate, object, graph_name);
        self.can_count.then(|| {
            Ok(quads
                .filter(|r| {
                    graph_name.is_some() || r.as_ref().is_ok_and(|q| q.graph_name.is_some())
                })
                .count() as u64)
        })
    }

    fn count_internal_quads_by(
        &self,
        subject: Option<&InternalTerm<'a>>,
        predicate: Option<&InternalTerm<'a>>,
        object: Option<&InternalTerm<'a>>,
        graph_name: Option<Option<&InternalTerm<'a>>>,
        place: QuadPlace,
    ) -> Option<impl Iterator<Item = Result<(InternalTerm<'a>, u64), Infallible>> + use<'a>> {
        if !self.can_count {
            return None;
        }
        // The place is never one that the pattern sets
        assert!(match place {
            QuadPlace::Subject => subject.is_none(),
            QuadPlace::Predicate => predicate.is_none(),
            QuadPlace::Object => object.is_none(),
            QuadPlace::GraphName => graph_name.is_none(),
        });
        let mut counts = HashMap::new();
        for quad in
            (self.dataset).internal_quads_for_pattern(subject, predicate, object, graph_name)
        {
            let Ok(quad) = quad;
            if graph_name.is_none() && quad.graph_name.is_none() {
                continue;
            }
            let term = match place {
                QuadPlace::Subject => quad.subject,
                QuadPlace::Predicate => quad.predicate,
                QuadPlace::Object => quad.object,
                QuadPlace::GraphName => quad.graph_name?,
            };
            *counts.entry(term).or_insert(0) += 1;
        }
        let token = self.cancel_on_end;
        Some(
            counts
                .into_iter()
                .map(Ok)
                .chain(std::iter::from_fn(move || {
                    if let Some(token) = token {
                        token.cancel();
                    }
                    None
                })),
        )
    }
}

fn dataset() -> Dataset {
    let node = |name: String| NamedNode::new_unchecked(format!("http://example.com/{name}"));
    (0..60_i32)
        .map(|i| {
            let object = if i % 7 == 0 {
                Term::from(Literal::from(i % 3))
            } else {
                node(format!("n{}", i % 5)).into()
            };
            let graph_name = match i % 4 {
                0 => GraphName::from(node(format!("n{}", i % 8 / 4))),
                _ => GraphName::DefaultGraph,
            };
            let predicate = node(format!("p{}", i % 11 % 3));
            Quad::new(node(format!("n{}", i % 6)), predicate, object, graph_name)
        })
        .collect()
}

/// The solutions, and how often quads were read for them
fn evaluate(evaluator: &QueryEvaluator, query: &str, can_count: bool) -> (Vec<String>, usize) {
    let ordered = query.contains("ORDER BY ?p")
        || query.contains("ORDER BY DESC(STRLEN")
        || query.contains("ORDER BY DESC(?p)");
    let query = SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(query)
        .unwrap();
    let dataset = dataset();
    let reads = Cell::new(0);
    let mut solutions = match evaluator
        .prepare(&query)
        .execute(Counting {
            dataset: &dataset,
            can_count,
            reads: &reads,
            cancel_on_end: None,
        })
        .unwrap()
    {
        QueryResults::Solutions(solutions) => solutions
            .map(|solution| format!("{:?}", solution.unwrap()))
            .collect::<Vec<_>>(),
        QueryResults::Boolean(answer) => vec![answer.to_string()],
        QueryResults::Graph(_) => unreachable!(),
    };
    // Preserve deterministic projected order in these comparisons.
    if !ordered {
        solutions.sort_unstable();
    }
    (solutions, reads.get())
}

fn assert_same_solutions(query: &str) -> usize {
    let plain = QueryEvaluator::new().without_optimizations();
    let (expected, _) = evaluate(&plain, query, false);
    assert_eq!(evaluate(&plain, query, true).0, expected, "{query}");
    let (solutions, _) = evaluate(&QueryEvaluator::new(), query, false);
    assert_eq!(solutions, expected, "{query}");
    let (solutions, reads) = evaluate(&QueryEvaluator::new(), query, true);
    assert_eq!(solutions, expected, "{query}");
    reads
}

#[test]
fn nothing_is_read_if_numbers_are_enough() {
    for query in COUNTED {
        assert_eq!(assert_same_solutions(query), 0, "{query}");
    }
}

#[test]
fn everything_else_is_read() {
    for query in READ {
        assert_ne!(assert_same_solutions(query), 0, "{query}");
    }
}

#[cfg(feature = "sep-0006")]
#[test]
fn counting_in_a_for_loop_uses_its_variables() {
    for query in IN_A_FOR_LOOP {
        assert_same_solutions(query);
    }
}

#[test]
fn counting_stops_if_it_is_cancelled() {
    for query in [
        "SELECT (COUNT(*) AS ?n) { ?s ?p ?o }",
        "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p",
        "SELECT DISTINCT ?p { ?s ?p ?o }",
    ] {
        let query = SparqlParser::new().parse_query(query).unwrap();
        let dataset = dataset();
        let reads = Cell::new(0);
        let token = CancellationToken::new();
        token.cancel();
        let evaluator = QueryEvaluator::new().with_cancellation_token(token);
        let results = evaluator
            .prepare(&query)
            .execute(Counting {
                dataset: &dataset,
                can_count: true,
                reads: &reads,
                cancel_on_end: None,
            })
            .unwrap();
        let QueryResults::Solutions(mut solutions) = results else {
            unreachable!()
        };
        assert!(matches!(
            solutions.next(),
            Some(Err(QueryEvaluationError::Cancelled))
        ));
    }
}

#[test]
fn a_cancelled_count_is_not_a_successful_end_of_input() {
    let dataset = dataset();
    for text in [
        "SELECT DISTINCT ?p { ?s ?p <urn:absent> }",
        "SELECT ?p (COUNT(*) AS ?n) { ?s ?p ?o } GROUP BY ?p",
        "SELECT (COUNT(DISTINCT ?p) AS ?n) { ?s ?p ?o }",
    ] {
        let query = SparqlParser::new().parse_query(text).unwrap();
        let reads = Cell::new(0);
        let token = CancellationToken::new();
        let evaluator = QueryEvaluator::new().with_cancellation_token(token.clone());
        let results = evaluator
            .prepare(&query)
            .execute(Counting {
                dataset: &dataset,
                can_count: true,
                reads: &reads,
                cancel_on_end: Some(&token),
            })
            .unwrap();
        let QueryResults::Solutions(mut solutions) = results else {
            unreachable!()
        };
        let result = solutions.try_for_each(|s| s.map(|_| ()));
        assert!(
            matches!(result, Err(QueryEvaluationError::Cancelled)),
            "{text}: {result:?}"
        );
        assert_eq!(reads.get(), 0);
    }
}

#[test]
fn do_not_move_custom_sort_functions_past_distinct() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&calls);
    let evaluator =
        QueryEvaluator::new().with_custom_function(spargebra::vocab::sparql::STR, move |args| {
            count.fetch_add(1, Ordering::Relaxed);
            args.first().cloned()
        });
    let text = "SELECT DISTINCT ?p { ?s ?p ?o } ORDER BY DESC(STRLEN(STR(?p))) STR(?p)";
    let expected = evaluate(&evaluator, text, false).0;
    let expected_calls = calls.swap(0, Ordering::Relaxed);
    assert!(expected_calls > expected.len());
    let (actual, reads) = evaluate(&evaluator, text, true);
    assert_eq!(expected, actual);
    assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
    assert_ne!(reads, 0);
}
