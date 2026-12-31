#![cfg(test)]

use oxrdf::Dataset;
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;

#[test]
fn concatenation_across_a_multibyte_boundary_keeps_empty_terms() {
    let separator = "\u{1f3b8}";
    let a = "a".repeat((1 << 16) - 1);
    let text = format!(
        r#"SELECT (GROUP_CONCAT(?x; SEPARATOR="{separator}") AS ?v) WHERE {{ VALUES ?x {{ "{a}" "" }} }}"#
    );
    let query = SparqlParser::new().parse_query(&text).unwrap();
    let data = Dataset::new();
    let QueryResults::Solutions(mut rows) = QueryEvaluator::new()
        .prepare(&query)
        .execute(&data)
        .unwrap()
    else {
        unreachable!()
    };
    let row = rows.next().unwrap().unwrap();
    let v = row.get("v").unwrap().to_string();
    assert!(v == format!("\"{a}{separator}\"") || v == format!("\"{separator}{a}\""));
    assert!(rows.next_cells().is_none());
}

use oxrdf::{Literal, Term};
use spareval::{
    CancellationToken, InternalQuad, QueryEvaluationError, QueryableDataset, SolutionCell,
};
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Dictionary {
    #[expect(clippy::rc_buffer)]
    text: Arc<String>,
    token: Option<CancellationToken>,
    reading: Arc<AtomicBool>,
}

impl<'a> QueryableDataset<'a> for Dictionary {
    type InternalTerm = Term;
    type Error = Infallible;

    fn set_cancellation_token(&mut self, token: CancellationToken) {
        self.token = Some(token);
    }

    fn internal_quads_for_pattern(
        &self,
        _: Option<&Term>,
        _: Option<&Term>,
        _: Option<&Term>,
        _: Option<Option<&Term>>,
    ) -> impl Iterator<Item = Result<InternalQuad<Term>, Infallible>> + use<'a> {
        std::iter::empty()
    }

    fn internalize_term(&self, term: Term) -> Result<Term, Infallible> {
        Ok(term)
    }
    fn externalize_term(&self, term: Term) -> Result<Term, Infallible> {
        Ok(term)
    }

    #[expect(clippy::panic_in_result_fn)]
    fn externalize_solution_term(&self, _: Term) -> Result<SolutionCell, Infallible> {
        assert!(self.token.is_some());
        self.reading.store(true, Ordering::Relaxed);
        Ok(SolutionCell::Text(Arc::clone(&self.text)))
    }
}

#[test]
fn shared_and_ordinary_bindings_consume_one_cursor() {
    let text = Arc::new(format!("{}\u{1f3b8}end", "a".repeat((1 << 16) - 1)));
    let dict = Dictionary {
        text: Arc::clone(&text),
        token: None,
        reading: Arc::default(),
    };
    let query = SparqlParser::new()
        .parse_query("SELECT ?v ?x WHERE { VALUES ?v { 1 2 } }")
        .unwrap();
    let QueryResults::Solutions(mut rows) = QueryEvaluator::new()
        .with_cancellation_token(CancellationToken::new())
        .prepare(&query)
        .execute(dict)
        .unwrap()
    else {
        unreachable!()
    };
    let row = rows.next_cells().unwrap().unwrap();
    assert!(matches!(&row[0], Some(SolutionCell::Text(value)) if Arc::ptr_eq(value, &text)));
    assert!(row[1].is_none());
    let other = rows.next().unwrap().unwrap();
    assert_eq!(
        other.get("v"),
        Some(&Term::Literal(Literal::from(text.as_ref().clone())))
    );
    assert!(other.get("x").is_none());
    assert!(rows.next_cells().is_none());
}

#[test]
fn copying_a_shared_binding_observes_cancellation() {
    let reading = Arc::new(AtomicBool::new(false));
    let dict = Dictionary {
        text: Arc::new("\u{3b1}".repeat(1 << 19)),
        token: None,
        reading: Arc::clone(&reading),
    };
    let checks = AtomicUsize::default();
    let token = CancellationToken::with_check(move || {
        reading.load(Ordering::Relaxed) && checks.fetch_add(1, Ordering::Relaxed) == 4
    });
    let query = SparqlParser::new()
        .parse_query("SELECT ?v WHERE { VALUES ?v { 1 } }")
        .unwrap();
    let QueryResults::Solutions(mut rows) = QueryEvaluator::new()
        .with_cancellation_token(token)
        .prepare(&query)
        .execute(dict)
        .unwrap()
    else {
        unreachable!()
    };
    assert!(matches!(
        rows.next(),
        Some(Err(QueryEvaluationError::Cancelled))
    ));
}

#[test]
fn one_huge_input_and_separator_do_not_hide_cancellation() {
    fn checks(input: &str, sep: &str, stop: usize) -> (usize, Result<(), QueryEvaluationError>) {
        let query = SparqlParser::new().parse_query(&format!(r#"SELECT (GROUP_CONCAT(?v; SEPARATOR="{sep}") AS ?r) WHERE {{ VALUES ?v {{ "{input}" "" }} }}"#)).unwrap();
        let n = Arc::new(AtomicUsize::default());
        let copied = Arc::clone(&n);
        let token = CancellationToken::with_check(move || {
            copied.fetch_add(1, Ordering::Relaxed) + 1 == stop
        });
        let eval = || {
            let data = Dataset::new();
            let QueryResults::Solutions(mut rows) = QueryEvaluator::new()
                .with_cancellation_token(token)
                .prepare(&query)
                .execute(&data)?
            else {
                unreachable!()
            };
            let row = rows.next_cells().unwrap()?;
            assert!(
                matches!(&row[0],Some(SolutionCell::Term(Term::Literal(v))) if v.value().len()==input.len()+sep.len())
            );
            Ok(())
        };
        let result = eval();
        (n.load(Ordering::Relaxed), result)
    }
    let text = "\u{1f3b8}".repeat(1 << 18);
    let (base, valid) = checks("x", " ", usize::MAX);
    valid.unwrap();
    for (input, sep) in [(text.as_str(), " "), ("x", text.as_str())] {
        let (all, result) = checks(input, sep, usize::MAX);
        result.unwrap();
        assert!(all >= base + 15, "{all} checks vs {base}");
        for stop in [all / 2, all] {
            assert!(matches!(
                checks(input, sep, stop).1,
                Err(QueryEvaluationError::Cancelled)
            ));
        }
    }
}
