use spargebra::algebra::GraphPattern;
use spargebra::{Query, SparqlParser};

#[test]
fn select_star_keeps_the_order_of_the_query() {
    for (query, expected) in [
        ("SELECT * WHERE { ?s ?p ?o }", "s p o"),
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
        assert!(matches!(
            &query,
            Query::Select {
                pattern: GraphPattern::Project { .. },
                ..
            }
        ));
        if let Query::Select {
            pattern: GraphPattern::Project { variables, .. },
            ..
        } = query
        {
            let names: Vec<_> = variables.iter().map(|v| v.as_str()).collect();
            assert_eq!(names.join(" "), expected);
        }
    }
}
