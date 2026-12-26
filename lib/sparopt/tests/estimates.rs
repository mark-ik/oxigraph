//! What is known about the data chooses the order of the joins and how they are done
#![cfg(test)]
#![cfg(feature = "sep-0006")]

use oxrdf::{GraphName, Term};
use spargebra::{Query, SparqlParser};
use sparopt::algebra::{Expression, GraphPattern};
use sparopt::{Optimizer, QuadsEstimate, Statistics, TermsEstimate};

/// For each predicate its quads, its different subjects and objects,
/// and how many times more quads than the average have the object of one of its quads
struct Predicates<'a>(&'a [(&'a str, usize, usize, usize, usize)]);

impl Statistics for Predicates<'_> {
    fn estimate_quads(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        _: Option<&GraphName>,
    ) -> Option<QuadsEstimate> {
        let (_, mut quads, mut subjects, mut objects, mut skew) =
            *self.0.iter().find(|(name, ..)| {
                predicate.is_some_and(|p| p.to_string().ends_with(&format!("/{name}>")))
            })?;
        if subject.is_some() {
            (quads, subjects, objects) = (quads / subjects, 1, objects.min(quads / subjects));
        }
        if object.is_some() {
            (quads, subjects, objects) = (quads / objects, subjects.min(quads / objects), 1);
            skew = 1;
        }
        let terms = |different, skew| TermsEstimate {
            different,
            alike: quads / different * skew,
        };
        Some(QuadsEstimate {
            quads,
            subjects: terms(subjects, 1),
            predicates: terms(1, 1),
            objects: terms(objects, skew),
            graph_names: terms(1, 1),
        })
    }
}

fn optimize(query: &str, statistics: &dyn Statistics) -> GraphPattern {
    let query = SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .parse_query(query)
        .unwrap();
    let Query::Select { pattern, .. } = query else {
        unreachable!()
    };
    Optimizer::optimize_graph_pattern_with_statistics((&pattern).into(), statistics)
}

/// How the plan combines the patterns, by their predicates
fn plan(pattern: &GraphPattern) -> String {
    match pattern {
        GraphPattern::QuadPattern { predicate, .. } => {
            let predicate = predicate.to_string();
            predicate.rsplit(['/', '>']).nth(1).unwrap().to_owned()
        }
        GraphPattern::Join { left, right, .. } => format!("({} JOIN {})", plan(left), plan(right)),
        GraphPattern::Lateral { left, right } => {
            format!("({} LATERAL {})", plan(left), plan(right))
        }
        GraphPattern::LeftJoin { left, right, .. } if left.is_empty_singleton() => {
            format!("OPTIONAL {}", plan(right))
        }
        GraphPattern::LeftJoin { left, right, .. } => {
            format!("({} LEFT JOIN {})", plan(left), plan(right))
        }
        GraphPattern::Minus { left, right, .. } => {
            format!("({} MINUS {})", plan(left), plan(right))
        }
        GraphPattern::Filter { inner, expression } => match expression {
            Expression::Not(not) => match &**not {
                Expression::Exists(exists) => {
                    format!("({} NOT EXISTS {})", plan(inner), plan(exists))
                }
                _ => plan(inner),
            },
            _ => plan(inner),
        },
        GraphPattern::Project { inner, .. }
        | GraphPattern::Extend { inner, .. }
        | GraphPattern::Group { inner, .. } => plan(inner),
        _ => unreachable!("{pattern:?}"),
    }
}

/// A million documents with their authors, and a hundred of the authors have an award
const DOCUMENTS: Predicates<'_> = Predicates(&[
    ("type", 1_000_000, 1_000_000, 1, 1),
    ("author", 2_000_000, 1_000_000, 200_000, 50),
    ("year", 1_000_000, 1_000_000, 100, 1),
    ("abstract", 10_000, 10_000, 10_000, 1),
    ("award", 100, 100, 100, 1),
    ("editor", 5_000, 5_000, 2_000, 1),
]);

#[track_caller]
fn assert_plan(query: &str, expected: &str) {
    assert_eq!(plan(&optimize(query, &DOCUMENTS)), expected);
}

#[test]
fn starts_from_the_rarest_pattern() {
    assert_plan(
        "SELECT * { ?d :type :Document . ?d :author ?a . ?a :award ?w }",
        "((award LATERAL author) LATERAL type)",
    );
}

#[test]
fn large_joins_are_hash_joins() {
    // A lookup for each document would be slower
    assert_plan(
        "SELECT (COUNT(*) AS ?c) { ?d :author ?a . ?d :year ?y }",
        "(year JOIN author)",
    );
    // But it returns the first solutions at once
    assert_plan(
        "SELECT * { ?d :author ?a . ?d :year ?y }",
        "(year LATERAL author)",
    );
    // Only a few authors are needed
    assert_plan(
        "SELECT (COUNT(*) AS ?c) { ?d :author ?a . ?d :abstract ?t }",
        "(abstract LATERAL author)",
    );
}

#[test]
fn comparisons_connect_patterns() {
    assert_plan(
        "SELECT * { ?d :author ?a . ?d :year ?y . ?p :award ?w FILTER(?y = ?w) }",
        "((award LATERAL year) LATERAL author)",
    );
}

#[test]
fn only_values_that_stay_the_same_are_joined() {
    for (filter, is_joined) in [
        ("STR(?y) = STR(?w)", true),
        ("sameTerm(?w + 1, ?y + 1)", true),
        ("LCASE(?y) = LCASE(?w) && ?y != ?w", true),
        ("STR(?y) = STR(?w + RAND())", false),
        ("STR(?y) = STR(BNODE(?w))", false),
        ("STR(?y) = :function(?w)", false),
        ("BOUND(?y) = EXISTS { ?w ?w ?w }", false),
        // These are not about both patterns
        ("STR(?y) = '2020'", false),
        ("STR(?y) = STR(RAND())", false),
        ("STR(?w) = LCASE(?w)", false),
        ("STR(?y) < STR(?w)", false),
    ] {
        for pattern in [
            format!("?d :year ?y . ?p :author ?w FILTER({filter})"),
            format!("?d :year ?y OPTIONAL {{ ?p :author ?w FILTER({filter}) }}"),
        ] {
            let query = format!("SELECT (COUNT(*) AS ?c) {{ {pattern} }}");
            let plan = format!("{:?}", optimize(&query, &DOCUMENTS));
            let has_equal_values = plan.contains("equal_values: Some(");
            assert_eq!(has_equal_values, is_joined, "{pattern}: {plan}");
        }
    }
}

#[test]
fn optionals_depend_on_both_sides() {
    assert_plan(
        "SELECT * { ?d :author ?a OPTIONAL { ?d :abstract ?t } }",
        "(author LEFT JOIN abstract)",
    );
    assert_plan(
        "SELECT * { ?a :award ?w OPTIONAL { ?d :author ?a } }",
        "(award LATERAL OPTIONAL author)",
    );
}

#[test]
fn minus_depends_on_both_sides() {
    assert_plan(
        "SELECT * { ?d :author ?a MINUS { ?d :abstract ?t } }",
        "(author MINUS abstract)",
    );
    assert_plan(
        "SELECT * { ?a :award ?w MINUS { ?d :author ?a } }",
        "(award NOT EXISTS author)",
    );
}

#[test]
fn exists_is_planned_too() {
    assert_plan(
        "SELECT * { ?a :award ?w FILTER NOT EXISTS { ?d :type :Document . ?d :author ?a } }",
        "(award NOT EXISTS (author LATERAL type))",
    );
}

#[test]
fn some_values_are_more_frequent() {
    // The author of a document has 500 of them on average, so all the documents of these authors would be a lot
    assert_plan(
        "SELECT * { ?a :abstract ?t . ?a :author ?p . ?b :author ?p . ?b :editor ?e }",
        "((editor LATERAL author) JOIN (abstract LATERAL author))",
    );
}
