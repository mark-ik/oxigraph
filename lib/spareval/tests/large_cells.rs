#![cfg(test)]

use oxrdf::Dataset;
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;

#[test]
fn concatenation_across_a_multibyte_boundary_keeps_empty_terms() {
    let a = "a".repeat((1 << 16) - 1);
    let text = format!(
        r#"SELECT (GROUP_CONCAT(?x; SEPARATOR="🎸") AS ?v) WHERE {{ VALUES ?x {{ "{a}" "" }} }}"#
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
    assert!(v == format!("\"{a}🎸\"") || v == format!("\"🎸{a}\""));
    assert!(rows.next_cells().is_none());
}
