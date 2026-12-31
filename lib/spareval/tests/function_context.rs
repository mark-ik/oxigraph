#![cfg(test)]

use oxrdf::{BlankNode, Dataset, GraphName, Literal, NamedNode, Quad, Term};
use oxsdatatypes::DateTime;
use spareval::{
    CancellationToken, ExpressionTerm, QueryEvaluationError, QueryEvaluator, QueryResults,
    QuerySolution,
};
use spargebra::{SparqlParser, vocab::sparql};
use sparopt::algebra::Expression;

fn iri(value: &'static str) -> NamedNode {
    NamedNode::new(value).unwrap()
}
fn graphs() -> Dataset {
    Dataset::from_iter([
        Quad::new(iri("urn:s"), iri("urn:p"), Literal::from(1), iri("urn:a")),
        Quad::new(iri("urn:s"), iri("urn:p"), Literal::from(2), iri("urn:b")),
        Quad::new(
            iri("urn:s"),
            iri("urn:p"),
            Literal::from(3),
            BlankNode::new("g").unwrap(),
        ),
    ])
}
fn rows(
    evaluator: &QueryEvaluator,
    text: &str,
) -> Result<Vec<QuerySolution>, QueryEvaluationError> {
    let dataset = graphs();
    let query = SparqlParser::new()
        .parse_query(text)
        .map_err(|e| QueryEvaluationError::Unexpected(Box::new(e)))?;
    let QueryResults::Solutions(rows) = evaluator.prepare(&query).execute(&dataset)? else {
        unreachable!()
    };
    rows.collect()
}
fn modes(e: QueryEvaluator) -> [QueryEvaluator; 2] {
    [e.clone().without_optimizations(), e]
}
fn observe() -> QueryEvaluator {
    QueryEvaluator::new().with_contextual_function(iri("urn:graph"), |context, _| {
        Ok(Some(match &context.active_graph {
            GraphName::DefaultGraph => iri("urn:default").into(),
            GraphName::NamedNode(name) => name.clone().into(),
            GraphName::BlankNode(name) => ExpressionTerm::BlankNode(name.clone()),
        }))
    })
}
#[test]
fn graph_is_lexical_in_binds_filters_and_subqueries() {
    for e in modes(observe()) {
        for text in [
            "SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?o BIND(<urn:graph>(?s) AS ?actual) } }",
            "SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?o BIND(IF(true,<urn:graph>(?s),1) AS ?actual) } }",
            "SELECT * WHERE { GRAPH ?g { { SELECT (<urn:graph>() AS ?actual) (COUNT(*) AS ?n) WHERE { ?s ?p ?o } } } }",
            "SELECT * WHERE { GRAPH ?g { GRAPH <urn:b> { BIND(<urn:graph>() AS ?inner) } FILTER(?inner=<urn:b>) BIND(<urn:graph>() AS ?actual) } FILTER(<urn:graph>()=<urn:default>) }",
        ] {
            let found = rows(&e, text).unwrap();
            assert_eq!(found.len(), 3, "{text}");
            for row in found {
                assert_eq!(row.get("g"), row.get("actual"), "{text}");
            }
        }
        let found = rows(
            &e,
            "SELECT ?g WHERE { GRAPH ?g { ?s <urn:p> ?o FILTER(<urn:graph>()=<urn:a>) } }",
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].get("g"), Some(&iri("urn:a").into()));
    }
}
#[test]
fn absent_arguments_are_not_iris_or_arithmetic_errors() {
    let evaluator = QueryEvaluator::new()
        .with_contextual_function(iri("urn:missing"), |_, args| {
            assert_eq!(args.len(), 1);
            Ok(Some(args[0].is_none().into()))
        })
        .with_custom_function(iri("urn:strict"), |_| Some(true.into()));
    for e in modes(evaluator) {
        let found = rows(
            &e,
            "SELECT (<urn:missing>(?absent) AS ?missing)
        (<urn:missing>(<urn:x-rudof:unbound>) AS ?real)
        (<urn:missing>(<urn:rudof:shacl:unbound>) AS ?other)
        (<urn:missing>(1/0) AS ?bad)
        (<urn:strict>(?absent) AS ?strict) WHERE {}",
        )
        .unwrap();
        let row = &found[0];
        assert_eq!(row.get("missing"), Some(&Literal::from(true).into()));
        for column in ["real", "other"] {
            assert_eq!(row.get(column), Some(&Literal::from(false).into()));
        }
        assert!(row.get("bad").is_none() && row.get("strict").is_none());
    }
}
#[test]
fn execution_errors_are_not_sparql_expression_errors() {
    for e in modes(
        QueryEvaluator::new()
            .with_contextual_function(iri("urn:stop"), |_, _| Err(QueryEvaluationError::Cancelled)),
    ) {
        assert!(matches!(
            rows(&e, "SELECT (COALESCE(<urn:stop>(),1) AS ?v) WHERE {}"),
            Err(QueryEvaluationError::Cancelled)
        ));
    }
    let token = CancellationToken::new();
    let e = QueryEvaluator::new()
        .with_cancellation_token(token.clone())
        .with_contextual_function(iri("urn:stop"), |context, _| {
            context.cancellation_token.cancel();
            Ok(Some(true.into()))
        });
    assert!(matches!(
        rows(&e, "SELECT (<urn:stop>() AS ?v) WHERE {}"),
        Err(QueryEvaluationError::Cancelled)
    ));
    assert!(token.is_cancelled());
}
#[test]
fn shared_time_survives_multiple_executions_and_standalone_expressions() {
    let instant: DateTime = "2026-12-30T01:02:03Z".parse().unwrap();
    let expected = Term::from(Literal::from(instant));
    for e in modes(
        QueryEvaluator::new()
            .with_now(instant)
            .with_contextual_function(iri("urn:clock"), |ctx, _| {
                Ok(Some(ExpressionTerm::DateTimeLiteral(ctx.now)))
            }),
    ) {
        for _ in 0..2 {
            let found = rows(&e, "SELECT (NOW() AS ?t) (<urn:clock>() AS ?c) WHERE {}").unwrap();
            for column in ["t", "c"] {
                assert_eq!(found[0].get(column), Some(&expected));
            }
            for function in [sparql::NOW, iri("urn:clock")] {
                assert_eq!(
                    e.evaluate_expression(&Expression::FunctionCall(function, vec![]), [])
                        .as_ref(),
                    Some(&expected)
                );
            }
        }
    }
}

#[test]
fn only_explicitly_optional_positions_accept_expression_errors() {
    let evaluator = QueryEvaluator::new()
        .with_contextual_function(iri("urn:stop"), |_, _| Err(QueryEvaluationError::Cancelled))
        .with_contextual_function_options(iri("urn:show"), vec![false, true], |_, args| {
            Ok(Some(args[1].is_none().into()))
        });
    for e in modes(evaluator) {
        let found = rows(
            &e,
            "SELECT (<urn:show>(1, 1/0) AS ?optional)
            (<urn:show>(1/0, 1) AS ?required)
            (<urn:show>(1, <urn:x-rudof:unbound>) AS ?iri) WHERE {}",
        )
        .unwrap();
        assert_eq!(found[0].get("optional"), Some(&Literal::from(true).into()));
        assert!(found[0].get("required").is_none());
        assert_eq!(found[0].get("iri"), Some(&Literal::from(false).into()));
        assert!(matches!(
            rows(
                &e,
                "SELECT (COALESCE(<urn:show>(1,<urn:stop>()),2) AS ?v) WHERE {}"
            ),
            Err(QueryEvaluationError::Cancelled)
        ));
    }
}
