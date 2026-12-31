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

#[test]
fn default_flat_sequence_boundary() {
    let parser = SparqlParser::new();
    let mut body = "?s ?p ?o . ".repeat(4096);
    parser.parse_query(&format!("ASK {{ {body} }}")).unwrap();
    body.push_str("?s ?p ?o .");
    let text = format!("ASK {{ {body} }}");
    let error = parser.parse_query(&text).unwrap_err();
    assert!(error.message().contains("4096"));
    assert!(error.message().contains("flat"));
}

#[test]
fn flat_limit_counts_sequences_not_text_or_data() {
    let parser = SparqlParser::new().with_max_flat_sequence(2);
    for (valid, extra) in [
        ("?s ?p 1,2", ",3"),
        ("?s ?p 1; ?q 2", "; ?r 3"),
        ("?s ?p 1 . ?s ?p 2 .", "VALUES ?x { 3 }"),
        ("BIND(1 AS ?a) BIND(?a AS ?b)", "BIND(?b AS ?c)"),
        ("?s ?p ?o FILTER(true) FILTER(true)", "FILTER(true)"),
        ("VALUES ?x { 1 2 3 } VALUES ?y { 4 }", "VALUES ?z { 5 }"),
        ("{?s ?p 1} UNION {?s ?p 2}", "UNION {?s ?p 3}"),
    ] {
        for (start, end) in [
            ("ASK {", "}"),
            ("ASK { OPTIONAL {", "} }"),
            ("DELETE { ?s ?p ?o } WHERE {", "}"),
        ] {
            for suffix in ["", extra] {
                let text = format!("{start} {valid} {suffix} {end}");
                let result = if start.starts_with("ASK") {
                    parser.parse_query(&text).map(|_| ())
                } else {
                    parser.parse_update(&text).map(|_| ())
                };
                if suffix.is_empty() {
                    result.unwrap();
                } else {
                    let err = result.unwrap_err();
                    assert!(err.message().contains("flat sequence"), "{text}: {err}");
                    assert!(err.location().start.offset < err.location().end.offset);
                }
            }
        }
    }
    parser
        .parse_query(
            r#"ASK { ?s ?p "UNION , . FILTER" . # FILTER FILTER FILTER
        { ?s ?q 1,2 } FILTER(true) FILTER(true) }"#,
        )
        .unwrap();
    let raised = SparqlParser::new().with_max_flat_sequence(4097);
    let text = format!("ASK {{ {} }}", "FILTER(true) ".repeat(4097));
    SparqlParser::new().parse_query(&text).unwrap_err();
    raised.parse_query(&text).unwrap();
}
