//! What a filter tells about the variables of a quad pattern or of a path
#![cfg(test)]

use spargebra::{Query, SparqlParser};
use sparopt::algebra::{Expression, GraphPattern};
use sparopt::split_known_values;

/// The known values, and how many conditions remain
fn known(pattern: &str, filter: &str) -> (Vec<String>, usize) {
    let query = format!(
        "PREFIX : <> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> SELECT * {{ {pattern} FILTER({filter}) }}"
    );
    let query = SparqlParser::new()
        .with_base_iri("http://e/")
        .unwrap()
        .parse_query(&query)
        .unwrap();
    let Query::Select { pattern, .. } = query else {
        unreachable!()
    };
    let GraphPattern::Project { inner: filter, .. } = GraphPattern::from(&pattern) else {
        unreachable!()
    };
    let GraphPattern::Filter {
        inner: pattern,
        expression,
    } = *filter
    else {
        unreachable!()
    };
    // The optimizer does the same
    let pattern = match *pattern {
        GraphPattern::Graph { inner, graph_name } => match *inner {
            GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                ..
            } => GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name: Some(graph_name),
            },
            path => path,
        },
        other => other,
    };
    let expression = match expression {
        Expression::And(conditions) => Expression::and_all(conditions),
        Expression::Or(conditions) => Expression::or_all(conditions),
        condition => condition,
    };
    let show = |e: &Expression| {
        spargebra::algebra::Expression::from(e)
            .to_string()
            .replace("http://e/", "")
            .replace("http://www.w3.org/2001/XMLSchema#", "xsd:")
    };
    let (known, others) = split_known_values(&pattern, &expression);
    let known = known
        .iter()
        .map(|known| {
            let mut values = known.values.iter().map(|v| show(v)).collect::<Vec<_>>();
            values.sort();
            format!(
                "{} {} {}",
                known.variable,
                if known.is_same_term { "is" } else { "=" },
                values.join(" or ")
            )
        })
        .collect();
    (known, others.len())
}

#[test]
fn values_of_quad_patterns() {
    for (filter, expected, others) in [
        ("?o = :a", "?o is <a>", 0),
        (":a = ?o", "?o is <a>", 0),
        ("?p = :a", "?p is <a>", 0),
        ("?s = :a", "?s is <a>", 0),
        ("?g = :a", "?g is <a>", 0),
        ("?o = 'a'", "?o is \"a\"", 0),
        ("?o = 'a'@en", "?o is \"a\"@en", 0),
        ("?o = 'a'^^:type", "?o is \"a\"^^<type>", 0),
        // Other terms are equal to these, and none of them is known
        ("?o = 1", "", 1),
        ("?o = '2000-01-01'^^xsd:date", "", 1),
        ("sameTerm(?o, 1)", "?o is \"1\"^^<xsd:integer>", 0),
        // The ones that are equal to a value of a solution are found by a hash
        ("?o = ?w", "?o = ?w", 0),
        ("sameTerm(?o, ?w)", "?o is ?w", 0),
        ("?o = ?w + 1", "?o = ?w + \"1\"^^<xsd:integer>", 0),
        ("?o = STR(?w)", "?o = STR(?w)", 0),
        ("?o = xsd:integer(?w)", "?o = <xsd:integer>(?w)", 0),
        // These are not known before the pattern is read
        ("?o = ?s", "", 1),
        ("?o = STR(?p)", "", 1),
        // This is not the same each time
        ("?o = RAND()", "", 1),
        ("?o = IRI(CONCAT('http://e/', STRUUID()))", "", 1),
        ("?o = :function(?w)", "", 1),
        ("?o = EXISTS { ?w ?w ?w }", "", 1),
        // This is not about a value
        ("?o != :a", "", 1),
        ("STR(?o) = 'a'", "", 1),
        ("?w = :a", "", 1),
        // Several constants
        ("?o IN (:a, 'b')", "?o is \"b\" or <a>", 0),
        ("?o = :a || :b = ?o", "?o is <a> or <b>", 0),
        ("?o = :a || sameTerm(?o, :a)", "?o is <a>", 0),
        ("?o IN (:a, 1)", "", 1),
        ("?o IN (:a, ?w)", "", 1),
        ("?o = :a || ?p = :b", "", 1),
        ("?o = :a || ?w = :b", "", 1),
        // Several variables
        ("?o = :a && ?p = ?w", "?o is <a>, ?p = ?w", 0),
        ("?o = :a && ?w < 1", "?o is <a>", 1),
        // Twice the same condition
        ("?o = :a && ?o = :a", "?o is <a>", 0),
        ("RAND() < 0.5 && RAND() < 0.5", "", 2),
    ] {
        let (mut known, remaining) = known("GRAPH ?g { ?s ?p ?o }", filter);
        known.sort();
        assert_eq!(
            (known.join(", ").as_str(), remaining),
            (expected, others),
            "{filter}"
        );
    }
}

#[test]
fn values_of_several_conditions() {
    // One value for each variable
    let (values, others) = known("?s ?p ?o", "?o = :a && ?o = ?w");
    assert_eq!((values.len(), others), (1, 1));
    // One variable with several constants, and it comes last
    let (values, others) = known("?s ?p ?o", "?o IN (:a, :b) && ?p IN (:c, :d)");
    assert_eq!((values.len(), others), (1, 1));
    for filter in ["?o IN (:a, :b) && ?p = ?w", "?p IN (:a, :b) && ?o = ?w"] {
        let (values, others) = known("?s ?p ?o", filter);
        assert_eq!((values.len(), others), (2, 0));
        assert!(values[1].ends_with(" is <a> or <b>"), "{filter}");
    }
}

#[test]
fn values_of_paths() {
    for (pattern, filter, is_known) in [
        ("?s :p+ ?o", "?o = :a", true),
        ("?s :p+ ?o", "?s = :a", true),
        (":a :p* ?o", "?o = :b", true),
        ("?s :p* :a", "?s = :b", true),
        ("?s (:p|:q)+ ?o", "?o = ?w", true),
        // Such a path has a solution for each term that is already bound, also if the data does not have it
        ("?s :p* ?o", "?o = :a", false),
        ("?s :p? ?o", "?s = :a", false),
        ("?s (:p|:q*) ?o", "?o = ?w", false),
        // These are not quad patterns or paths
        ("VALUES ?o { :a :b }", "?o = :a", false),
        ("{ SELECT ?o { ?s ?p ?o } LIMIT 1 }", "?o = :a", false),
        ("?s ?p ?o . ?o ?p ?s", "?o = :a", false),
    ] {
        let (known, others) = known(pattern, filter);
        assert_eq!(!known.is_empty(), is_known, "{pattern} {filter}");
        assert_eq!(known.len() + others, 1, "{pattern} {filter}");
    }
}
