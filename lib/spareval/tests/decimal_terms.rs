#![cfg(test)]

//! The ordinary RDF dataset preserves written terms. The store has a
//! separate canonical binary representation and is not Mere's query index.
use oxrdf::{Dataset, Literal, Term, vocab::xsd};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;

fn check(value: &str, expected: &'static str) {
    let query = SparqlParser::new()
        .parse_query(&format!(
            r#"
        PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        SELECT ?result (STR(?result) AS ?text)
               (sameTerm(?result,"{expected}"^^xsd:decimal) AS ?exact)
        WHERE {{ BIND(({value}) AS ?result) }}
    "#
        ))
        .unwrap();
    let dataset = Dataset::new();
    for evaluator in [
        QueryEvaluator::new(),
        QueryEvaluator::new().without_optimizations(),
    ] {
        let QueryResults::Solutions(mut rows) =
            evaluator.prepare(&query).execute(&dataset).unwrap()
        else {
            unreachable!()
        };
        let row = rows.next().unwrap().unwrap();
        assert!(rows.next().is_none());
        assert_eq!(
            row.get("result"),
            Some(&Term::from(
                Literal::new_typed(expected, xsd::DECIMAL).unwrap()
            ))
        );
        assert_eq!(row.get("text"), Some(&Literal::from(expected).into()));
        assert_eq!(row.get("exact"), Some(&Literal::from(true).into()));
    }
}
#[test]
fn written_and_calculated_decimal_terms() {
    check("0.0", "0.0");
    check(r#""0.00"^^xsd:decimal"#, "0.00");
    check("0.0 / 0.1", "0");
    check("2.0 * 1.0", "2");
}
#[cfg(feature = "sep-0002")]
#[test]
fn zero_duration_ratio_has_whole_decimal_spelling() {
    check(
        r#""PT0S"^^xsd:dayTimeDuration / "PT0.1S"^^xsd:dayTimeDuration"#,
        "0",
    );
}
