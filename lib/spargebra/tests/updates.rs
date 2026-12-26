//! A prologue between the operations of an update.

use spargebra::term::NamedNode;
use spargebra::{GraphUpdateOperation, SparqlParser, SparqlSyntaxError, Update};

fn parse(update: &str) -> Result<Update, SparqlSyntaxError> {
    SparqlParser::new().parse_update(update)
}

fn bases(update: &Update) -> Vec<Option<&str>> {
    (0..update.operations.len())
        .map(|i| update.operation_base_iri(i).map(|iri| iri.as_str()))
        .collect()
}

#[test]
fn a_prologue_can_stand_before_each_operation() {
    for update in [
        "",
        "BASE <http://example.com/>",
        "CLEAR ALL ;",
        "CLEAR ALL ; PREFIX : <http://example.com/> DROP GRAPH :g",
        "CLEAR ALL ; BASE <http://example.com/> PREFIX : <b#> DROP GRAPH :g ;",
        "CLEAR ALL ; PREFIX : <http://example.com/>",
    ] {
        parse(update).unwrap();
    }
    for update in [
        ";",
        "; CLEAR ALL",
        "CLEAR ALL ;;",
        "PREFIX : <http://example.com/> ; CLEAR ALL",
        "CLEAR ALL PREFIX : <http://example.com/>",
        "CLEAR ALL PREFIX : <http://example.com/> DROP ALL",
    ] {
        parse(update).unwrap_err();
    }
}

#[test]
fn a_prefix_and_a_base_count_from_where_they_are() {
    let update = parse(
        "PREFIX : <http://example.com/a#> BASE <http://example.com/a/>
         DROP GRAPH :g ; DROP GRAPH <g> ;
         PREFIX : <http://example.com/b#>
         DROP GRAPH :g ; DROP GRAPH <g> ;
         BASE <b/>
         DROP GRAPH :g ; DROP GRAPH <g>",
    )
    .unwrap();
    let graphs = [
        "a#g", "a/g", // the first prologue
        "b#g", "a/g", // another prefix
        "b#g", "a/b/g", // a base that is resolved against the one before
    ]
    .map(|graph| GraphUpdateOperation::Drop {
        silent: false,
        graph: NamedNode::new_unchecked(format!("http://example.com/{graph}")).into(),
    });
    assert_eq!(update.operations, graphs);
}

#[test]
fn each_operation_keeps_its_base() {
    let insert = "INSERT { ?s ?p ?o } WHERE { ?s ?p ?x BIND(IRI(?x) AS ?o) }";
    let (a, b) = ("http://example.com/a/", "http://example.com/b/");
    for (update, expected, last) in [
        (format!("{insert} ; {insert}"), vec![None, None], None),
        (
            format!("BASE <{a}> {insert} ; {insert}"),
            vec![Some(a), Some(a)],
            Some(a),
        ),
        (
            format!("BASE <{a}> {insert} ; BASE <{a}> {insert}"),
            vec![Some(a), Some(a)],
            Some(a),
        ),
        (
            format!("BASE <{a}> {insert} ; BASE <{b}> {insert} ; {insert}"),
            vec![Some(a), Some(b), Some(b)],
            Some(b),
        ),
        (
            format!("{insert} ; BASE <{b}> {insert}"),
            vec![None, Some(b)],
            Some(b),
        ),
        (
            // COPY is several operations
            format!("BASE <{a}> COPY <x> TO <y> ; BASE <{b}> {insert}"),
            vec![Some(a), Some(a), Some(b)],
            Some(b),
        ),
        (
            // no operation comes after the last base
            format!("BASE <{a}> {insert} ; BASE <{b}>"),
            vec![Some(a)],
            Some(a),
        ),
        (format!("BASE <{b}>"), Vec::new(), Some(b)),
    ] {
        let update = parse(&update).unwrap();
        assert_eq!(bases(&update), expected);
        assert_eq!(update.base_iri.as_ref().map(|iri| iri.as_str()), last);
        let printed = parse(&update.to_string()).unwrap();
        assert_eq!(bases(&printed), expected, "{update}");
        assert_eq!(printed.base_iri, update.base_iri);
    }
}

#[test]
fn the_base_in_an_s_expression() {
    for (update, expected) in [
        (
            "BASE <http://example.com/> CLEAR ALL ; DROP ALL",
            "(base <http://example.com/> (update (clear all) (drop all)))",
        ),
        (
            "CLEAR ALL ; BASE <http://example.com/> DROP ALL",
            "(update (clear all) (base <http://example.com/> (drop all)))",
        ),
    ] {
        assert_eq!(parse(update).unwrap().to_sse(), expected);
    }
}
