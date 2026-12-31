use super::{StaticQueryResults, are_query_results_isomorphic};
use oxigraph::model::{BlankNode, Literal, Variable};

fn solutions(rows: &[(&str, &str)], ordered: bool) -> StaticQueryResults {
    let variables = vec![Variable::new("x").unwrap(), Variable::new("v").unwrap()];
    let solutions = rows
        .iter()
        .map(|(x, v)| {
            vec![
                (
                    variables[0].clone(),
                    BlankNode::new((*x).to_owned()).unwrap().into(),
                ),
                (variables[1].clone(), Literal::from(v.to_string()).into()),
            ]
        })
        .collect();
    StaticQueryResults::Solutions {
        variables,
        solutions,
        ordered,
    }
}

#[test]
fn whole_result_rejects_splits_and_merges() {
    for ordered in [false, true] {
        let one = solutions(&[("a", "1"), ("a", "2")], ordered);
        let two = solutions(&[("b", "1"), ("c", "2")], ordered);
        for lax in [false, true] {
            assert!(!are_query_results_isomorphic(&one, &two, lax));
            assert!(!are_query_results_isomorphic(&two, &one, lax));
        }
    }
}

#[test]
fn order_repeated_rows_and_ambiguous_renamings() {
    let a = solutions(&[("a", "1"), ("b", "1"), ("a", "2"), ("a", "2")], false);
    let b = solutions(&[("y", "1"), ("x", "1"), ("x", "2"), ("x", "2")], false);
    let c = solutions(&[("y", "1"), ("x", "1"), ("x", "2")], false);
    let d = solutions(&[("y", "1"), ("x", "1"), ("x", "2"), ("y", "2")], false);
    assert!(are_query_results_isomorphic(&a, &b, false));
    assert!(!are_query_results_isomorphic(&a, &c, false));
    assert!(are_query_results_isomorphic(&a, &c, true));
    assert!(!are_query_results_isomorphic(&a, &d, false));
    let ordered = solutions(&[("a", "1"), ("a", "2")], true);
    let reverse = solutions(&[("z", "2"), ("z", "1")], true);
    assert!(!are_query_results_isomorphic(&ordered, &reverse, false));
    assert!(!are_query_results_isomorphic(
        &ordered,
        &solutions(&[("a", "1")], true),
        true
    ));
}

#[cfg(feature = "rdf-12")]
#[test]
fn nested_terms_share_the_table_mapping() {
    use oxigraph::model::{NamedNode, Term, Triple};
    fn table(x: &str, y: &str) -> StaticQueryResults {
        let v = Variable::new("x").unwrap();
        let subject = BlankNode::new(x.to_owned()).unwrap();
        let predicate = NamedNode::new("urn:p").unwrap();
        let nested = Triple::new(
            subject.clone(),
            predicate.clone(),
            BlankNode::new(y.to_owned()).unwrap(),
        );
        let outer = Triple::new(subject.clone(), predicate, nested);
        StaticQueryResults::Solutions {
            variables: vec![v.clone()],
            ordered: false,
            solutions: vec![
                vec![(v.clone(), Term::BlankNode(subject))],
                vec![(v, Term::from(outer))],
            ],
        }
    }
    assert!(are_query_results_isomorphic(
        &table("a", "b"),
        &table("x", "y"),
        false
    ));
    assert!(!are_query_results_isomorphic(
        &table("a", "a"),
        &table("x", "y"),
        false
    ));
}
