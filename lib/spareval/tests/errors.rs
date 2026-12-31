//! Errors must never be lost and nothing must be read after a cancellation
#![cfg(test)]

use oxrdf::Term;
use spareval::{
    CancellationToken, InternalQuad, QueryEvaluationError, QueryEvaluator, QueryResults,
    QueryableDataset,
};
use spargebra::SparqlParser;
use std::cell::Cell;
use std::io;
use std::rc::Rc;

const SIZE: u32 = 1000;

/// Each lookup returns `SIZE` triples. Something goes wrong after `reads_before` of them.
struct TestDataset {
    reads: Rc<Cell<u32>>,
    reads_before: u32,
    token: Option<CancellationToken>,
}

impl<'a> QueryableDataset<'a> for TestDataset {
    type InternalTerm = Term;
    type Error = io::Error;

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        _: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Result<InternalQuad<Term>, io::Error>> + use<'a> {
        let reads = Rc::clone(&self.reads);
        let reads_before = self.reads_before;
        let token = self.token.clone();
        let (subject, predicate, object) = (subject.cloned(), predicate.cloned(), object.cloned());
        (0..SIZE).map(move |i| {
            reads.set(reads.get() + 1);
            if reads.get() > reads_before {
                if let Some(token) = &token {
                    token.cancel();
                } else {
                    return Err(io::Error::other("read failed"));
                }
            }
            let term = |t: &Option<Term>| {
                t.clone()
                    .unwrap_or_else(|| Term::from(oxrdf::Literal::from(i)))
            };
            Ok(InternalQuad {
                subject: term(&subject),
                predicate: term(&predicate),
                object: term(&object),
                graph_name: None,
            })
        })
    }

    fn internalize_term(&self, term: Term) -> Result<Term, io::Error> {
        Ok(term)
    }

    fn externalize_term(&self, term: Term) -> Result<Term, io::Error> {
        Ok(term)
    }
}

/// Runs the query until its first error and returns it with the number of reads
fn first_error(
    query: &str,
    reads_before: u32,
    cancel: bool,
) -> (Option<QueryEvaluationError>, u32) {
    let reads = Rc::new(Cell::new(0));
    let token = CancellationToken::new();
    let dataset = TestDataset {
        reads: Rc::clone(&reads),
        reads_before,
        token: cancel.then(|| token.clone()),
    };
    let query = SparqlParser::new().parse_query(query).unwrap();
    let error = match QueryEvaluator::new()
        .with_cancellation_token(token)
        .prepare(&query)
        .execute(dataset)
    {
        Ok(QueryResults::Solutions(mut solutions)) => solutions.find_map(Result::err),
        Ok(QueryResults::Graph(mut triples)) => triples.find_map(Result::err),
        Ok(QueryResults::Boolean(_)) => None,
        Err(error) => Some(error),
    };
    (error, reads.get())
}

const QUERIES: [&str; 20] = [
    "SELECT * WHERE { ?s ?p ?o }",
    "SELECT * WHERE { ?s ?p ?o } OFFSET 100000",
    "SELECT * WHERE { ?s ?p ?o } ORDER BY ?o",
    "SELECT DISTINCT ?p WHERE { ?s ?p ?o }",
    "SELECT REDUCED ?p WHERE { ?s ?p ?o }",
    "SELECT (COUNT(*) AS ?c) WHERE { ?s ?p ?o }",
    "SELECT ?s (COUNT(DISTINCT ?o) AS ?c) WHERE { ?s ?p ?o } GROUP BY ?s",
    "SELECT * WHERE { ?s ?p ?o FILTER(?o = 1000000) }",
    "SELECT * WHERE { ?s ?p ?o MINUS { ?s <urn:p> ?q } }",
    "SELECT * WHERE { ?s ?p ?o MINUS { ?x <urn:p> ?y } }",
    "SELECT * WHERE { ?s ?p ?o OPTIONAL { ?s <urn:p> ?q } }",
    "SELECT * WHERE { { ?s ?p ?o } { SELECT ?s (1 AS ?one) WHERE { ?s <urn:p> ?q } } }",
    "SELECT * WHERE { { ?s ?p ?o } { SELECT ?x WHERE { ?x <urn:p> ?q } } }",
    "SELECT * WHERE { ?s <urn:p>+ ?o }",
    "SELECT * WHERE { <urn:s> (<urn:p>/<urn:q>)* ?o }",
    "SELECT * WHERE { VALUES ?s { 1 2 3 4 5 } FILTER EXISTS { ?s ?p ?o FILTER(?o = 1000000) } }",
    "SELECT * WHERE { VALUES ?s { 1 2 3 4 5 } FILTER NOT EXISTS { ?s ?p ?o FILTER(?o = 1000000) } }",
    "SELECT (EXISTS { ?s ?p ?o FILTER(?o = 1000000) } AS ?e) WHERE {}",
    "ASK { ?s ?p ?o FILTER(?o = 1000000) }",
    "CONSTRUCT { ?s <urn:p> ?o } WHERE { ?s <urn:p> ?o FILTER(?o = 1000000) }",
];

#[test]
fn a_failed_read_is_an_error_of_the_query() {
    let mut failures = Vec::new();
    for query in QUERIES {
        for reads_before in [0, 1, 500] {
            let (error, _) = first_error(query, reads_before, false);
            if !matches!(error, Some(QueryEvaluationError::Dataset(_))) {
                failures.push(format!(
                    "{query}, failure after {reads_before} reads: {error:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_failure_of_the_last_read_is_an_error_of_the_query() {
    for query in [
        "SELECT * WHERE { ?s ?p ?o FILTER(EXISTS { ?s <urn:q> ?q }) }",
        "SELECT * WHERE { ?s ?p ?o FILTER(?p = <urn:p> && EXISTS { ?s <urn:q> ?q }) }",
    ] {
        let (error, reads) = first_error(query, u32::MAX, false);
        assert!(error.is_none(), "{query}: {error:?}");
        let (error, _) = first_error(query, reads - 1, false);
        assert!(
            matches!(error, Some(QueryEvaluationError::Dataset(_))),
            "{query}, failure after {} reads: {error:?}",
            reads - 1
        );
    }
}

#[test]
fn nothing_is_read_after_a_failure_in_exists() {
    let values = "<urn:s> ".repeat(100);
    let query =
        format!("SELECT * WHERE {{ VALUES ?s {{ {values} }} FILTER(EXISTS {{ ?s <urn:p> ?o }}) }}");
    let (error, reads) = first_error(&query, 50, false);
    assert!(
        matches!(error, Some(QueryEvaluationError::Dataset(_))),
        "{error:?}"
    );
    assert_eq!(reads, 51);
}

#[test]
fn nothing_is_read_after_a_cancellation() {
    let mut failures = Vec::new();
    for query in QUERIES {
        for reads_before in [0, 1, 500] {
            let (error, reads) = first_error(query, reads_before, true);
            if !matches!(error, Some(QueryEvaluationError::Cancelled)) || reads > reads_before + 10
            {
                failures.push(format!(
                    "{query}, cancelled after {reads_before} reads: {error:?} and {reads} reads"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn repeated_value_probes_stop_at_the_first_hit_and_propagate_later_errors() {
    for negation in ["", "NOT"] {
        let query = |values: &str| {
            format!(
                "SELECT ?b {{ VALUES ?b {{ {values} }} FILTER({negation} EXISTS {{ ?c <urn:age> ?d FILTER(?d = ?b) }}) }}"
            )
        };
        // Three ordinary reads, then reuse the first candidate. Do not
        // consume the failing tail just to populate an index.
        let (error, reads) = first_error(&query("0 0 0 0 0 0"), 4, false);
        assert!(error.is_none(), "{error:?}");
        assert_eq!(reads, 4);
        let (error, reads) = first_error(&query("0 0 0 0 0 1"), 4, false);
        assert!(matches!(error, Some(QueryEvaluationError::Dataset(_))));
        assert_eq!(reads, 5);
        let (error, reads) = first_error(&query("0 0 0 0 0 1"), 4, true);
        assert!(matches!(error, Some(QueryEvaluationError::Cancelled)));
        assert_eq!(reads, 5);
    }
}
