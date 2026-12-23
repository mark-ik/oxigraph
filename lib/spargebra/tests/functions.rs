#![cfg(test)]

use oxrdf::NamedNode;
use spargebra::{Query, SparqlParser, SparqlSyntaxError};
use std::thread;

fn parse(query: &str) -> Result<Query, SparqlSyntaxError> {
    SparqlParser::new().parse_query(query)
}

/// Parsing again the arguments to look for an optional one gives an exponential complexity
#[test]
fn nested_calls_with_optional_arguments_are_quickly_parsed() {
    let parse_all = || {
        for (start, end, is_valid) in [
            ("SUBSTR(", ", 1)", true),
            ("SUBSTR(1, ", ")", true),
            ("SUBSTR(", ", 1, 1)", true),
            ("REGEX(", ", 1)", true),
            ("REPLACE(", ", 1, 1)", true),
            ("REPLACE(1, 1, ", ")", true),
            ("BNODE(", ")", true),
            ("COUNT(", ")", false),
            ("GROUP_CONCAT(", ")", false),
            ("GROUP_CONCAT(DISTINCT ", "; SEPARATOR = ' ')", false),
            ("<http://e/aggregate>(", ")", false),
            ("<http://e/aggregate>(DISTINCT ", ")", false),
        ] {
            for middle in ["1", "~", "?a ?b"] {
                let query = format!(
                    "SELECT ({}{middle}{} AS ?r) {{}}",
                    start.repeat(100),
                    end.repeat(100)
                );
                let result = SparqlParser::new()
                    .with_custom_aggregate_function(NamedNode::new("http://e/aggregate").unwrap())
                    .parse_query(&query);
                assert_eq!(result.is_ok(), is_valid && middle == "1", "{query}");
            }
        }
    };
    // The debug mode uses a lot of stack
    thread::Builder::new()
        .stack_size(32 << 20)
        .spawn(parse_all)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn number_of_arguments() {
    for (name, valid) in [
        ("STR", 1..=1),
        ("isURI", 1..=1),
        ("RAND", 0..=0),
        ("BNODE", 0..=1),
        ("CONCAT", 0..=5),
        ("COALESCE", 0..=5),
        ("SUBSTR", 2..=3),
        ("REGEX", 2..=3),
        ("REPLACE", 3..=4),
        ("IF", 3..=3),
        ("sameTerm", 2..=2),
        ("strdt", 2..=2),
        ("COUNT", 1..=1),
        ("GROUP_CONCAT", 1..=1),
        ("UNKNOWN", 6..=6),
        ("STRL", 6..=6),
    ] {
        for count in 0..=5 {
            let arguments = vec!["?a"; count].join(" , ");
            for query in [
                format!("SELECT ({name}({arguments}) AS ?r) {{}}"),
                format!("SELECT ({name} ( {arguments} ) AS ?r) {{}}"),
            ] {
                assert_eq!(parse(&query).is_ok(), valid.contains(&count), "{query}");
            }
        }
    }
    parse("SELECT (BOUND((?a)) AS ?r) {}").unwrap_err();
}

#[test]
fn custom_functions_with_the_prefix_of_a_keyword() {
    let parser = SparqlParser::new()
        .with_prefix("count", "http://e/")
        .unwrap()
        .with_custom_aggregate_function(NamedNode::new("http://e/aggregate").unwrap());
    for (expression, is_valid) in [
        ("count:aggregate(?a)", true),
        ("count:aggregate(DISTINCT ?a)", true),
        ("count:function(?a, ?b)", true),
        ("count:function", true),
        ("count:aggregate", true),
        ("count:function(DISTINCT ?a)", false),
        ("count:aggregate(?a, ?b)", false),
    ] {
        let query = format!("SELECT ({expression} AS ?r) {{ ?a ?b ?c }}");
        assert_eq!(
            parser.clone().parse_query(&query).is_ok(),
            is_valid,
            "{query}"
        );
    }
}
