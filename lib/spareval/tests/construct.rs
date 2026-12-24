//! CONSTRUCT must give each triple once, unless it has a new blank node
#![cfg(test)]

use oxrdf::{BlankNode, Dataset, GraphName, NamedNode, NamedOrBlankNode, Quad};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;
use std::collections::HashSet;

/// Runs the query over three subjects, one of them a blank node, that have the same three objects
fn construct(template: &str) -> Vec<String> {
    let name = |name: &str| NamedNode::new_unchecked(format!("http://example.com/{name}"));
    let mut dataset = Dataset::new();
    let subjects: [NamedOrBlankNode; 3] = [
        name("a").into(),
        name("b").into(),
        BlankNode::new_unchecked("c").into(),
    ];
    for subject in &subjects {
        for object in &subjects {
            dataset.insert(&Quad::new(
                subject.clone(),
                name("p"),
                object.clone(),
                GraphName::DefaultGraph,
            ));
        }
    }
    let query = SparqlParser::new()
        .with_base_iri("http://example.com/")
        .unwrap()
        .parse_query(&format!("CONSTRUCT {{ {template} }} {{ ?s ?p ?o }}"))
        .unwrap();
    let QueryResults::Graph(triples) = QueryEvaluator::new()
        .prepare(&query)
        .execute(&dataset)
        .unwrap()
    else {
        unreachable!()
    };
    triples.map(|triple| triple.unwrap().to_string()).collect()
}

#[test]
fn each_triple_comes_once() {
    for (template, count) in [
        ("?s ?p ?o", 9),
        ("?o ?p ?s . ?s ?p ?o", 9),
        ("?s <q> 1", 3),
        ("<x> <q> <y> . <x> <q> <z>", 2),
        // A literal can't be a subject and an unbound variable is no term
        ("?s <q> ?unbound . 1 <q> ?s . ?o <q> 2", 3),
    ] {
        let triples = construct(template);
        assert_eq!(triples.len(), count, "{template}: {triples:?}");
        assert_eq!(
            triples.iter().collect::<HashSet<_>>().len(),
            count,
            "{template}"
        );
    }
}

#[test]
fn each_solution_has_new_blank_nodes() {
    for template in ["?s <q> _:x", "_:x <q> 1", "_:x <q> _:y"] {
        let triples = construct(template);
        assert_eq!(triples.len(), 9, "{template}");
        assert_eq!(
            triples.iter().collect::<HashSet<_>>().len(),
            9,
            "{template}"
        );
    }
    // The same blank node in all the triples of a solution
    let nodes = construct("_:x <q> 1 . _:x <r> 2")
        .iter()
        .map(|triple| triple.split(' ').next().unwrap().to_owned())
        .collect::<HashSet<_>>();
    assert_eq!(nodes.len(), 9);
}
