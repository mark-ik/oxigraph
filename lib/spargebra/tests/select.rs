#![cfg(test)]
use spargebra::algebra::QueryExpression;
use spargebra::{Query, SparqlParser};

#[test]
fn select_star_keeps_the_order_of_the_query() {
    for (query, expected) in [
        ("SELECT * WHERE { ?s ?p ?o }", "s p o"),
        (
            "SELECT * WHERE { ?z ?p ?s BIND(1 AS ?b) BIND(2 AS ?a) }",
            "z p s b a",
        ),
        ("SELECT ?o ?p ?s WHERE { ?s ?p ?o }", "o p s"),
        (
            "SELECT * WHERE { ?z ?y ?x BIND(1 AS ?b) OPTIONAL { ?x ?c ?a } }",
            "z y x b c a",
        ),
        (
            "SELECT * WHERE { GRAPH ?g { ?s <http://example.com/p>+ ?a } VALUES ?b { 1 } }",
            "g s a b",
        ),
    ] {
        let query = SparqlParser::new().parse_query(query).unwrap();
        let names = if let Query::Select(query) = &query
            && let QueryExpression::Project { variables, .. } = &query.expression
        {
            variables.iter().map(spargebra::term::Variable::as_str).collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        assert_eq!(names.join(" "), expected);
    }
}
