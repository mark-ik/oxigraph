#![cfg(test)]

use spargebra::SparqlParser;

fn is_valid(query: &str) -> bool {
    SparqlParser::new().parse_query(query).is_ok()
}

#[test]
fn group_by_without_select() {
    let group = "WHERE { ?s ?p ?o } GROUP BY ?s HAVING (COUNT(?o) > 1)";
    assert!(is_valid(&format!(
        "CONSTRUCT {{ ?s <http://example.com/p> 1 }} {group}"
    )));
    assert!(is_valid(&format!("DESCRIBE ?s {group}")));
    assert!(is_valid(&format!("ASK {group}")));
    assert!(is_valid(&format!("SELECT ?s {group}")));
    assert!(!is_valid(&format!("SELECT * {group}")));
}

#[test]
fn nested_aggregates() {
    let group = "WHERE { ?s ?p ?o } GROUP BY ?s";
    for expression in [
        "SUM(COUNT(?o))",
        "SUM(1 + COUNT(?o))",
        "COUNT(DISTINCT IF(MAX(?o) > 1, 1, 2))",
        "GROUP_CONCAT(STR(SAMPLE(?o)) ; SEPARATOR = ',')",
        "SUM(COALESCE(?o, COUNT(*)))",
    ] {
        let query = format!("SELECT ({expression} AS ?r) {group}");
        assert!(!is_valid(&query), "{query}");
    }
    for expression in [
        "SUM(?o) + COUNT(?o)",
        "COUNT(?o) + COUNT(?o)",
        "SUM(1 + ?o)",
    ] {
        let query = format!("SELECT ({expression} AS ?r) {group}");
        assert!(is_valid(&query), "{query}");
    }
}

#[test]
fn aggregates_are_only_allowed_after_the_solutions_are_grouped() {
    for query in [
        "SELECT ?s WHERE { ?s ?p ?o FILTER(COUNT(?o) > 1) }",
        "SELECT ?s WHERE { ?s ?p ?o BIND(COUNT(?o) AS ?c) }",
        "ASK { ?s ?p ?o FILTER(COUNT(?o) > 1) }",
        "SELECT ?s WHERE { { SELECT ?s { ?s ?p ?o } } FILTER(COUNT(?s) > 1) }",
    ] {
        assert!(!is_valid(query), "{query}");
    }
    for query in [
        "SELECT (COUNT(?s) AS ?c) WHERE { { SELECT ?s (COUNT(?o) AS ?d) { ?s ?p ?o } GROUP BY ?s } }",
        "SELECT ?s WHERE { ?s ?p ?o } GROUP BY ?s ORDER BY COUNT(?o)",
        "CONSTRUCT WHERE { ?s ?p ?o } HAVING (COUNT(*) > 1)",
    ] {
        assert!(is_valid(query), "{query}");
    }
}
