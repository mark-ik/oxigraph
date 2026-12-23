#![cfg(test)]
#![expect(clippy::panic)]

use spargebra::{Query, SparqlParser, SparqlSyntaxError, Update};
use std::thread;

/// The limits are for the stack usage of the release mode, the debug one uses way more.
fn with_large_stack(f: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .stack_size(32 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

fn parse(query: &str) -> Result<Query, SparqlSyntaxError> {
    SparqlParser::new().parse_query(query)
}

fn parse_update(update: &str) -> Result<Update, SparqlSyntaxError> {
    SparqlParser::new().parse_update(update)
}

fn assert_error<T>(result: Result<T, SparqlSyntaxError>, message: &str, name: &str) {
    let Err(error) = result else {
        panic!("{name} should be refused");
    };
    let error = error.to_string();
    assert!(error.contains(message), "{name}: {error}");
}

fn assert_too_nested<T>(result: Result<T, SparqlSyntaxError>, name: &str) {
    assert_error(result, "More than 128 groups", name);
}

fn assert_too_deep<T>(result: Result<T, SparqlSyntaxError>, name: &str) {
    assert_error(result, "More than 256 triple patterns", name);
}

fn nested(name: &str, count: usize) -> String {
    let (before, start, middle, end, after) = match name {
        "brackets" => ("SELECT (", "(", "1", ")", " AS ?r) {}"),
        "functions" => ("SELECT (", "STR(", "1", ")", " AS ?r) {}"),
        "custom functions" => ("SELECT (", "<http://e/f>(", "1", ")", " AS ?r) {}"),
        "if" => ("SELECT (", "IF(1, 2, ", "3", ")", " AS ?r) {}"),
        "in" => ("SELECT (", "1 IN (", "3", ")", " AS ?r) {}"),
        "paths" => ("SELECT * { ?s ", "(", "<http://e/p>", ")", " ?o }"),
        "repeated paths" => ("SELECT * { ?s ", "(", "<http://e/p>", ")*", " ?o }"),
        "groups" => ("SELECT * {", "{", "", "}", "}"),
        "optional" => ("SELECT * {", "OPTIONAL { ?s ?p ?o ", "", "}", "}"),
        "minus" => ("SELECT * {", "MINUS { ?s ?p ?o ", "", "}", "}"),
        "graph" => ("SELECT * {", "GRAPH ?g { ?s ?p ?o ", "", "}", "}"),
        "service" => ("SELECT * {", "SERVICE SILENT ?g { ?s ?p ?o ", "", "}", "}"),
        "exists" => ("SELECT * {", "FILTER NOT EXISTS { ?s ?p ?o ", "", "}", "}"),
        "sub-queries" => ("", "SELECT * { ", "", "}", ""),
        "blank nodes" => ("SELECT * { ?s ?p ", "[ ?p ", "?o", "]", "}"),
        "blank nodes in subject" => ("SELECT * { ", "[ ?p ", "?o", "]", "}"),
        "lists" => ("SELECT * { ?s ?p ", "(", "?o", ")", "}"),
        "blank nodes in template" => ("CONSTRUCT { ?s ?p ", "[ ?p ", "?o", "]", "} {}"),
        #[cfg(feature = "sparql-12")]
        "not" => ("SELECT (", "!", "1", "", " AS ?r) {}"),
        #[cfg(feature = "sparql-12")]
        "triple terms" => ("SELECT * { ?s ?p ", "<<( ?s ?p ", "?o", ")>>", "}"),
        #[cfg(feature = "sparql-12")]
        "triple term expressions" => ("SELECT (", "<<( ?s ?p ", "?o", ")>>", " AS ?r) {}"),
        #[cfg(feature = "sparql-12")]
        "triple terms in values" => (
            "SELECT * { VALUES ?v { ",
            "<<( <http://e/s> <http://e/p> ",
            "1",
            ")>>",
            "} }",
        ),
        #[cfg(feature = "sparql-12")]
        "reified triples" => ("SELECT * { ?s ?p ", "<< ?s ?p ", "?o", ">>", "}"),
        #[cfg(feature = "sparql-12")]
        "annotations" => ("SELECT * { ?s ?p ?o ", "{| ?p ?o ", "", "|}", "}"),
        _ => panic!("{name}"),
    };
    format!(
        "{before}{}{middle}{}{after}",
        start.repeat(count),
        end.repeat(count)
    )
}

const NESTED: &[&str] = &[
    "brackets",
    "functions",
    "custom functions",
    "if",
    "in",
    "paths",
    "repeated paths",
    "groups",
    "optional",
    "minus",
    "graph",
    "service",
    "exists",
    "sub-queries",
    "blank nodes",
    "blank nodes in subject",
    "lists",
    "blank nodes in template",
    #[cfg(feature = "sparql-12")]
    "not",
    #[cfg(feature = "sparql-12")]
    "triple terms",
    #[cfg(feature = "sparql-12")]
    "triple term expressions",
    #[cfg(feature = "sparql-12")]
    "triple terms in values",
    #[cfg(feature = "sparql-12")]
    "reified triples",
    #[cfg(feature = "sparql-12")]
    "annotations",
];

#[test]
fn nested_elements() {
    with_large_stack(|| {
        for name in NESTED {
            // The limit on the depth is lower for some of them
            let parser = SparqlParser::new().with_max_depth(1000);
            // The enclosing group or bracket counts too
            if let Err(error) = parser.clone().parse_query(&nested(name, 128)) {
                panic!("{name}: {error}");
            }
            assert_too_nested(parser.parse_query(&nested(name, 130)), name);
            assert_too_nested(parse(&nested(name, 10_000)), name);
        }
        let pattern = nested("groups", 10_000).replace("SELECT *", "INSERT {} WHERE");
        assert_too_nested(parse_update(&pattern), "update");
    });
}

#[test]
fn elements_that_follow_each_other() {
    with_large_stack(|| {
        for (name, before, element, after) in [
            ("additions", "SELECT (1", " + 1", " AS ?r) {}"),
            ("divisions", "SELECT (1", " / 1", " AS ?r) {}"),
            ("triples", "SELECT * {", "?s ?p ?o . ", "}"),
            ("objects", "SELECT * { ?s ?p ?o", ", ?o ", "}"),
            ("paths", "SELECT * {", "?s <http://e/p>* ?o . ", "}"),
            (
                "sequence",
                "SELECT * { ?s <http://e/p>",
                "/<http://e/p>",
                " ?o }",
            ),
            ("optional", "SELECT * {", "OPTIONAL { ?s ?p ?o }", "}"),
            ("minus", "SELECT * {", "MINUS { ?s ?p ?o }", "}"),
            ("groups", "SELECT * {", "{ ?s ?p ?o }", "}"),
            ("list", "SELECT * { ?s ?p (", " 1", ") }"),
        ] {
            let query = |count: usize| format!("{before}{}{after}", element.repeat(count));
            if let Err(error) = parse(&query(120)) {
                panic!("{name}: {error}");
            }
            assert_too_deep(parse(&query(300)), name);
            assert_too_deep(parse(&query(10_000)), name);
        }
        let bind = |count: usize| {
            let bind = (0..count).map(|i| format!("BIND({i} AS ?v{i})"));
            format!("SELECT * {{ {} }}", bind.collect::<Vec<_>>().join(" "))
        };
        parse(&bind(200)).unwrap();
        assert_too_deep(parse(&bind(20_000)), "bind");
        let select = |count: usize| {
            let select = (0..count).map(|i| format!("({i} AS ?v{i})"));
            format!("SELECT {} {{}}", select.collect::<Vec<_>>().join(" "))
        };
        parse(&select(200)).unwrap();
        assert_too_deep(parse(&select(20_000)), "select");
        let group_by = |count: usize| {
            let group_by = (0..count).map(|i| format!("({i} AS ?v{i})"));
            format!(
                "SELECT ?v0 {{}} GROUP BY {}",
                group_by.collect::<Vec<_>>().join(" ")
            )
        };
        parse(&group_by(200)).unwrap();
        assert_too_deep(parse(&group_by(20_000)), "group by");
        let delete = |count: usize| format!("DELETE WHERE {{ {} }}", "?s ?p ?o . ".repeat(count));
        parse_update(&delete(200)).unwrap();
        assert_too_deep(parse_update(&delete(10_000)), "delete where");
    });
}

/// Nesting them would give a depth over the limit even if each of them is under it
#[test]
fn nested_elements_that_follow_each_other() {
    with_large_stack(|| {
        let query = format!(
            "SELECT * {{ {}{} }}",
            format!("{} OPTIONAL {{", "?s ?p ?o . ".repeat(200)).repeat(30),
            "}".repeat(30)
        );
        parse(&query).unwrap();
        let query = format!(
            "SELECT * {{ {}{} }}",
            format!("{} {{", "OPTIONAL { ?s ?p ?o }".repeat(200)).repeat(30),
            "}".repeat(30)
        );
        assert_too_deep(parse(&query), "groups");
        let query = format!(
            "SELECT ({}1{} AS ?r) {{}}",
            "(".repeat(30),
            format!("{})", " + 1".repeat(200)).repeat(30)
        );
        assert_too_deep(parse(&query), "additions");
    });
}

#[test]
fn elements_that_are_not_nested() {
    // No thread with a large stack: it must work with the default one
    for (before, element, after) in [
        ("SELECT (1", " || 1", " AS ?r) {}"),
        ("SELECT (1", " && 1", " AS ?r) {}"),
        ("SELECT (1 IN (1", ", 1", ") AS ?r) {}"),
        ("SELECT * { ?s ?p ?o ", "FILTER(?s) ", "}"),
        ("SELECT * { ?s <http://e/p>", "|<http://e/p>", " ?o }"),
        ("SELECT * { {}", " UNION { ?s ?p ?o }", " }"),
        ("SELECT * { VALUES ?v { ", "1 ", "} }"),
        ("SELECT * {} HAVING(1)", " (1)", ""),
        ("CONSTRUCT {", "?s ?p ?o . ", "} {}"),
    ] {
        let query = format!("{before}{}{after}", element.repeat(20_000));
        if let Err(error) = parse(&query) {
            panic!("{before}{element}{after}: {error}");
        }
    }
    let insert = "<http://e/s> <http://e/p> <http://e/o> . ".repeat(20_000);
    parse_update(&format!("INSERT DATA {{ {insert} }}")).unwrap();
}

#[test]
fn short_operations_are_left_associative() {
    for (flat, nested) in [
        (
            "SELECT (1 || 2 || 3 || 4 AS ?r) {}",
            "SELECT (((1 || 2) || 3) || 4 AS ?r) {}",
        ),
        (
            "SELECT (1 && 2 && 3 && 4 AS ?r) {}",
            "SELECT (((1 && 2) && 3) && 4 AS ?r) {}",
        ),
        (
            "SELECT * { FILTER(1) FILTER(2) FILTER(3) }",
            "SELECT * { FILTER((1 && 2) && 3) }",
        ),
        (
            "SELECT * { ?s <http://e/a>|<http://e/b>|<http://e/c> ?o }",
            "SELECT * { ?s (<http://e/a>|<http://e/b>)|<http://e/c> ?o }",
        ),
        (
            "SELECT * { { ?a ?b 1 } UNION { ?a ?b 2 } UNION { ?a ?b 3 } }",
            "SELECT * { { { ?a ?b 1 } UNION { ?a ?b 2 } } UNION { ?a ?b 3 } }",
        ),
    ] {
        assert_eq!(parse(flat).unwrap(), parse(nested).unwrap(), "{flat}");
    }
    let operands = |range: std::ops::Range<usize>| range.map(|i| i.to_string()).collect::<Vec<_>>();
    let flat = format!("SELECT ({} AS ?r) {{}}", operands(0..32).join(" || "));
    let nested = format!(
        "SELECT (({}) || 31 AS ?r) {{}}",
        operands(0..31).join(" || ")
    );
    assert_eq!(parse(&flat).unwrap(), parse(&nested).unwrap());
}

/// Each level has a low depth even if its operations have a lot of operands
#[test]
fn nested_operations_with_a_lot_of_operands() {
    with_large_stack(|| {
        for (count, levels) in [(32, 7), (100, 20), (1000, 20)] {
            let query = format!(
                "SELECT ({}1{} AS ?r) {{}}",
                "(".repeat(levels),
                format!("{})", " || 1".repeat(count - 1)).repeat(levels)
            );
            if let Err(error) = parse(&query) {
                panic!("{levels} levels of {count} operands: {error}");
            }
        }
    });
}

#[test]
fn the_order_of_the_operands_is_kept() {
    let query = parse("SELECT (1 || 2 || 3 || 4 || 5 AS ?r) { ?s <http://e/a>/<http://e/b>/<http://e/c>/<http://e/d> ?o }").unwrap().to_string();
    for operands in [
        ["\"1\"", "\"2\"", "\"3\"", "\"4\"", "\"5\""],
        ["/a", "/b", "/c", "/d", "?o"],
    ] {
        let positions = operands.map(|o| query.find(o).unwrap());
        assert!(positions.is_sorted(), "{query}");
    }
}

#[test]
fn other_limits() {
    let parser = || SparqlParser::new().with_max_nesting(3).with_max_depth(5);
    let query = "SELECT * { ?a ?b ?c , ?d , ?e }";
    parser().parse_query(query).unwrap();
    let query = "SELECT * { ?a ?b ?c , ?d , ?e , ?f , ?g , ?h }";
    assert_error(parser().parse_query(query), "More than 5 triple", query);
    let query = "SELECT * { { { { } } } }";
    parser().parse_query(query).unwrap();
    let query = "SELECT * { { { { { } } } } }";
    assert_error(parser().parse_query(query), "More than 3 groups", query);
    // The nesting does not leak from an element to the following ones
    let query = format!("SELECT * {{ {} }}", "FILTER((1)) ".repeat(20));
    SparqlParser::new()
        .with_max_nesting(3)
        .parse_query(&query)
        .unwrap();
    // A regular syntax error is reported as such
    let error = parse("SELECT * { ?a ?b }").unwrap_err().to_string();
    assert!(error.contains("expected"), "{error}");
}

#[test]
fn errors_in_nested_elements_are_quickly_found() {
    with_large_stack(|| {
        for name in NESTED {
            let query = nested(name, 30);
            let (before, after) = query.split_at(query.len() / 2);
            parse(&format!("{before} ~ {after}")).unwrap_err();
        }
        for error in ["", "~", "1 1"] {
            let query = format!(
                "SELECT ({}{error}{} AS ?r) {{}}",
                "!(".repeat(30),
                ")".repeat(30)
            );
            parse(&query).unwrap_err();
        }
    });
}

#[test]
fn negations() {
    parse("SELECT (!(!(!1)) AS ?r) {}").unwrap();
    parse("SELECT (!-1 AS ?r) {}").unwrap();
    parse("SELECT (-(+(1)) AS ?r) {}").unwrap();
    assert_eq!(
        parse("SELECT (!!1 AS ?r) {}").is_ok(),
        cfg!(feature = "sparql-12")
    );
}
