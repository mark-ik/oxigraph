#![cfg(test)]
use spargebra::SparqlParser;

#[test]
fn both_sides_of_query_and_update_nesting() {
    for limit in [1, 8, 128] {
        let parser = SparqlParser::new().with_max_nesting(limit);
        for depth in [limit, limit + 1] {
            let body = format!("{}?s ?p ?o{}", "{".repeat(depth), "}".repeat(depth));
            let valid = depth == limit;
            let query = format!("ASK {{ {body} }}");
            let update = format!("DELETE {{ ?s ?p ?o }} WHERE {{ {body} }}");
            assert_eq!(parser.parse_query(&query).is_ok(), valid);
            assert_eq!(parser.parse_update(&update).is_ok(), valid);
        }
    }
}
#[test]
fn limits_apply_before_recursion_and_ignore_literals() {
    let parser = SparqlParser::new();
    let text = format!("ASK {{ FILTER({}true) }}", "!".repeat(4096));
    let error = parser.parse_query(&text).unwrap_err();
    assert!(error.message().contains("nested"));
    let quoted = "{!(([".repeat(2048);
    parser
        .parse_query(&format!("ASK {{ ?s ?p \"{quoted}\" }} # {quoted}"))
        .unwrap();
    let text = "ASK { FILTER (1 + 2 + 3 + 4 = 10) }";
    parser.clone().with_max_depth(3).parse_query(text).unwrap();
    parser.with_max_depth(2).parse_query(text).unwrap_err();
}

#[test]
fn signed_values_are_data_not_an_arithmetic_chain() {
    let parser = SparqlParser::new().with_max_depth(3);
    let data = format!(
        "SELECT ?x WHERE {{ VALUES ?x {{ {} }} }}",
        "-1 +2 ".repeat(256)
    );
    parser.parse_query(&data).unwrap();
    let chain = "SELECT ?x WHERE { VALUES ?x { -2 +3 } FILTER(?x+1+2+3+4 > 0) }";
    parser.parse_query(chain).unwrap_err();
}

#[test]
fn non_associative_steps_count_toward_algebra_depth() {
    for step in ["OPTIONAL { ?s ?p ?o } ", "MINUS { ?s ?p ?o } "] {
        let parser = SparqlParser::new().with_max_depth(4);
        let body = step.repeat(4);
        parser.parse_query(&format!("ASK {{ {body} }}")).unwrap();
        for deeper in [
            format!("{body}{step}"),
            format!("OPTIONAL {{ {body} }}"),
            format!("{{ {body} }} {step}"),
        ] {
            parser
                .parse_query(&format!("ASK {{ {deeper} }}"))
                .unwrap_err();
            parser
                .parse_update(&format!("DELETE {{ ?s ?p ?o }} WHERE {{ {deeper} }}"))
                .unwrap_err();
        }
    }
}
