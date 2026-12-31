//! Filters that name a value or compare two of them are look-ups and joins. This must not change the solutions.
#![cfg(test)]
#![cfg(all(feature = "sparql-12", feature = "sep-0002", feature = "sep-0006"))]

mod estimates;

use estimates::{Estimates, WithEstimates};
use oxrdf::{Dataset, GraphName, Literal, NamedNode, Quad, Term};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::{Query, SparqlParser};
use std::iter::repeat_with;
use std::rc::Rc;

/// `@` is the filter
const PATTERNS: [&str; 24] = [
    "?a :p0 ?b . ?c :p1 ?d FILTER(@)",
    "?a ?p ?b . ?c ?q ?d . ?c :p2 ?a FILTER(@)",
    "?a :p0 ?b . ?c :p1* ?d FILTER(@)",
    "?a :p0 ?b OPTIONAL { ?a :p2 ?x } ?c :p1 ?d FILTER(@)",
    "GRAPH ?g { ?a :p0 ?b . ?c ?p ?d } FILTER(@)",
    "GRAPH ?g { ?a :p0 ?b } GRAPH ?h { ?c ?p ?d } FILTER(@)",
    "GRAPH ?g { ?a ?p ?b OPTIONAL { ?c ?q ?d FILTER(@) } }",
    "GRAPH ?g { ?a ?p ?b FILTER(EXISTS { ?c ?q ?d FILTER(@) }) }",
    "?a :p0 ?b { ?c :p1 ?d } UNION { ?d :p2 ?c } UNION { ?c :p0 ?x } FILTER(@)",
    "{ SELECT ?a (COUNT(?x) AS ?b) { ?a :p0 ?x } GROUP BY ?a } ?c ?p ?d FILTER(@)",
    "VALUES ?b { 1 1.0 'a' :n1 UNDEF } ?c ?a ?d FILTER(@)",
    "?a :p0 ?b OPTIONAL { ?c :p1 ?d FILTER(@) }",
    "?a :p0 ?b OPTIONAL { ?a :p1 ?d BIND(?a AS ?c) FILTER(@) }",
    "?a :p0 ?b OPTIONAL { ?c :p1 ?d OPTIONAL { ?d ?p ?x } FILTER(@) }",
    "?a :p0 ?b FILTER(EXISTS { ?c :p1 ?d FILTER(@) })",
    "?a ?p ?b FILTER(NOT EXISTS { ?c ?q ?d FILTER(@) })",
    "?a :p0 ?b LATERAL { ?c :p1 ?d FILTER(@) }",
    // Inside of the group ?a and ?b have no value
    "?a :p0 ?b { ?c :p1 ?d FILTER(@) } FILTER(@)",
    "?a :p0 ?b OPTIONAL { { ?c :p1 ?d FILTER(@) } FILTER(@) }",
    // Both ends of such a path can be a number
    "?a :p0 ?b . ?x :p1 ?y LATERAL { ?c (^:p1|:p2)+ ?d FILTER(@) }",
    // The variables have a value already
    "?a :p0 ?b . ?c ?p ?d LATERAL { ?c ?q ?d FILTER(@) }",
    "?a :p0 ?b . ?c :p1 ?d FILTER(EXISTS { ?c ?q ?d FILTER(@) })",
    "?a :p0 ?b MINUS { ?c :p1 ?d . ?a ?p ?b FILTER(@) }",
    // It has another one inside
    "?a :p0 ?b . ?c :p1 ?x FILTER(EXISTS { ?d ?p ?y BIND(?y AS ?c) FILTER(@) })",
];

const FILTERS: [&str; 29] = [
    "?b = ?d",
    "?d = ?b",
    "sameTerm(?b, ?d)",
    "?b + 1 = ?d",
    "?d = xsd:float(?b)",
    "LCASE(STR(?b)) = LCASE(STR(?d))",
    "sameTerm(DATATYPE(?b), DATATYPE(?d))",
    "?d = TRIPLE(:n0, :p0, ?b)",
    "OBJECT(?d) = ?b",
    "?c = IRI(CONCAT('http://example.com/n', STR(?b)))",
    "?d = 1",
    "?d = '1'^^xsd:float",
    "?d = 'NaN'^^xsd:double",
    "sameTerm(?d, 1)",
    "?d = 'a'",
    "?c = :n1",
    "?d IN (:n0, 'a', 'x'^^:d)",
    "?d IN (1, 2.5, :n1)",
    "?d IN ('a', 'a', 'A') && ?c IN (:n0, :n1)",
    "?c = ?a",
    "?b = ?d && ?a = ?c",
    "?b = ?d && ?a != ?c",
    "?b = ?d && ?c = :n1",
    "?b = ?d && ?d = 1",
    "?b = ?d && ?d = ?x",
    "?b = ?d && ?c = ?y",
    "?b = ?d || ?a = ?c",
    "?d = 1 / 0",
    "?d = ?b && ?b = ?d && EXISTS { ?d ?p ?b }",
];

/// Many of them are equal without being the same
const VALUES: &str = "0 1 01 2 1.0 2.0 0.1 1e0 0.1e0 16777217 9007199254740993 true false '1' 'a' 'A' 'a'@en 'A'@en
    '1'^^xsd:float '0.1'^^xsd:float '-0'^^xsd:float '16777217'^^xsd:float 'NaN'^^xsd:float 'NaN'^^xsd:double
    '9007199254740992'^^xsd:double '1'^^xsd:boolean 'abc'^^xsd:integer 'x'^^:d 'X'^^:d
    '2000-01-01T00:00:00Z'^^xsd:dateTime '2000-01-01T01:00:00+01:00'^^xsd:dateTime '2000-01-01T00:00:00'^^xsd:dateTime
    'P1Y'^^xsd:yearMonthDuration 'P12M'^^xsd:duration 'P1D'^^xsd:dayTimeDuration 'PT24H'^^xsd:duration
    <<( :n0 :p0 1 )>> <<( :n0 :p0 1.0 )>> <<( :n0 :p0 :n1 )>>";

fn node(name: impl std::fmt::Display) -> NamedNode {
    NamedNode::new_unchecked(format!("http://example.com/{name}"))
}

fn parse(pattern: &str) -> Query {
    SparqlParser::new()
        .with_prefix("", "http://example.com/")
        .unwrap()
        .with_prefix("xsd", "http://www.w3.org/2001/XMLSchema#")
        .unwrap()
        .parse_query(&format!("SELECT * {{ {pattern} }}"))
        .unwrap()
}

fn solutions(evaluator: &QueryEvaluator, pattern: &str, dataset: WithEstimates<'_>) -> Vec<String> {
    let results = evaluator.prepare(&parse(pattern)).execute(dataset).unwrap();
    let QueryResults::Solutions(solutions) = results else {
        unreachable!()
    };
    let mut solutions = solutions
        .map(|solution| format!("{:?}", solution.unwrap()))
        .collect::<Vec<_>>();
    solutions.sort_unstable();
    solutions
}

fn dataset(seed: u32) -> Dataset {
    let query = parse(&format!("VALUES ?x {{ {VALUES} }}"));
    let empty = Dataset::new();
    let results = QueryEvaluator::new().prepare(&query).execute(&empty);
    let Ok(QueryResults::Solutions(solutions)) = results else {
        unreachable!()
    };
    let values = solutions
        .map(|solution| solution.unwrap().get("x").unwrap().clone())
        .collect::<Vec<Term>>();
    let mut state = seed;
    let mut random = |end: usize| {
        state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (state >> 16) as usize % end
    };
    repeat_with(|| {
        let object = if random(3) == 0 {
            node(format!("n{}", random(3))).into()
        } else {
            values[random(values.len())].clone()
        };
        let graph_name = match random(5) {
            0 => node("n0").into(),
            1 => node("n1").into(),
            _ => GraphName::DefaultGraph,
        };
        let subject = node(format!("n{}", random(3)));
        Quad::new(subject, node(format!("p{}", random(3))), object, graph_name)
    })
    .take(60)
    .collect()
}

fn all_estimates(random: u32) -> impl Iterator<Item = Estimates> {
    [Estimates::Unknown, Estimates::Exact]
        .into_iter()
        .chain((0..random).map(Estimates::Random))
}

#[test]
fn equal_values_do_not_change_the_solutions() {
    let mut not_empty = 0;
    for (i, pattern) in PATTERNS.iter().enumerate() {
        for (j, filter) in FILTERS.iter().enumerate() {
            let dataset = dataset(u32::try_from(i * FILTERS.len() + j).unwrap());
            let query = pattern.replace('@', filter);
            let not_planned = |query: &str| {
                let dataset = WithEstimates::new(&dataset, Estimates::Unknown);
                solutions(
                    &QueryEvaluator::new().without_optimizations(),
                    query,
                    dataset,
                )
            };
            // This is only a condition
            let expected =
                not_planned(&pattern.replace('@', &format!("COALESCE({filter}, false)")));
            not_empty += usize::from(!expected.is_empty());
            assert_eq!(not_planned(&query), expected, "{query} without a planner");
            for estimates in all_estimates(8) {
                let dataset = WithEstimates::new(&dataset, estimates);
                assert_eq!(
                    solutions(&QueryEvaluator::new(), &query, dataset),
                    expected,
                    "{query} with {estimates:?}"
                );
            }
        }
    }
    assert!(not_empty > 250, "Only {not_empty} queries have solutions");
}

/// Items with a kind and a number that is written in several ways, and 20 other things with such numbers
fn items(count: usize) -> Dataset {
    let mut dataset = Dataset::new();
    let mut add = |subject: &NamedNode, predicate: &str, object: Term| {
        let predicate = node(predicate);
        dataset.insert(Quad::new(
            subject.clone(),
            predicate,
            object,
            GraphName::DefaultGraph,
        ));
    };
    let number = |i: usize, number: usize| match i % 3 {
        0 => Term::from(Literal::from(i64::try_from(number).unwrap())),
        1 => Literal::from(f64::from(u16::try_from(number).unwrap())).into(),
        _ => Literal::from(f32::from(u16::try_from(number).unwrap())).into(),
    };
    for i in 0..count {
        let item = node(format!("item{i}"));
        add(&item, "kind", node(format!("kind{}", i % 100)).into());
        add(&item, "number", number(i, i % (count / 4)));
        add(&item, "name", Literal::from(format!("Name {i}")).into());
    }
    for i in 0..20 {
        let other = node(format!("other{i}"));
        add(&other, "size", number(i, i * 7));
        add(&other, "about", node(format!("item{}", i * 3)).into());
        add(&other, "label", Literal::from(format!("NAME {i}")).into());
    }
    dataset
}

#[test]
fn only_what_has_the_value_is_read() {
    let count = 2_000;
    let dataset = items(count);
    let mut over = Vec::new();
    for (query, expected, most) in [
        ("?a ?p ?b FILTER(?b = :kind7)", 20, 20),
        ("?a :kind ?b FILTER(?b = :kind7)", 20, 20),
        ("?a :kind ?b FILTER(:kind7 = ?b && ?a != :item7)", 19, 20),
        ("?a :kind ?b FILTER(?b IN (:kind7, :kind8, :none))", 40, 40),
        ("?a :name ?b FILTER(?b = 'Name 7' || ?b = 'Name 8')", 2, 2),
        ("?a ?p ?b FILTER(?a = :item7)", 3, 3),
        ("?a ?p ?b FILTER(?a = :item7 && ?b = :kind7)", 1, 1),
        ("?a :number ?b FILTER(sameTerm(?b, 3))", 2, 2),
        ("?a :number ?b FILTER(?b = 3)", 4, count),
        ("?x :about ?y . ?a :kind ?b FILTER(?a = ?y)", 20, 40),
        (
            "?x :about ?y . ?a :kind ?b FILTER(sameTerm(?y, ?a))",
            20,
            40,
        ),
        (
            "?x :size ?y . ?a :name ?b FILTER(?b = CONCAT('Name ', STR(xsd:integer(?y))))",
            20,
            40,
        ),
        (
            "?x :size ?y . ?a :number ?b FILTER(?b = ?y)",
            80,
            count + 20,
        ),
        (
            "?x :label ?y . ?a :name ?b FILTER(LCASE(?b) = LCASE(?y))",
            20,
            count + 20,
        ),
        (
            "?x :size ?y OPTIONAL { ?a :number ?b FILTER(?b = ?y + 1) }",
            80,
            6 * count,
        ),
        (
            "?x :size ?y OPTIONAL { ?a ?p ?b FILTER(?b = ?y + 1 && ?p = :number) }",
            80,
            6 * count,
        ),
        (
            "?x :about ?y ; :size ?z LATERAL { ?y :number ?b FILTER(?b = ?z) }",
            1,
            100,
        ),
        (
            "?x :size ?y FILTER(EXISTS { ?a :number ?b FILTER(?b = ?y + 1) })",
            20,
            6 * count,
        ),
        (
            "?x :size ?y FILTER(NOT EXISTS { ?a :number ?b FILTER(?b = ?y * 0.5) })",
            10,
            6 * count,
        ),
    ] {
        let dataset = WithEstimates::new(&dataset, Estimates::Exact);
        let read = Rc::clone(&dataset.read);
        let solutions = solutions(&QueryEvaluator::new(), query, dataset);
        assert_eq!(solutions.len(), expected, "{query}");
        let read = read.get();
        if read > most {
            over.push(format!("{query} reads {read} quads instead of {most}"));
        }
    }
    assert!(over.is_empty(), "{}", over.join("\n"));
}

#[test]
fn what_is_known_of_a_subject_is_read_once() {
    let dataset = items(2_000);
    let dataset = WithEstimates::new(&dataset, Estimates::Exact);
    let calls = Rc::clone(&dataset.calls);
    let kinds = (0..=40)
        .map(|i| format!(":kind{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let query = format!("?x :about ?y LATERAL {{ ?y :kind ?k FILTER(?k IN ({kinds})) }}");
    assert_eq!(solutions(&QueryEvaluator::new(), &query, dataset).len(), 14);
    let calls = calls.get();
    assert!(calls <= 21, "{calls} look-ups for 20 subjects");
}

#[test]
fn a_lot_of_values_are_looked_up_together() {
    let count = 2_500;
    let dataset = items(count);
    for (pattern, expected, expected_read) in [
        // First for 1,000 values, then for all the others
        ("?c :number ?d FILTER(?b = ?d)", 10_000, 2 * count),
        ("?c ?p ?d FILTER(?b = ?d && ?p = :size)", 80, 2 * 20),
    ] {
        let query = format!("?a :number ?b LATERAL {{ {pattern} }}");
        for evaluator in [
            QueryEvaluator::new().without_optimizations(),
            QueryEvaluator::new(),
        ] {
            let dataset = WithEstimates::new(&dataset, Estimates::Exact);
            let read = Rc::clone(&dataset.read);
            assert_eq!(solutions(&evaluator, &query, dataset).len(), expected);
            assert_eq!(read.get(), count + expected_read, "{query}");
        }
    }
}

#[test]
fn a_lot_of_equal_values() {
    let dataset = items(2_500);
    for (query, expected) in [
        ("?a :number ?b . ?c :number ?d FILTER(?b = ?d)", 10_000),
        (
            "?a :number ?b LATERAL { ?c :number ?d FILTER(?b = ?d) }",
            10_000,
        ),
        (
            "?a :number ?b OPTIONAL { ?c :number ?d FILTER(?b = ?d) }",
            10_000,
        ),
        (
            "?a :number ?b FILTER(EXISTS { ?c :size ?d FILTER(?b = ?d) })",
            80,
        ),
        (
            "?a :number ?b LATERAL { ?c ?p ?d FILTER(?b = ?d && ?p = :size) }",
            80,
        ),
    ] {
        for estimates in all_estimates(4) {
            let dataset = WithEstimates::new(&dataset, estimates);
            let solutions = solutions(&QueryEvaluator::new(), query, dataset);
            assert_eq!(solutions.len(), expected, "{query} with {estimates:?}");
        }
    }
}

// Use the expression even if the dataset has an index for the ordinary
// comparison. The callback can make every value equal to an absent term.
#[test]
fn a_custom_comparison_is_not_a_key() {
    let data = items(20);
    for evaluator in [
        QueryEvaluator::new(),
        QueryEvaluator::new().without_optimizations(),
    ] {
        let evaluator =
            evaluator.with_custom_function(spargebra::vocab::sparql::EQUALS, |_| Some(true.into()));
        for (query, expected) in [
            ("?s :kind ?v FILTER(?v = :absent)", 20),
            (
                "VALUES ?a { :absent :none } LATERAL { ?s :kind ?v FILTER(?v = ?a) }",
                40,
            ),
        ] {
            assert_eq!(
                solutions(
                    &evaluator,
                    query,
                    WithEstimates::new(&data, Estimates::Unknown)
                )
                .len(),
                expected,
                "{query}"
            );
        }
    }
}

#[test]
fn batching_obeys_the_query_budget() {
    let data = items(200);
    let query = parse("?s :number ?v LATERAL { ?s2 :number ?v2 FILTER(?v = ?v2) }");
    let result = QueryEvaluator::new()
        .without_optimizations()
        .with_memory_limit(1)
        .prepare(&query)
        .execute(WithEstimates::new(&data, Estimates::Unknown))
        .unwrap();
    let QueryResults::Solutions(mut rows) = result else {
        unreachable!()
    };
    assert!(matches!(
        rows.next(),
        Some(Err(spareval::QueryEvaluationError::MemoryLimit))
    ));
}
