mod counting;
mod probe;

use crate::aggregate::{self, Accumulator, AggregateBuilder};
#[cfg(feature = "sparql-12")]
use crate::dataset::ExpressionTriple;
use crate::dataset::{ExpressionTerm, InternalQuad, InternalTriple, QueryableDataset};
use crate::error::QueryEvaluationError;
use crate::expression::{
    BlankNodeScope, CustomFunctionRegistry, ExpressionEvaluator, ExpressionEvaluatorContext,
    NumericBinaryOperands, build_expression_evaluator, try_build_internal_expression_evaluator,
};
use crate::limits::Limits;
use crate::model::{QuerySolutionIter, QueryTripleIter};
use crate::rows::{JoinCandidates, JoinTable, RowSet};
use crate::service::ServiceHandlerRegistry;
use crate::sort::{Sorter, write_sort_key};
use crate::values::{ValueEvaluator, ValueHash, value_pair};
use crate::{
    AggregateFunctionAccumulator, CustomAggregateFunctionRegistry, FunctionContext,
    QueryDatasetSpecification,
};
use json_event_parser::{JsonEvent, WriterJsonSerializer};
use oxiri::Iri;
#[cfg(feature = "sparql-12")]
use oxrdf::BaseDirection;
use oxrdf::vocab::{rdf, xsd};
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, NamedOrBlankNode, Term, Triple, Variable};
use oxsdatatypes::{DateTime, DayTimeDuration, Decimal, Double, Float, Integer};
#[cfg(feature = "sep-0002")]
use oxsdatatypes::{Duration, YearMonthDuration};
use oxstr::OxString;
use spargebra::algebra::PropertyPathExpression;
#[cfg(feature = "sparql-12")]
use spargebra::term::GroundTriple;
use spargebra::term::{GroundTerm, NamedNodePattern, TermPattern, TermTemplate, TripleTemplate};
use spargebra::vocab::sparql;
use sparopt::algebra::{
    AggregateExpression, Expression, JoinAlgorithm, LeftJoinAlgorithm, MinusAlgorithm,
    OrderExpression, QueryExpression,
};
use std::cell::Cell;
use std::cmp::Ordering;
use std::fmt::{Display, Write};
use std::hash::{Hash, Hasher};
use std::iter::{empty, from_fn, once, once_with};
use std::marker::PhantomData;
use std::mem::take;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, atomic};
use std::{fmt, io};
// TODO: make expression raise error when relevant (storage I/O)

type InternalTupleEvaluator<'a, T> =
    Rc<dyn Fn(InternalTuple<T>) -> InternalTuplesIterator<'a, T> + 'a>;

/// Wrapper on top of [`QueryableDataset`]
struct EvalDataset<'a, D: QueryableDataset<'a>> {
    dataset: D,
    specification: EncodedDatasetSpec<D::InternalTerm>,
    limits: Limits,
    cancellation_token: CancellationToken,
    _lifetime: PhantomData<&'a ()>,
}

impl<'a, D: QueryableDataset<'a>> EvalDataset<'a, D> {
    fn new(
        mut dataset: D,
        specification: QueryDatasetSpecification,
        limits: Limits,
    ) -> Result<Self, QueryEvaluationError> {
        let cancellation_token = limits.token().clone();
        dataset.set_cancellation_token(cancellation_token.clone());
        let specification = EncodedDatasetSpec {
            default: specification
                .default
                .map(|graph_names| {
                    graph_names
                        .into_iter()
                        .map(|graph_name| {
                            Ok(match graph_name {
                                GraphName::NamedNode(n) => {
                                    Some(dataset.internalize_term(n.into())?)
                                }
                                GraphName::BlankNode(n) => {
                                    Some(dataset.internalize_term(n.into())?)
                                }
                                GraphName::DefaultGraph => None,
                            })
                        })
                        .collect()
                })
                .transpose()
                .map_err(|e: D::Error| QueryEvaluationError::Dataset(Box::new(e)))?,
            named: specification
                .named
                .map(|graph_names| {
                    graph_names
                        .into_iter()
                        .map(|graph_name| dataset.internalize_term(graph_name.into()))
                        .collect()
                })
                .transpose()
                .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))?,
        };
        Ok(Self {
            dataset,
            specification,
            limits,
            cancellation_token,
            _lifetime: PhantomData,
        })
    }

    fn underlying_internal_quads_for_pattern(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_name: Option<Option<&D::InternalTerm>>,
    ) -> impl Iterator<Item = Result<InternalQuad<D::InternalTerm>, QueryEvaluationError>> + use<'a, D>
    {
        let cancellation_token = self.cancellation_token.clone();
        self.dataset
            .internal_quads_for_pattern(subject, predicate, object, graph_name)
            .map(move |r| {
                cancellation_token.ensure_alive()?;
                r.map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
            })
    }

    fn underlying_internal_triples_for_pattern(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_names: Option<&[Option<D::InternalTerm>]>,
    ) -> impl Iterator<Item = Result<InternalTriple<D::InternalTerm>, QueryEvaluationError>> + use<'a, D>
    {
        let cancellation_token = self.cancellation_token.clone();
        self.dataset
            .internal_triples_for_pattern(subject, predicate, object, graph_names)
            .map(move |r| {
                cancellation_token.ensure_alive()?;
                r.map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
            })
    }

    /// Counts what `internal_quads_for_pattern` returns, or returns `None` if the dataset can't do it faster
    fn count_internal_quads(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_name: Option<Option<&D::InternalTerm>>,
    ) -> Option<Result<u64, QueryEvaluationError>> {
        let graph_name = self.graph_to_count(graph_name)?;
        if let Err(error) = self.limits.ensure_alive() {
            return Some(Err(error));
        }
        let count = (self.dataset).count_internal_quads(subject, predicate, object, graph_name)?;
        Some(
            count
                .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
                .and_then(|n| {
                    self.limits.ensure_alive()?;
                    Ok(n)
                }),
        )
    }

    /// Counts what `internal_quads_for_pattern` returns for each term in a place,
    /// or returns `None` if the dataset can't do it faster
    fn count_internal_quads_by(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_name: Option<Option<&D::InternalTerm>>,
        place: crate::dataset::QuadPlace,
    ) -> Option<counting::Counts<'a, D::InternalTerm>> {
        let graph_name = self.graph_to_count(graph_name)?;
        if let Err(error) = self.limits.ensure_alive() {
            return Some(Box::new(once(Err(error))));
        }
        let mut counts = self
            .dataset
            .count_internal_quads_by(subject, predicate, object, graph_name, place)?;
        let limits = self.limits.clone();
        let mut finished = false;
        Some(Box::new(from_fn(move || {
            if finished {
                return None;
            }
            if let Err(error) = limits.ensure_alive() {
                finished = true;
                return Some(Err(error));
            }
            let next = counts.next();
            // The index may stop at cancellation without returning a final item.
            if let Err(error) = limits.ensure_alive() {
                finished = true;
                return Some(Err(error));
            }
            finished = next.is_none();
            next.map(|row| row.map_err(|e| QueryEvaluationError::Dataset(Box::new(e))))
        })))
    }

    /// The graph read by a pattern, with Some(None) for all named graphs,
    /// or `None` if the dataset of the query makes it something else
    #[expect(clippy::option_option)]
    fn graph_to_count<'b>(
        &'b self,
        graph_name: Option<Option<&'b D::InternalTerm>>,
    ) -> Option<Option<Option<&'b D::InternalTerm>>> {
        let named = self.specification.named.as_ref();
        match graph_name {
            Some(Some(name)) => named
                .is_none_or(|names| names.contains(name))
                .then_some(graph_name),
            Some(None) => match self.specification.default.as_deref()? {
                [name] => Some(Some(name.as_ref())),
                _ => None,
            },
            None => named.is_none().then_some(None),
        }
    }

    fn internal_quads_for_pattern(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_name: Option<Option<&D::InternalTerm>>,
    ) -> Box<dyn Iterator<Item = Result<InternalQuad<D::InternalTerm>, QueryEvaluationError>> + 'a>
    {
        // The lookup might not return any quad, so checking the cancellation on each returned quad is not enough
        if let Err(error) = self.cancellation_token.ensure_alive() {
            return Box::new(once(Err(error)));
        }
        if let Some(graph_name) = graph_name {
            // A graph (named or default), has been specified, we only query it
            if let Some(graph_name) = graph_name {
                // We query a specific named graph of data (possibly including the global default graph)
                if self
                    .specification
                    .named
                    .as_ref()
                    .is_none_or(|d| d.contains(graph_name))
                {
                    // It is in the set of allowed named graphs (if this set exists), we query it
                    Box::new(self.underlying_internal_quads_for_pattern(
                        subject,
                        predicate,
                        object,
                        Some(Some(graph_name)),
                    ))
                } else {
                    Box::new(empty())
                }
            } else if let Some(default_graph_graphs) = &self.specification.default {
                // The default graph is queried, and it is set to something and not the union of all graphs
                if default_graph_graphs.len() == 1 {
                    // There is a single graph in the default graph, we return it directly
                    Box::new(
                        self.underlying_internal_quads_for_pattern(
                            subject,
                            predicate,
                            object,
                            Some(default_graph_graphs[0].as_ref()),
                        )
                        .map(|quad| {
                            let mut quad = quad?;
                            quad.graph_name = None;
                            Ok(quad)
                        }),
                    )
                } else {
                    Box::new(
                        self.underlying_internal_triples_for_pattern(
                            subject,
                            predicate,
                            object,
                            Some(default_graph_graphs),
                        )
                        .map(|triple| triple.map(internal_triple_to_quad)),
                    )
                }
            } else {
                // The default graph has not been set, it is the union of all graphs, we query all graphs
                Box::new(
                    self.underlying_internal_triples_for_pattern(subject, predicate, object, None)
                        .map(|triple| triple.map(internal_triple_to_quad)),
                )
            }
        } else if let Some(named_graphs) = &self.specification.named {
            // The list of possible named graphs has been set, we only query these named graphs
            let iters = named_graphs
                .iter()
                .map(|graph_name| {
                    self.underlying_internal_quads_for_pattern(
                        subject,
                        predicate,
                        object,
                        Some(Some(graph_name)),
                    )
                })
                .collect::<Vec<_>>();
            Box::new(iters.into_iter().flatten())
        } else {
            // We query all named graphs because the list of named graphs has not been set
            Box::new(
                self.underlying_internal_quads_for_pattern(subject, predicate, object, None)
                    .filter(|q| !q.as_ref().is_ok_and(|q| q.graph_name.is_none())),
            )
        }
    }

    fn internal_named_graphs(
        &self,
    ) -> Box<dyn Iterator<Item = Result<D::InternalTerm, QueryEvaluationError>> + 'a> {
        if let Some(named_graphs) = &self.specification.named {
            Box::new(
                named_graphs
                    .iter()
                    .cloned()
                    .map(Ok)
                    .collect::<Vec<_>>()
                    .into_iter(),
            )
        } else {
            let cancellation_token = self.cancellation_token.clone();
            Box::new(self.dataset.internal_named_graphs().map(move |r| {
                cancellation_token.ensure_alive()?;
                r.map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
            }))
        }
    }

    fn contains_internal_graph_name(
        &self,
        graph_name: &D::InternalTerm,
    ) -> Result<bool, QueryEvaluationError> {
        if let Some(named_graphs) = &self.specification.named {
            Ok(named_graphs.contains(graph_name))
        } else {
            self.dataset
                .contains_internal_graph_name(graph_name)
                .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
        }
    }

    fn internalize_term(&self, term: Term) -> Result<D::InternalTerm, QueryEvaluationError> {
        self.dataset
            .internalize_term(term)
            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
    }

    fn externalize_term(&self, term: D::InternalTerm) -> Result<Term, QueryEvaluationError> {
        self.dataset
            .externalize_term(term)
            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
    }

    fn externalize_expression_term(
        &self,
        term: D::InternalTerm,
    ) -> Result<ExpressionTerm, QueryEvaluationError> {
        self.dataset
            .externalize_expression_term(term)
            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
    }

    fn internalize_expression_term(
        &self,
        term: ExpressionTerm,
    ) -> Result<D::InternalTerm, QueryEvaluationError> {
        self.dataset
            .internalize_expression_term(term)
            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
    }

    fn internal_term_effective_boolean_value(
        &self,
        term: D::InternalTerm,
    ) -> Result<Option<bool>, QueryEvaluationError> {
        self.dataset
            .internal_term_effective_boolean_value(term)
            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
    }
}

struct EncodedDatasetSpec<T> {
    default: Option<Vec<Option<T>>>,
    named: Option<Vec<T>>,
}

#[derive(Clone)]
pub struct InternalTuple<T> {
    // Solution metadata is never projected, compared or hashed as a binding.
    blank_nodes: BlankNodeScope,
    inner: Vec<Option<T>>,
    graph_name: Option<T>,
}

impl<T> InternalTuple<T> {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            blank_nodes: BlankNodeScope::default(),
            inner: Vec::with_capacity(capacity),
            graph_name: None,
        }
    }

    pub(crate) fn values(&self) -> &[Option<T>] {
        &self.inner
    }

    pub fn contains(&self, index: usize) -> bool {
        self.inner.get(index).is_some_and(Option::is_some)
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.inner.get(index).and_then(Option::as_ref)
    }
}

impl<T: Clone> InternalTuple<T> {
    pub fn set(&mut self, index: usize, value: T) {
        if self.inner.len() <= index {
            self.inner.resize(index + 1, None);
        }
        self.inner[index] = Some(value);
    }
}

impl<T: Clone + Eq> InternalTuple<T> {
    pub fn combine_with(&self, other: &Self) -> Option<Self> {
        self.combine_values(other.values())
    }

    pub(crate) fn combine_values(&self, other: &[Option<T>]) -> Option<Self> {
        let (longer, shorter) = if self.inner.len() >= other.len() {
            (self.values(), other)
        } else {
            (other, self.values())
        };
        let mut result = longer.to_vec();
        for (slot, value) in result.iter_mut().zip(shorter) {
            if let Some(value) = value {
                if let Some(existing) = slot {
                    if existing != value {
                        return None;
                    }
                } else {
                    *slot = Some(value.clone());
                }
            }
        }
        Some(Self {
            blank_nodes: BlankNodeScope::default(),
            inner: result,
            graph_name: self.graph_name.clone(),
        })
    }
}

impl<T: Eq> PartialEq for InternalTuple<T> {
    #[inline]
    fn eq(&self, other: &InternalTuple<T>) -> bool {
        self.inner == other.inner
    }
}

impl<T: Eq> Eq for InternalTuple<T> {}

impl<T: Hash> Hash for InternalTuple<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inner.hash(state)
    }
}

impl<T> IntoIterator for InternalTuple<T> {
    type Item = Option<T>;
    type IntoIter = std::vec::IntoIter<Option<T>>;

    fn into_iter(self) -> Self::IntoIter {
        self.inner.into_iter()
    }
}

pub(crate) type InternalTuplesIterator<'a, T> =
    Box<dyn Iterator<Item = Result<InternalTuple<T>, QueryEvaluationError>> + 'a>;

fn error_before_drop<'a, T: 'a>(
    error: QueryEvaluationError,
    kept: impl Sized + 'a,
) -> InternalTuplesIterator<'a, T> {
    Box::new(once(Err(error)).inspect(move |_| {
        let _: &_ = &kept;
    }))
}

pub struct SimpleEvaluator<'a, D: QueryableDataset<'a>> {
    dataset: Rc<EvalDataset<'a, D>>,
    base_iri: Option<Iri<OxString>>,
    now: DateTime,
    service_handler: Rc<ServiceHandlerRegistry>,
    custom_functions: Rc<CustomFunctionRegistry>,
    custom_aggregate_functions: Rc<CustomAggregateFunctionRegistry>,
    run_stats: bool,
    explain: bool,
}

impl<'a, D: QueryableDataset<'a>> SimpleEvaluator<'a, D> {
    pub fn new(
        dataset: D,
        base_iri: Option<Iri<OxString>>,
        now: DateTime,
        service_handler: Rc<ServiceHandlerRegistry>,
        custom_functions: Rc<CustomFunctionRegistry>,
        custom_aggregate_functions: Rc<CustomAggregateFunctionRegistry>,
        limits: Limits,
        dataset_spec: QueryDatasetSpecification,
        run_stats: bool,
        explain: bool,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(Self {
            dataset: Rc::new(EvalDataset::new(dataset, dataset_spec, limits)?),
            base_iri,
            now,
            service_handler,
            custom_functions,
            custom_aggregate_functions,
            run_stats,
            explain,
        })
    }

    pub fn evaluate_select(
        &self,
        expression: &QueryExpression,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QuerySolutionIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.query_expression_evaluator(expression, &mut variables);
        let eval = match eval {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        let from = match encode_initial_bindings(&self.dataset, &variables, substitutions) {
            Ok(from) => from,
            Err(e) => return (Err(e), stats),
        };
        (
            Ok(decode_bindings(
                Rc::clone(&self.dataset),
                eval(from),
                Arc::from(variables),
            )),
            stats,
        )
    }

    pub fn evaluate_ask(
        &self,
        expression: &QueryExpression,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (Result<bool, QueryEvaluationError>, Rc<EvalNodeWithStats>) {
        let mut variables = Vec::new();
        let (eval, stats) = self.query_expression_evaluator(expression, &mut variables);
        let eval = match eval {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        let from = match encode_initial_bindings(&self.dataset, &variables, substitutions) {
            Ok(from) => from,
            Err(e) => return (Err(e), stats),
        };
        // We apply the same table as the or operation:
        // we return true if we get any valid tuple, an error if we get an error and false otherwise
        let mut error = None;
        for solution in eval(from) {
            match solution {
                Ok(_) => return (Ok(true), stats),
                Err(e) if e.can_be_silent() => {
                    error.get_or_insert(e);
                }
                Err(e) => return (Err(e), stats),
            }
        }
        (
            if let Some(e) = error {
                Err(e)
            } else {
                Ok(false)
            },
            stats,
        )
    }

    pub fn evaluate_construct(
        &self,
        expression: &QueryExpression,
        template: &[TripleTemplate],
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QueryTripleIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.query_expression_evaluator(expression, &mut variables);
        let eval = match eval {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        let mut bnodes = Vec::new();
        let template = template
            .iter()
            .filter_map(|t| {
                Some(TripleTemplateValue {
                    subject: TermTemplateValue::from_term_or_variable(
                        &t.subject,
                        &mut variables,
                        &mut bnodes,
                    )?,
                    predicate: TermTemplateValue::from_named_node_or_variable(
                        &t.predicate,
                        &mut variables,
                    ),
                    object: TermTemplateValue::from_term_or_variable(
                        &t.object,
                        &mut variables,
                        &mut bnodes,
                    )?,
                })
            })
            .collect::<Vec<_>>();
        let template_cells = match template.iter().map(|t| self.template_cells(t)).collect() {
            Ok(template_cells) => template_cells,
            Err(error) => return (Err(error), stats),
        };
        let from = match encode_initial_bindings(&self.dataset, &variables, substitutions) {
            Ok(from) => from,
            Err(e) => return (Err(e), stats),
        };
        (
            Ok(QueryTripleIter::new(ConstructIterator {
                eval: self.clone(),
                iter: eval(from),
                template,
                buffered_results: Vec::default(),
                template_cells,
                already_emitted_results: RowSet::new(&self.dataset.limits),
                bnodes: Vec::default(),
            })),
            stats,
        )
    }

    /// The parts of the template, or `None` if it gives another triple for each solution
    fn template_cells(
        &self,
        template: &TripleTemplateValue,
    ) -> Result<Option<[TemplateCell<D::InternalTerm>; 3]>, QueryEvaluationError> {
        let cell = |value: &TermTemplateValue| {
            Ok::<_, QueryEvaluationError>(match value {
                TermTemplateValue::Constant(term) => {
                    Some(TemplateCell::Constant(self.encode_term(term.clone())?))
                }
                TermTemplateValue::Variable(variable) => Some(TemplateCell::Variable(*variable)),
                // We allocate new blank nodes for each solution
                TermTemplateValue::BlankNode(_) => None,
                #[cfg(feature = "sparql-12")]
                TermTemplateValue::Triple(_) => None,
            })
        };
        Ok(
            if let (Some(subject), Some(predicate), Some(object)) = (
                cell(&template.subject)?,
                cell(&template.predicate)?,
                cell(&template.object)?,
            ) {
                Some([subject, predicate, object])
            } else {
                None
            },
        )
    }

    pub fn evaluate_describe(
        &self,
        expression: &QueryExpression,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QueryTripleIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.query_expression_evaluator(expression, &mut variables);
        let eval = match eval {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        let from = match encode_initial_bindings(&self.dataset, &variables, substitutions) {
            Ok(from) => from,
            Err(e) => return (Err(e), stats),
        };
        (
            Ok(QueryTripleIter::new(DescribeIterator {
                eval: self.clone(),
                tuples_to_describe: eval(from),
                nodes_described: RowSet::new(&self.dataset.limits),
                nodes_to_describe: Vec::default(),
                quads: Box::new(empty()),
            })),
            stats,
        )
    }

    pub fn query_expression_evaluator(
        &self,
        query_expression: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
    ) -> (
        Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        self.first_solutions_evaluator(query_expression, encoded_variables, None, None)
    }

    fn first_solutions_evaluator(
        &self,
        query_expression: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        needed: Option<usize>,
        comparison: Option<&Expression>,
    ) -> (
        Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut stat_children = Vec::new();
        let mut lookup = None;
        let evaluator = match query_expression {
            QueryExpression::Values {
                variables,
                bindings,
            } => self.values_evaluator(variables, bindings, encoded_variables),
            QueryExpression::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            } => self.quad_pattern_evaluator(
                subject,
                predicate,
                object,
                graph_name.as_ref(),
                encoded_variables,
            ),
            QueryExpression::Path {
                subject,
                path,
                object,
            } => self.path_evaluator(subject, path, object, encoded_variables),
            QueryExpression::Graph { graph_name, inner } => {
                self.graph_evaluator(graph_name, inner, encoded_variables, &mut stat_children)
            }
            QueryExpression::Join {
                left,
                right,
                algorithm,
            } => self.join_evaluator(
                left,
                right,
                algorithm,
                comparison,
                encoded_variables,
                &mut stat_children,
            ),
            #[cfg(feature = "sep-0006")]
            QueryExpression::Lateral { left, right } => self.lateral_evaluator(
                left,
                right,
                encoded_variables,
                &mut stat_children,
                &mut lookup,
            ),
            QueryExpression::Minus {
                left,
                right,
                algorithm,
            } => self.minus_evaluator(
                left,
                right,
                algorithm,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::LeftJoin {
                left,
                right,
                expression,
                algorithm,
            } => self.left_join_evaluator(
                left,
                right,
                expression,
                algorithm,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::Filter { inner, expression } => self.filter_evaluator(
                inner,
                expression,
                encoded_variables,
                &mut stat_children,
                &mut lookup,
            ),
            QueryExpression::Union { inner } => {
                self.union_evaluator(inner, encoded_variables, &mut stat_children)
            }
            QueryExpression::ExtendSequence { inner, bindings } => self.extend_sequence_evaluator(
                inner,
                bindings,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::Extend {
                inner,
                variable,
                expression,
            } => self.extend_evaluator(
                inner,
                variable,
                expression,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::OrderBy { inner, expression } => self.order_by_evaluator(
                inner,
                expression,
                encoded_variables,
                &mut stat_children,
                needed,
            ),
            QueryExpression::Distinct { inner } => {
                self.distinct_evaluator(inner, encoded_variables, &mut stat_children)
            }
            QueryExpression::Reduced { inner } => {
                self.reduced_evaluator(inner, encoded_variables, &mut stat_children)
            }
            QueryExpression::Slice {
                inner,
                offset,
                limit,
            } => self.slice_evaluator(
                inner,
                *offset,
                *limit,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::Project { inner, variables } => self.project_evaluator(
                inner,
                variables,
                encoded_variables,
                &mut stat_children,
                needed,
            ),
            QueryExpression::Group {
                inner,
                aggregates,
                variables,
            } => self.group_evaluator(
                inner,
                aggregates,
                variables,
                encoded_variables,
                &mut stat_children,
            ),
            QueryExpression::Service {
                name,
                inner,
                silent,
            } => self.service_evaluator(name, inner, *silent, encoded_variables),
        };
        let stats = Rc::new(EvalNodeWithStats {
            // Formatting recurses per IN item, so only when explaining.
            label: if self.explain {
                let mut label = eval_node_label(query_expression);
                if let Some(kind) = lookup {
                    label = format!("{label} [{kind}]");
                }
                match query_expression {
                    QueryExpression::Join { left, right, .. }
                        if comparison.is_some_and(|expr| {
                            value_pair(left, right, expr, &self.custom_functions).is_some()
                        }) =>
                    {
                        format!("{label} [value index]")
                    }
                    QueryExpression::LeftJoin {
                        left,
                        right,
                        expression,
                        ..
                    } if value_pair(left, right, expression, &self.custom_functions).is_some() => {
                        if matches!(left.as_ref(), QueryExpression::Values { .. })
                            && matches!(right.as_ref(), QueryExpression::QuadPattern { .. })
                        {
                            format!(
                                "{} [value index]",
                                label.replace("HashBuildRightProbeLeft", "HashBuildLeftProbeRight")
                            )
                        } else {
                            format!("{label} [value index]")
                        }
                    }
                    QueryExpression::Filter { inner, expression }
                        if crate::values::correlated_equality(
                            inner,
                            expression,
                            &self.custom_functions,
                        )
                        .is_some() =>
                    {
                        format!("{label} [repeated value lookup]")
                    }
                    _ => label,
                }
            } else {
                String::new()
            },
            children: stat_children,
            exec_count: Cell::new(0),
            exec_duration: Cell::new(self.run_stats.then(DayTimeDuration::default)),
        });
        let mut evaluator = match evaluator {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        if self.run_stats {
            let stats = Rc::clone(&stats);
            evaluator = Rc::new(move |tuple| {
                let start = Timer::now();
                let inner = evaluator(tuple);
                let duration = start.elapsed();
                stats.exec_duration.set(
                    stats
                        .exec_duration
                        .get()
                        .and_then(|d| d.checked_add(duration?)),
                );
                Box::new(StatsIterator {
                    inner,
                    stats: Rc::clone(&stats),
                })
            })
        }
        (Ok(evaluator), stats)
    }

    fn values_evaluator(
        &self,
        variables: &[Variable],
        bindings: &[Vec<Option<GroundTerm>>],
        encoded_variables: &mut Vec<Variable>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let encoding = variables
            .iter()
            .map(|v| encode_variable(encoded_variables, v))
            .collect::<Vec<_>>();
        let encoded_tuples = bindings
            .iter()
            .map(|row| {
                let mut result = InternalTuple::with_capacity(variables.len());
                for (key, value) in row.iter().enumerate() {
                    if let Some(term) = value {
                        result.set(
                            encoding[key],
                            match term {
                                GroundTerm::NamedNode(node) => self.encode_term(node.clone()),
                                GroundTerm::Literal(literal) => self.encode_term(literal.clone()),
                                #[cfg(feature = "sparql-12")]
                                GroundTerm::Triple(triple) => self.encode_triple(triple),
                            }?,
                        );
                    }
                }
                Ok(result)
            })
            .collect::<Result<Vec<_>, QueryEvaluationError>>()?;
        Ok(Rc::new(move |from| {
            Box::new(
                encoded_tuples
                    .iter()
                    .filter_map(move |t| from.combine_with(t))
                    .map(Ok)
                    .collect::<Vec<_>>()
                    .into_iter(),
            )
        }))
    }

    fn quad_pattern_evaluator(
        &self,
        subject: &TermPattern,
        predicate: &NamedNodePattern,
        object: &TermPattern,
        graph_name: Option<&NamedNodePattern>,
        encoded_variables: &mut Vec<Variable>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let subject_selector =
            TupleSelector::from_term_pattern(subject, encoded_variables, &self.dataset)?;
        let predicate_selector =
            TupleSelector::from_named_node_pattern(predicate, encoded_variables, &self.dataset)?;
        let object_selector =
            TupleSelector::from_term_pattern(object, encoded_variables, &self.dataset)?;
        let graph_name_selector = if let Some(graph_name) = graph_name {
            Some(TupleSelector::from_named_node_pattern(
                graph_name,
                encoded_variables,
                &self.dataset,
            )?)
        } else {
            None
        };
        let dataset = Rc::clone(&self.dataset);
        Ok(Rc::new(move |from| {
            let input_subject = match subject_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            let input_predicate = match predicate_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            let input_object = match object_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            let input_graph_name = if let Some(graph_name_selector) = &graph_name_selector {
                match graph_name_selector.get_pattern_value(
                    &from,
                    #[cfg(feature = "sparql-12")]
                    &dataset,
                ) {
                    Ok(value) => value,
                    Err(e) => return Box::new(once(Err(e))),
                }
                .map(Some)
            } else {
                Some(from.graph_name.clone()) // default graph
            };
            let iter = dataset.internal_quads_for_pattern(
                input_subject.as_ref(),
                input_predicate.as_ref(),
                input_object.as_ref(),
                input_graph_name.as_ref().map(|g| g.as_ref()),
            );
            let subject_selector = subject_selector.clone();
            let predicate_selector = predicate_selector.clone();
            let object_selector = object_selector.clone();
            let graph_name_selector = graph_name_selector.clone();
            #[cfg(feature = "sparql-12")]
            let dataset = Rc::clone(&dataset);
            Box::new(
                iter.map(move |quad| {
                    let quad = quad?;
                    let mut new_tuple = from.clone();
                    if !put_pattern_value::<D>(
                        &subject_selector,
                        quad.subject,
                        &mut new_tuple,
                        #[cfg(feature = "sparql-12")]
                        &dataset,
                    )? {
                        return Ok(None);
                    }
                    if !put_pattern_value::<D>(
                        &predicate_selector,
                        quad.predicate,
                        &mut new_tuple,
                        #[cfg(feature = "sparql-12")]
                        &dataset,
                    )? {
                        return Ok(None);
                    }
                    if !put_pattern_value::<D>(
                        &object_selector,
                        quad.object,
                        &mut new_tuple,
                        #[cfg(feature = "sparql-12")]
                        &dataset,
                    )? {
                        return Ok(None);
                    }
                    if let Some(graph_name_selector) = &graph_name_selector {
                        let Some(quad_graph_name) = quad.graph_name else {
                            return Err(QueryEvaluationError::UnexpectedDefaultGraph);
                        };
                        if !put_pattern_value::<D>(
                            graph_name_selector,
                            quad_graph_name,
                            &mut new_tuple,
                            #[cfg(feature = "sparql-12")]
                            &dataset,
                        )? {
                            return Ok(None);
                        }
                    }
                    Ok(Some(new_tuple))
                })
                .filter_map(Result::transpose),
            )
        }))
    }

    fn path_evaluator(
        &self,
        subject: &TermPattern,
        path: &PropertyPathExpression,
        object: &TermPattern,
        encoded_variables: &mut Vec<Variable>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let subject_selector =
            TupleSelector::from_term_pattern(subject, encoded_variables, &self.dataset)?;
        let path = self.encode_property_path(path, false)?;
        let object_selector =
            TupleSelector::from_term_pattern(object, encoded_variables, &self.dataset)?;
        let dataset = Rc::clone(&self.dataset);
        Ok(Rc::new(move |from| {
            let input_subject = match subject_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            let path_eval = PathEvaluator {
                dataset: Rc::clone(&dataset),
            };
            let input_object = match object_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            match (input_subject, input_object) {
                (Some(input_subject), Some(input_object)) => Box::new(
                    path_eval
                        .eval_closed(
                            &path,
                            &input_subject,
                            &input_object,
                            from.graph_name.as_ref(),
                        )
                        .map(move |r| r.map(|()| from.clone())),
                ),
                (Some(input_subject), None) => {
                    let object_selector = object_selector.clone();
                    #[cfg(feature = "sparql-12")]
                    let dataset = Rc::clone(&dataset);
                    Box::new(
                        path_eval
                            .eval_from(&path, &input_subject, from.graph_name.as_ref())
                            .map(move |o| {
                                let o = o?;
                                let mut new_tuple = from.clone();
                                if !put_pattern_value::<D>(
                                    &object_selector,
                                    o,
                                    &mut new_tuple,
                                    #[cfg(feature = "sparql-12")]
                                    &dataset,
                                )? {
                                    return Ok(None);
                                }
                                Ok(Some(new_tuple))
                            })
                            .filter_map(Result::transpose),
                    )
                }
                (None, Some(input_object)) => {
                    let subject_selector = subject_selector.clone();
                    #[cfg(feature = "sparql-12")]
                    let dataset = Rc::clone(&dataset);
                    Box::new(
                        path_eval
                            .eval_to(&path, &input_object, from.graph_name.as_ref())
                            .map(move |s| {
                                let s = s?;
                                let mut new_tuple = from.clone();
                                if !put_pattern_value::<D>(
                                    &subject_selector,
                                    s,
                                    &mut new_tuple,
                                    #[cfg(feature = "sparql-12")]
                                    &dataset,
                                )? {
                                    return Ok(None);
                                }
                                Ok(Some(new_tuple))
                            })
                            .filter_map(Result::transpose),
                    )
                }
                (None, None) => {
                    let subject_selector = subject_selector.clone();
                    let object_selector = object_selector.clone();
                    #[cfg(feature = "sparql-12")]
                    let dataset = Rc::clone(&dataset);
                    Box::new(
                        path_eval
                            .eval_open(&path, from.graph_name.as_ref())
                            .map(move |t| {
                                let (s, o) = t?;
                                let mut new_tuple = from.clone();
                                if !put_pattern_value::<D>(
                                    &subject_selector,
                                    s,
                                    &mut new_tuple,
                                    #[cfg(feature = "sparql-12")]
                                    &dataset,
                                )? {
                                    return Ok(None);
                                }
                                if !put_pattern_value::<D>(
                                    &object_selector,
                                    o,
                                    &mut new_tuple,
                                    #[cfg(feature = "sparql-12")]
                                    &dataset,
                                )? {
                                    return Ok(None);
                                }
                                Ok(Some(new_tuple))
                            })
                            .filter_map(Result::transpose),
                    )
                }
            }
        }))
    }

    fn graph_evaluator(
        &self,
        graph_name: &NamedNodePattern,
        inner: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        let graph_name_selector =
            TupleSelector::from_named_node_pattern(graph_name, encoded_variables, &self.dataset)?;
        let dataset = Rc::clone(&self.dataset);
        Ok(Rc::new(move |mut from| {
            let input_graph_name = match graph_name_selector.get_pattern_value(
                &from,
                #[cfg(feature = "sparql-12")]
                &dataset,
            ) {
                Ok(value) => value,
                Err(e) => return Box::new(once(Err(e))),
            };
            if let Some(input_graph_name) = input_graph_name {
                match dataset.contains_internal_graph_name(&input_graph_name) {
                    Ok(true) => {
                        let previous_graph_name = take(&mut from.graph_name);
                        from.graph_name = Some(input_graph_name);
                        Box::new(child(from).map(move |tuple| {
                            let mut tuple = tuple?;
                            tuple.graph_name.clone_from(&previous_graph_name);
                            Ok(tuple)
                        }))
                    }
                    Ok(false) => Box::new(empty()),
                    Err(e) => Box::new(once(Err(e))),
                }
            } else {
                let graph_name_selector = graph_name_selector.clone();
                let child = Rc::clone(&child);
                #[cfg(feature = "sparql-12")]
                let dataset = Rc::clone(&dataset);
                let previous_graph_name = take(&mut from.graph_name);
                Box::new(
                    dataset
                        .internal_named_graphs()
                        .flat_map_ok(move |graph_name| {
                            let graph_name_selector = graph_name_selector.clone();
                            #[cfg(feature = "sparql-12")]
                            let dataset = Rc::clone(&dataset);
                            let previous_graph_name = previous_graph_name.clone();
                            let mut from = from.clone();
                            from.graph_name = Some(graph_name.clone());
                            child(from)
                                .map(move |tuple| {
                                    let mut tuple = tuple?;
                                    if !put_pattern_value::<D>(
                                        &graph_name_selector,
                                        graph_name.clone(),
                                        &mut tuple,
                                        #[cfg(feature = "sparql-12")]
                                        &dataset,
                                    )? {
                                        return Ok(None);
                                    }
                                    tuple.graph_name.clone_from(&previous_graph_name);
                                    Ok(Some(tuple))
                                })
                                .filter_map(Result::transpose)
                        }),
                )
            }
        }))
    }

    fn value_evaluator(
        &self,
        expr: &Expression,
        same: bool,
        variables: &mut Vec<Variable>,
        children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<ValueEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let read = self.expression_evaluator(expr, variables, children)?;
        Ok(Rc::new(move |tuple| {
            Ok(read(tuple)?.and_then(|value| ValueHash::new(&value, same)))
        }))
    }

    fn join_evaluator(
        &self,
        left: &QueryExpression,
        right: &QueryExpression,
        algorithm: &JoinAlgorithm,
        comparison: Option<&Expression>,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let pair =
            comparison.and_then(|expr| value_pair(left, right, expr, &self.custom_functions));
        let (left_key, right_key) = if let Some((a, b, same)) = pair {
            (
                Some(self.value_evaluator(a, same, encoded_variables, stat_children)?),
                Some(self.value_evaluator(b, same, encoded_variables, stat_children)?),
            )
        } else {
            (None, None)
        };
        let (left, left_stats) = self.query_expression_evaluator(left, encoded_variables);
        stat_children.push(left_stats);
        let (right, right_stats) = self.query_expression_evaluator(right, encoded_variables);
        stat_children.push(right_stats);
        let left = left?;
        let right = right?;

        match algorithm {
            JoinAlgorithm::HashBuildLeftProbeRight { keys } => {
                let build = left;
                let probe = right;
                let keys = keys
                    .iter()
                    .map(|v| encode_variable(encoded_variables, v))
                    .collect::<Vec<_>>();
                let limits = self.dataset.limits.clone();
                Ok(Rc::new(move |from| {
                    let mut built = JoinTable::new(&keys, &limits);
                    let mut build_iter = build(from.clone());
                    let error = built.fill(&mut build_iter, left_key.as_ref()).err();
                    let error = match error {
                        Some(error) if !error.can_be_silent() => {
                            return error_before_drop(error, (built, build_iter));
                        }
                        other => other,
                    };
                    if built.is_empty() && error.is_none() {
                        return Box::new(empty());
                    }
                    let mut probe_iter = probe(from).peekable();
                    if probe_iter.peek().is_none() {
                        return Box::new(empty());
                    }
                    if let Some(error) = error {
                        return Box::new(once(Err(error)));
                    }
                    let mut join = JoinIterator::new(Box::new(probe_iter), built, None);
                    join.probe_value.clone_from(&right_key);
                    Box::new(join)
                }))
            }
        }
    }

    #[cfg(feature = "sep-0006")]
    fn lateral_evaluator(
        &self,
        left: &QueryExpression,
        right: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
        lookup: &mut Option<&'static str>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (left, left_stats) = self.query_expression_evaluator(left, encoded_variables);
        stat_children.push(left_stats);
        let left = left?;

        if let QueryExpression::Filter { inner, expression } = right
            && let Some(probe) =
                probe::compile(self, inner, expression, encoded_variables, stat_children)?
        {
            *lookup = Some("batched filter lookup");
            return Ok(probe.batch(left));
        }
        if let QueryExpression::LeftJoin {
            left: nested_left,
            right: nested_right,
            expression,
            ..
        } = right
            && nested_left.is_empty_singleton()
        {
            // We are in a ForLoopLeftJoin
            let right = QueryExpression::filter(nested_right.as_ref().clone(), expression.clone());
            let (right, right_stats) = self.query_expression_evaluator(&right, encoded_variables);
            stat_children.push(right_stats);
            let right = right?;
            return Ok(Rc::new(move |from| {
                Box::new(ForLoopLeftJoinIterator {
                    right_evaluator: Rc::clone(&right),
                    left_iter: left(from.clone()),
                    current_right: Box::new(empty()),
                    left_tuple_to_yield: None,
                })
            }));
        }
        let (right, right_stats) = self.query_expression_evaluator(right, encoded_variables);
        stat_children.push(right_stats);
        let right = right?;
        Ok(Rc::new(move |from| {
            let right = Rc::clone(&right);
            Box::new(left(from.clone()).flat_map(move |t| match t {
                Ok(t) => right(t),
                Err(e) => Box::new(once(Err(e))),
            }))
        }))
    }

    fn minus_evaluator(
        &self,
        left: &QueryExpression,
        right: &QueryExpression,
        algorithm: &MinusAlgorithm,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (left, left_stats) = self.query_expression_evaluator(left, encoded_variables);
        stat_children.push(left_stats);
        let (right, right_stats) = self.query_expression_evaluator(right, encoded_variables);
        stat_children.push(right_stats);
        let left = left?;
        let right = right?;

        match algorithm {
            MinusAlgorithm::HashBuildRightProbeLeft { keys } => {
                let keys = keys
                    .iter()
                    .map(|v| encode_variable(encoded_variables, v))
                    .collect::<Vec<_>>();
                let limits = self.dataset.limits.clone();
                Ok(Rc::new(move |from| {
                    let mut built = JoinTable::new(&keys, &limits);
                    let mut iter = right(from.clone());
                    if let Err(error) = built.fill(&mut iter, None) {
                        return error_before_drop(error, (built, iter));
                    }
                    if built.is_empty() {
                        return left(from);
                    }
                    Box::new(left(from).filter_map(move |left| {
                        let left = match left {
                            Ok(t) => t,
                            Err(e) => return Some(Err(e)),
                        };
                        let mut candidates = match built.candidates(&left) {
                            Ok(candidates) => candidates,
                            Err(e) => return Some(Err(e)),
                        };
                        while let Some(right) = built.next(&mut candidates) {
                            if let Err(e) = built.check() {
                                return Some(Err(e));
                            }
                            if are_compatible_and_not_disjointed(&left, right) {
                                return None;
                            }
                        }
                        Some(Ok(left))
                    }))
                }))
            }
        }
    }

    fn left_join_evaluator(
        &self,
        left: &QueryExpression,
        right: &QueryExpression,
        expression: &Expression,
        algorithm: &LeftJoinAlgorithm,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let reverse = matches!(left, QueryExpression::Values { .. })
            && matches!(right, QueryExpression::QuadPattern { .. });
        let pair = value_pair(left, right, expression, &self.custom_functions);
        let (left_key, right_key) = if let Some((a, b, same)) = pair {
            (
                Some(self.value_evaluator(a, same, encoded_variables, stat_children)?),
                Some(self.value_evaluator(b, same, encoded_variables, stat_children)?),
            )
        } else {
            (None, None)
        };
        let (left, left_stats) = self.query_expression_evaluator(left, encoded_variables);
        stat_children.push(left_stats);
        let (right, right_stats) = self.query_expression_evaluator(right, encoded_variables);
        stat_children.push(right_stats);
        let left = left?;
        let right = right?;
        let expression = self.effective_boolean_value_expression_evaluator(
            expression,
            encoded_variables,
            stat_children,
        )?;

        match algorithm {
            LeftJoinAlgorithm::HashBuildRightProbeLeft { keys } => {
                // Real hash join
                let keys = keys
                    .iter()
                    .map(|v| encode_variable(encoded_variables, v))
                    .collect::<Vec<_>>();
                let limits = self.dataset.limits.clone();
                Ok(Rc::new(move |from| {
                    let mut built = JoinTable::new(&keys, &limits);
                    if reverse && let (Some(lhs), Some(rhs)) = (&left_key, &right_key) {
                        let mut matched = Vec::new();
                        let mut memory = crate::limits::UsedMemory::new(&limits);
                        for tuple in left(from.clone()) {
                            let result = tuple.and_then(|tuple| {
                                built.check()?;
                                // Keep unbound rows too. The condition rejects their
                                // candidates, but OPTIONAL must still return the row.
                                let key = lhs(&tuple)?.unwrap_or_default();
                                built.push_with_value(tuple.values(), key)?;
                                let capacity = matched.capacity();
                                matched.push(false);
                                memory.add_growth(&matched, capacity)
                            });
                            if let Err(error) = result {
                                return error_before_drop(error, (built, matched));
                            }
                        }
                        if built.is_empty() {
                            return Box::new(empty());
                        }
                        if let Err(error) = built.index() {
                            return error_before_drop(error, (built, matched));
                        }
                        let graph_name = from.graph_name.clone();
                        let mut join =
                            JoinIterator::new(right(from), built, Some(Rc::clone(&expression)));
                        join.probe_value = Some(Rc::clone(rhs));
                        join.graph_name = graph_name;
                        join.unmatched = Some((matched, 0, memory));
                        return Box::new(join);
                    }
                    let mut iter = right(from.clone());
                    if let Err(error) = built.fill(&mut iter, right_key.as_ref()) {
                        return error_before_drop(error, (built, iter));
                    }
                    if built.is_empty() {
                        return left(from);
                    }
                    let mut join =
                        JoinIterator::new(left(from), built, Some(Rc::clone(&expression)));
                    join.probe_value.clone_from(&left_key);
                    Box::new(join)
                }))
            }
        }
    }

    fn filter_evaluator(
        &self,
        inner: &QueryExpression,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
        lookup: &mut Option<&'static str>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        if let Some(probe) =
            probe::compile(self, inner, expression, encoded_variables, stat_children)?
        {
            *lookup = Some("filter lookup");
            return Ok(Rc::new(move |from| probe.single(from)));
        }
        if let Some((source, target)) = probe::indexed_join(inner, expression)
            && let Some(probe) =
                probe::compile(self, target, expression, encoded_variables, stat_children)?
        {
            let (rows, stats) = self.query_expression_evaluator(source, encoded_variables);
            stat_children.push(stats);
            *lookup = Some("indexed join");
            return Ok(probe.batch(rows?));
        }
        let (child, child_stats) =
            self.first_solutions_evaluator(inner, encoded_variables, None, Some(expression));
        stat_children.push(child_stats);
        let child = child?;
        if let Some((right, condition, a, b, same, positive)) =
            crate::values::correlated_equality(inner, expression, &self.custom_functions)
        {
            let (scan, stats) = self.query_expression_evaluator(right, encoded_variables);
            stat_children.push(stats);
            let scan = scan?;
            let lhs = self.value_evaluator(a, same, encoded_variables, stat_children)?;
            let rhs = self.value_evaluator(b, same, encoded_variables, stat_children)?;
            let test = self.effective_boolean_value_expression_evaluator(
                condition,
                encoded_variables,
                stat_children,
            )?;
            let limits = self.dataset.limits.clone();
            return Ok(Rc::new(move |from| {
                let mut matches = crate::matching::Matches::new(
                    Rc::clone(&lhs),
                    Rc::clone(&rhs),
                    Rc::clone(&test),
                    &limits,
                );
                let scan = Rc::clone(&scan);
                Box::new(child(from.clone()).filter_map(move |tuple| {
                    let tuple = match tuple {
                        Ok(t) => t,
                        Err(e) => return Some(Err(e)),
                    };
                    match matches.has_match(&tuple, || scan(from.clone())) {
                        Ok(found) => (found == positive).then_some(Ok(tuple)),
                        Err(e) => Some(Err(e)),
                    }
                }))
            }));
        }
        let expression = self.effective_boolean_value_expression_evaluator(
            expression,
            encoded_variables,
            stat_children,
        )?;
        Ok(Rc::new(move |from| {
            let expression = Rc::clone(&expression);
            Box::new(child(from).filter_map(move |tuple| match tuple {
                Ok(tuple) => match expression(&tuple) {
                    Ok(Some(true)) => Some(Ok(tuple)),
                    Ok(Some(false) | None) => None,
                    Err(error) => Some(Err(error)),
                },
                Err(error) => Some(Err(error)),
            }))
        }))
    }

    fn union_evaluator(
        &self,
        inner: &[QueryExpression],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let children = inner
            .iter()
            .map(|child| {
                let (child, child_stats) =
                    self.query_expression_evaluator(child, encoded_variables);
                stat_children.push(child_stats);
                child
            })
            .collect::<Result<Rc<[_]>, _>>()?;

        Ok(Rc::new(move |from| {
            Box::new(UnionIterator {
                plans: Rc::clone(&children),
                input: from,
                current_iterator: Box::new(empty()),
                current_plan: 0,
            })
        }))
    }

    fn extend_sequence_evaluator(
        &self,
        inner: &QueryExpression,
        bindings: &[(Variable, Expression)],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        let mut steps = Vec::with_capacity(bindings.len());
        for (variable, expression) in bindings {
            let position = encode_variable(encoded_variables, variable);
            let step = if let Some(evaluator) =
                self.internal_expression_evaluator(expression, encoded_variables, stat_children)?
            {
                evaluator
            } else {
                let evaluator =
                    self.expression_evaluator(expression, encoded_variables, stat_children)?;
                let dataset = Rc::clone(&self.dataset);
                Rc::new(move |tuple: &InternalTuple<D::InternalTerm>| {
                    evaluator(tuple)?
                        .map(|v| dataset.internalize_expression_term(v))
                        .transpose()
                })
            };
            steps.push((position, step));
        }
        let steps = Rc::new(steps);
        let token = self.dataset.cancellation_token.clone();
        Ok(Rc::new(move |from| {
            let steps = Rc::clone(&steps);
            let token = token.clone();
            Box::new(child(from).map(move |tuple| {
                let mut tuple = tuple?;
                for (position, evaluate) in steps.iter() {
                    token.ensure_alive()?;
                    if let Some(value) = evaluate(&tuple)? {
                        tuple.set(*position, value);
                    }
                }
                Ok(tuple)
            }))
        }))
    }

    fn extend_evaluator(
        &self,
        inner: &QueryExpression,
        variable: &Variable,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;

        let position = encode_variable(encoded_variables, variable);
        if let Some(expression) =
            self.internal_expression_evaluator(expression, encoded_variables, stat_children)?
        {
            return Ok(Rc::new(move |from| {
                let expression = Rc::clone(&expression);
                Box::new(child(from).map(move |tuple| {
                    let mut tuple = tuple?;
                    if let Some(value) = expression(&tuple)? {
                        tuple.set(position, value);
                    }
                    Ok(tuple)
                }))
            }));
        }

        let expression = self.expression_evaluator(expression, encoded_variables, stat_children)?;
        let dataset = Rc::clone(&self.dataset);
        Ok(Rc::new(move |from| {
            let expression = Rc::clone(&expression);
            let dataset = Rc::clone(&dataset);
            Box::new(child(from).map(move |tuple| {
                let mut tuple = tuple?;
                if let Some(value) = expression(&tuple)? {
                    tuple.set(position, dataset.internalize_expression_term(value)?);
                }
                Ok(tuple)
            }))
        }))
    }

    fn order_by_evaluator(
        &self,
        inner: &QueryExpression,
        expression: &[OrderExpression],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
        needed: Option<usize>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        let sort = self.sort_evaluator(expression, encoded_variables, stat_children)?;
        Ok(Rc::new(move |from| {
            let graph_name = from.graph_name.clone();
            let needed = needed.filter(|_| from.values().is_empty());
            sort(graph_name, needed, child(from))
        }))
    }

    fn sort_evaluator(
        &self,
        expression: &[OrderExpression],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        impl Fn(
            Option<D::InternalTerm>,
            Option<usize>,
            InternalTuplesIterator<'a, D::InternalTerm>,
        ) -> InternalTuplesIterator<'a, D::InternalTerm>
        + use<'a, D>,
        QueryEvaluationError,
    > {
        let (expressions, is_asc) = expression
            .iter()
            .map(|comp| {
                Ok(match comp {
                    OrderExpression::Asc(expression) => (
                        self.expression_evaluator(expression, encoded_variables, stat_children)?,
                        true,
                    ),
                    OrderExpression::Desc(expression) => (
                        self.expression_evaluator(expression, encoded_variables, stat_children)?,
                        false,
                    ),
                })
            })
            .collect::<Result<(Vec<_>, Vec<_>), QueryEvaluationError>>()?;
        let limits = self.dataset.limits.clone();
        Ok(
            move |graph_name: Option<D::InternalTerm>,
                  needed,
                  mut solutions: InternalTuplesIterator<'a, D::InternalTerm>|
                  -> InternalTuplesIterator<'a, D::InternalTerm> {
                let mut sorter = Sorter::new(needed, &limits);
                let result = solutions.try_for_each(|tuple| {
                    let tuple = tuple?;
                    // A sort expression may itself establish the solution's labels.
                    let terms = expressions
                        .iter()
                        .map(|expr| expr(&tuple))
                        .collect::<Result<Vec<_>, _>>()?;
                    sorter.push(&tuple.inner, tuple.blank_nodes, |key| {
                        for (asc, term) in is_asc.iter().zip(&terms) {
                            let start = key.len();
                            write_sort_key(term.as_ref(), key);
                            if !asc {
                                for byte in &mut key[start..] {
                                    *byte = !*byte;
                                }
                            }
                        }
                        Ok(())
                    })
                });
                if let Err(error) = result {
                    return error_before_drop(error, (sorter, solutions));
                }
                Box::new(sorter.finish().map(move |row| {
                    let (inner, blank_nodes) = row?;
                    Ok(InternalTuple {
                        inner,
                        blank_nodes,
                        graph_name: graph_name.clone(),
                    })
                }))
            },
        )
    }

    fn distinct_evaluator(
        &self,
        inner: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        let dataset = Rc::clone(&self.dataset);
        let order = counting::order(inner, &self.custom_functions);
        let terms =
            counting::DifferentTerms::new(inner, order.is_some(), encoded_variables, &dataset)?;
        let sort = order
            .map(|order| self.sort_evaluator(order, encoded_variables, stat_children))
            .transpose()?;
        Ok(Rc::new(move |from| {
            if let Some(terms) = terms.as_ref().and_then(|t| t.evaluate(&from, &dataset)) {
                return if let Some(sort) = &sort {
                    sort(from.graph_name, None, terms)
                } else {
                    terms
                };
            }
            let mut seen = RowSet::new(&dataset.limits);
            Box::new(child(from).filter_map(move |tuple| {
                let tuple = match tuple {
                    Ok(tuple) => tuple,
                    Err(e) => return Some(Err(e)),
                };
                match seen.insert(0, tuple.values()) {
                    Ok((_, true)) => Some(Ok(tuple)),
                    Ok((_, false)) => None,
                    Err(error) => Some(Err(error)),
                }
            }))
        }))
    }

    fn reduced_evaluator(
        &self,
        inner: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        Ok(Rc::new(move |from| {
            Box::new(ConsecutiveDeduplication {
                inner: child(from),
                current: None,
            })
        }))
    }

    fn slice_evaluator(
        &self,
        inner: &QueryExpression,
        offset: u64,
        limit: Option<u64>,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let needed = limit
            .and_then(|v| offset.checked_add(v))
            .and_then(|v| usize::try_from(v).ok());
        let (child, child_stats) =
            self.first_solutions_evaluator(inner, encoded_variables, needed, None);
        stat_children.push(child_stats);
        let mut child = child?;
        if offset > 0 {
            child = Rc::new(move |from| {
                // OFFSET counts solutions, not errors. Keep the full u64
                // counter even on 32-bit Wasm.
                let mut remaining = offset;
                Box::new(child(from).filter(move |tuple| {
                    if remaining == 0 || tuple.is_err() {
                        return true;
                    }
                    remaining -= 1;
                    false
                }))
            });
        }
        if let Some(limit) = limit {
            child = Rc::new(move |from| {
                let mut remaining = limit;
                let mut results = child(from);
                Box::new(from_fn(move || {
                    remaining = remaining.checked_sub(1)?;
                    results.next()
                }))
            });
        }
        Ok(child)
    }

    fn project_evaluator(
        &self,
        inner: &QueryExpression,
        variables: &[Variable],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
        needed: Option<usize>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let mut inner_encoded_variables = variables.to_vec();
        let (child, child_stats) =
            self.first_solutions_evaluator(inner, &mut inner_encoded_variables, needed, None);
        stat_children.push(child_stats);
        let child = child?;
        let mapping = variables
            .iter()
            .enumerate()
            .map(|(new_variable, variable)| {
                (new_variable, encode_variable(encoded_variables, variable))
            })
            .collect::<Rc<[(usize, usize)]>>();
        Ok(Rc::new(move |from| {
            let mapping = Rc::clone(&mapping);
            let mut input_tuple = InternalTuple::with_capacity(mapping.len());
            for (input_key, output_key) in &*mapping {
                if let Some(value) = from.get(*output_key) {
                    input_tuple.set(*input_key, value.clone());
                }
            }
            input_tuple.graph_name.clone_from(&from.graph_name);
            Box::new(child(input_tuple).filter_map(move |tuple| {
                match tuple {
                    Ok(tuple) => {
                        let mut output_tuple = from.clone();
                        for (input_key, output_key) in &*mapping {
                            if let Some(value) = tuple.get(*input_key) {
                                if let Some(existing_value) = output_tuple.get(*output_key) {
                                    if existing_value != value {
                                        return None; // Conflict
                                    }
                                } else {
                                    output_tuple.set(*output_key, value.clone());
                                }
                            }
                        }
                        Some(Ok(output_tuple))
                    }
                    Err(e) => Some(Err(e)),
                }
            }))
        }))
    }

    fn group_evaluator(
        &self,
        inner: &QueryExpression,
        aggregates: &[(Variable, AggregateExpression)],
        variables: &[Variable],
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let (child, child_stats) = self.query_expression_evaluator(inner, encoded_variables);
        stat_children.push(child_stats);
        let child = child?;
        let key_variables = variables
            .iter()
            .map(|k| encode_variable(encoded_variables, k))
            .collect::<Rc<[_]>>();
        let accumulator_builders = aggregates
            .iter()
            .map(|(_, aggregate)| {
                self.accumulator_builder(aggregate, encoded_variables, stat_children)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let accumulator_variables = aggregates
            .iter()
            .map(|(variable, _)| encode_variable(encoded_variables, variable))
            .collect::<Vec<_>>();
        let dataset = Rc::clone(&self.dataset);
        let has_custom_aggregate = aggregates.iter().any(|(_, aggregate)| {
            matches!(aggregate, AggregateExpression::FunctionCall { name, .. }
                if self.custom_aggregate_functions.contains_key(name))
        });
        let counts = if has_custom_aggregate {
            None
        } else {
            counting::CountedGroups::new(inner, variables, aggregates, encoded_variables, &dataset)?
        };
        Ok(Rc::new(move |from| {
            if let Some(counted) = counts.as_ref().and_then(|c| c.evaluate(&from, &dataset)) {
                return counted;
            }
            let key_variables = Rc::clone(&key_variables);
            let mut groups = RowSet::new(&dataset.limits);
            let mut accumulators = accumulator_builders
                .iter()
                .map(|make| make(&dataset.limits))
                .collect::<Vec<_>>();
            let mut solutions = child(from.clone());
            let result = (|| {
                if key_variables.is_empty() {
                    groups.insert(0, &[])?;
                    for accumulator in &mut accumulators {
                        accumulator.add_group()?;
                    }
                }
                let mut key = Vec::with_capacity(key_variables.len());
                for tuple in &mut solutions {
                    let tuple = tuple?;
                    dataset.limits.ensure_alive()?;
                    let group = if key_variables.is_empty() {
                        0
                    } else {
                        key.clear();
                        key.extend(key_variables.iter().map(|v| tuple.get(*v).cloned()));
                        let (group, new) = groups.insert(0, &key)?;
                        if new {
                            for accumulator in &mut accumulators {
                                accumulator.add_group()?;
                            }
                        }
                        group
                    };
                    for accumulator in &mut accumulators {
                        accumulator.accumulate(group, &tuple)?;
                    }
                }
                Ok(())
            })();
            if let Err(error) = result {
                return error_before_drop(error, (groups, accumulators, solutions));
            }
            let accumulator_variables = accumulator_variables.clone();
            let dataset = Rc::clone(&dataset);
            Box::new((0..groups.len()).map(move |group| {
                dataset.limits.ensure_alive()?;
                // Keep bindings supplied by the enclosing loop, including the active graph.
                let mut result = from.clone();
                for (variable, value) in key_variables.iter().zip(groups.get(group)) {
                    if let Some(value) = value {
                        result.set(*variable, value.clone());
                    }
                }
                for (accumulator, variable) in accumulators.iter_mut().zip(&accumulator_variables) {
                    let value = accumulator.finish(group);
                    dataset.limits.ensure_alive()?;
                    if let Some(value) = value {
                        result.set(*variable, dataset.internalize_expression_term(value)?);
                    }
                }
                Ok(result)
            }))
        }))
    }

    fn service_evaluator(
        &self,
        name: &NamedNodePattern,
        inner: &QueryExpression,
        silent: bool,
        encoded_variables: &mut Vec<Variable>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        let service_name =
            TupleSelector::from_named_node_pattern(name, encoded_variables, &self.dataset)?;
        inner.lookup_used_variables(&mut |v| {
            encode_variable(encoded_variables, v);
        }); // We fill "encoded_variables"
        let query_expression = spargebra::algebra::QueryExpression::from(inner);
        let variables = Rc::from(encoded_variables.as_slice());
        let eval = self.clone();
        Ok(Rc::new(move |from| {
            match eval.evaluate_service(
                &service_name,
                &query_expression,
                Rc::clone(&variables),
                &from,
            ) {
                Ok(result) => Box::new(result.filter_map(move |binding| {
                    binding
                        // Keep the local graph, not the graph of a remote binding.
                        .map(|binding| from.combine_with(&binding))
                        .transpose()
                })),
                Err(e) => {
                    if silent && e.can_be_silent() {
                        Box::new(once(Ok(from)))
                    } else {
                        Box::new(once(Err(e)))
                    }
                }
            }
        }))
    }

    fn evaluate_service(
        &self,
        service_name: &TupleSelector<D::InternalTerm>,
        query_expression: &spargebra::algebra::QueryExpression,
        variables: Rc<[Variable]>,
        from: &InternalTuple<D::InternalTerm>,
    ) -> Result<InternalTuplesIterator<'a, D::InternalTerm>, QueryEvaluationError> {
        let service_name = service_name
            .get_pattern_value(
                from,
                #[cfg(feature = "sparql-12")]
                &self.dataset,
            )?
            .ok_or(QueryEvaluationError::UnboundService)?;
        let service_name = match self.dataset.externalize_term(service_name)? {
            Term::NamedNode(service_name) => service_name,
            term => return Err(QueryEvaluationError::InvalidServiceName(term)),
        };
        let iter =
            self.service_handler
                .handle(&service_name, query_expression, self.base_iri.as_ref())?;
        Ok(self.encode_bindings(variables, iter))
    }

    fn accumulator_builder(
        &self,
        expression: &AggregateExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<AggregateBuilder<'a, D::InternalTerm>, QueryEvaluationError> {
        match expression {
            AggregateExpression::CountSolutions { distinct } => {
                Ok(aggregate::count_solutions(*distinct))
            }
            AggregateExpression::FunctionCall {
                name,
                distinct,
                expr,
                scalarvals,
            } => {
                let custom = self.custom_aggregate_functions.get(name);
                if custom.is_none()
                    && *name == sparql::AGG_COUNT
                    && let Some(evaluator) =
                        self.internal_expression_evaluator(expr, encoded_variables, stat_children)?
                {
                    return Ok(aggregate::count(evaluator, |_| 0, *distinct));
                }
                let evaluator =
                    self.expression_evaluator(expr, encoded_variables, stat_children)?;
                Ok(if let Some(function) = custom {
                    let function = Arc::clone(function);
                    aggregate::accumulate(evaluator, *distinct, move || {
                        CustomAccumulator(function())
                    })
                } else if *name == sparql::AGG_COUNT {
                    aggregate::count(evaluator, aggregate::text_size, *distinct)
                } else if *name == sparql::AGG_SAMPLE {
                    aggregate::sample(evaluator)
                } else if *name == sparql::AGG_SUM {
                    aggregate::accumulate(evaluator, *distinct, SumAccumulator::default)
                } else if *name == sparql::AGG_MIN {
                    aggregate::accumulate(evaluator, *distinct, MinAccumulator::default)
                } else if *name == sparql::AGG_MAX {
                    aggregate::accumulate(evaluator, *distinct, MaxAccumulator::default)
                } else if *name == sparql::AGG_AVG {
                    aggregate::accumulate(evaluator, *distinct, AvgAccumulator::default)
                } else if *name == sparql::AGG_GROUP_CONCAT {
                    let separator = scalarvals
                        .get("separator")
                        .cloned()
                        .unwrap_or_else(|| OxString::new(" "));
                    let limits = self.dataset.limits.clone();
                    aggregate::accumulate(evaluator, *distinct, move || {
                        GroupConcatAccumulator::new(separator.clone(), &limits)
                    })
                } else {
                    return Err(QueryEvaluationError::UnsupportedFunction(name.clone()));
                })
            }
        }
    }

    /// Evaluates an expression and returns an internal term
    ///
    /// Returns None if building such expression implies to convert back to an internal term at the end.
    fn internal_expression_evaluator(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        Option<
            ExpressionEvaluator<
                'a,
                InternalTuple<D::InternalTerm>,
                D::InternalTerm,
                QueryEvaluationError,
            >,
        >,
        QueryEvaluationError,
    > {
        Ok(try_build_internal_expression_evaluator(
            expression,
            &mut ExpressionContext {
                evaluator: self,
                encoded_variables,
                stat_children,
            },
        )?)
    }

    /// Evaluate an expression and return its effective boolean value
    pub(crate) fn effective_boolean_value_expression_evaluator(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, bool, QueryEvaluationError>,
        QueryEvaluationError,
    > {
        // TODO: avoid dyn?
        if let Some(eval) =
            self.internal_expression_evaluator(expression, encoded_variables, stat_children)?
        {
            let dataset = Rc::clone(&self.dataset);
            return Ok(Rc::new(move |tuple| {
                let Some(term) = eval(tuple)? else {
                    return Ok(None);
                };
                dataset.internal_term_effective_boolean_value(term)
            }));
        }
        let eval = self.expression_evaluator(expression, encoded_variables, stat_children)?;
        Ok(Rc::new(move |tuple| {
            Ok(eval(tuple)?.and_then(|term| term.effective_boolean_value()))
        }))
    }

    /// Evaluate an expression and return an explicit ExpressionTerm
    pub(crate) fn expression_evaluator(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        ExpressionEvaluator<
            'a,
            InternalTuple<D::InternalTerm>,
            ExpressionTerm,
            QueryEvaluationError,
        >,
        QueryEvaluationError,
    > {
        Ok(build_expression_evaluator(
            expression,
            &mut ExpressionContext {
                evaluator: self,
                encoded_variables,
                stat_children,
            },
        )?)
    }

    fn encode_term(&self, term: impl Into<Term>) -> Result<D::InternalTerm, QueryEvaluationError> {
        self.dataset.internalize_term(term.into())
    }

    #[cfg(feature = "sparql-12")]
    fn encode_triple(
        &self,
        triple: &GroundTriple,
    ) -> Result<D::InternalTerm, QueryEvaluationError> {
        self.dataset.internalize_expression_term(
            ExpressionTriple::from(Triple::from(triple.clone())).into(),
        )
    }

    /// `distinct` is set when only the existence of a solution matters, to avoid computing useless duplicates.
    fn encode_property_path(
        &self,
        path: &PropertyPathExpression,
        distinct: bool,
    ) -> Result<Rc<PropertyPath<D::InternalTerm>>, QueryEvaluationError> {
        Ok(Rc::new(match path {
            PropertyPathExpression::Link(node) => {
                PropertyPath::Path(self.encode_term(node.clone())?)
            }
            PropertyPathExpression::Inv(p) => {
                PropertyPath::Reverse(self.encode_property_path(p, distinct)?)
            }
            PropertyPathExpression::Seq(a, b) => PropertyPath::Sequence(
                self.encode_property_path(a, distinct)?,
                self.encode_property_path(b, distinct)?,
            ),
            PropertyPathExpression::Alt(a, b) => {
                let path = PropertyPath::Alternative(
                    self.encode_property_path(a, distinct)?,
                    self.encode_property_path(b, distinct)?,
                );
                if distinct {
                    PropertyPath::Distinct(Rc::new(path))
                } else {
                    path
                }
            }
            PropertyPathExpression::ZeroOrMorePath(p) => {
                PropertyPath::ZeroOrMore(self.encode_property_path(p, true)?)
            }
            PropertyPathExpression::OneOrMorePath(p) => {
                PropertyPath::OneOrMore(self.encode_property_path(p, true)?)
            }
            PropertyPathExpression::ZeroOrOnePath(p) => {
                PropertyPath::ZeroOrOne(self.encode_property_path(p, true)?)
            }
            PropertyPathExpression::Nps(ps) => {
                // Two triples with different predicates give a single solution
                PropertyPath::Distinct(Rc::new(PropertyPath::NegatedPropertySet(
                    ps.iter()
                        .map(|p| self.encode_term(p.clone()))
                        .collect::<Result<Rc<[_]>, _>>()?,
                )))
            }
        }))
    }

    /// Used to encode results from a BindingIterator into an InternalTuplesIterator. This happens when SERVICE clauses are evaluated
    fn encode_bindings(
        &self,
        variables: Rc<[Variable]>,
        iter: QuerySolutionIter<'a>,
    ) -> InternalTuplesIterator<'a, D::InternalTerm> {
        let dataset = Rc::clone(&self.dataset);
        Box::new(iter.map(move |solution| {
            dataset.cancellation_token.ensure_alive()?;
            let mut encoded_terms = InternalTuple::with_capacity(variables.len());
            for (variable, term) in &solution? {
                put_variable_value(
                    variable,
                    &variables,
                    dataset.internalize_term(term.clone())?,
                    &mut encoded_terms,
                );
            }
            Ok(encoded_terms)
        }))
    }
}

impl<'a, D: QueryableDataset<'a>> Clone for SimpleEvaluator<'a, D> {
    fn clone(&self) -> Self {
        Self {
            dataset: Rc::clone(&self.dataset),
            base_iri: self.base_iri.clone(),
            now: self.now,
            service_handler: Rc::clone(&self.service_handler),
            custom_functions: Rc::clone(&self.custom_functions),
            custom_aggregate_functions: Rc::clone(&self.custom_aggregate_functions),
            run_stats: self.run_stats,
            explain: self.explain,
        }
    }
}

struct ExpressionContext<'a, E> {
    evaluator: &'a E,
    encoded_variables: &'a mut Vec<Variable>,
    stat_children: &'a mut Vec<Rc<EvalNodeWithStats>>,
}

impl<'a, D: QueryableDataset<'a>> ExpressionEvaluatorContext<'a>
    for ExpressionContext<'_, SimpleEvaluator<'a, D>>
{
    type Tuple = InternalTuple<D::InternalTerm>;

    fn blank_nodes(tuple: &Self::Tuple) -> &BlankNodeScope {
        &tuple.blank_nodes
    }
    type Term = D::InternalTerm;
    type Error = QueryEvaluationError;

    fn build_variable_lookup(
        &mut self,
        variable: &Variable,
    ) -> impl Fn(&InternalTuple<D::InternalTerm>) -> Option<D::InternalTerm> + 'a {
        let variable = encode_variable(self.encoded_variables, variable);
        move |tuple| tuple.get(variable).cloned()
    }

    fn build_is_variable_bound(
        &mut self,
        variable: &Variable,
    ) -> impl Fn(&InternalTuple<D::InternalTerm>) -> bool + 'a {
        let variable = encode_variable(self.encoded_variables, variable);
        move |tuple| tuple.contains(variable)
    }

    fn build_exists(
        &mut self,
        plan: &QueryExpression,
    ) -> Result<
        impl Fn(&InternalTuple<D::InternalTerm>) -> Result<bool, Self::Error> + 'a,
        QueryEvaluationError,
    > {
        let (eval, stats) = self
            .evaluator
            .query_expression_evaluator(plan, self.encoded_variables);
        self.stat_children.push(stats);
        let eval = eval?;
        Ok(move |tuple: &InternalTuple<D::InternalTerm>| {
            Ok(eval(tuple.clone()).next().transpose()?.is_some())
        })
    }

    fn internalize_named_node(
        &mut self,
        term: &NamedNode,
    ) -> Result<Self::Term, QueryEvaluationError> {
        self.evaluator.encode_term(term.clone())
    }

    fn internalize_literal(&mut self, term: &Literal) -> Result<Self::Term, QueryEvaluationError> {
        self.evaluator.encode_term(term.clone())
    }

    fn build_internalize_expression_term(
        &mut self,
    ) -> impl Fn(ExpressionTerm) -> Result<Self::Term, Self::Error> + 'a {
        let dataset = Rc::clone(&self.evaluator.dataset);
        move |t| dataset.internalize_expression_term(t)
    }

    fn build_externalize_expression_term(
        &mut self,
    ) -> impl Fn(Self::Term) -> Result<ExpressionTerm, Self::Error> + 'a {
        let dataset = Rc::clone(&self.evaluator.dataset);
        move |t| dataset.externalize_expression_term(t)
    }

    fn build_externalize_term(&mut self) -> impl Fn(Self::Term) -> Result<Term, Self::Error> + 'a {
        let dataset = Rc::clone(&self.evaluator.dataset);
        move |t| dataset.externalize_term(t)
    }

    fn build_function_context(
        &mut self,
    ) -> impl Fn(&Self::Tuple) -> Result<FunctionContext, Self::Error> + 'a {
        let dataset = Rc::clone(&self.evaluator.dataset);
        let now = self.evaluator.now;
        move |tuple| {
            dataset.cancellation_token.ensure_alive()?;
            let active_graph = if let Some(name) = &tuple.graph_name {
                NamedOrBlankNode::try_from(dataset.externalize_term(name.clone())?)
                    .map_err(|error| QueryEvaluationError::Dataset(Box::new(error)))?
                    .into()
            } else {
                GraphName::DefaultGraph
            };
            Ok(FunctionContext {
                active_graph,
                now,
                cancellation_token: dataset.cancellation_token.clone(),
            })
        }
    }

    fn now(&mut self) -> DateTime {
        self.evaluator.now
    }

    fn base_iri(&mut self) -> Option<Iri<OxString>> {
        self.evaluator.base_iri.clone()
    }

    fn custom_functions(&mut self) -> &CustomFunctionRegistry {
        &self.evaluator.custom_functions
    }
}

fn decode_bindings<'a, D: QueryableDataset<'a>>(
    dataset: Rc<EvalDataset<'a, D>>,
    iter: InternalTuplesIterator<'a, D::InternalTerm>,
    variables: Arc<[Variable]>,
) -> QuerySolutionIter<'a> {
    let tuple_size = variables.len();
    QuerySolutionIter::from_cells(
        variables,
        dataset.cancellation_token.clone(),
        Box::new(iter.map(move |values| {
            let mut result = vec![None; tuple_size];
            for (i, value) in values?.into_iter().enumerate() {
                if let Some(term) = value {
                    dataset.cancellation_token.ensure_alive()?;
                    result[i] = Some(
                        dataset
                            .dataset
                            .externalize_solution_term(term)
                            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))?,
                    );
                }
            }
            dataset.cancellation_token.ensure_alive()?;
            Ok(result)
        })),
    )
}

fn encode_initial_bindings<'a, D: QueryableDataset<'a>>(
    dataset: &EvalDataset<'a, D>,
    variables: &[Variable],
    values: impl IntoIterator<Item = (Variable, Term)>,
) -> Result<InternalTuple<D::InternalTerm>, QueryEvaluationError> {
    let mut encoded_terms = InternalTuple::with_capacity(variables.len());
    for (variable, term) in values {
        if !put_variable_value(
            &variable,
            variables,
            dataset.internalize_term(term)?,
            &mut encoded_terms,
        ) {
            return Err(QueryEvaluationError::NotExistingSubstitutedVariable(
                variable,
            ));
        }
    }
    Ok(encoded_terms)
}

fn put_variable_value<T: Clone>(
    selector: &Variable,
    variables: &[Variable],
    value: T,
    tuple: &mut InternalTuple<T>,
) -> bool {
    for (i, v) in variables.iter().enumerate() {
        if selector == v {
            tuple.set(i, value);
            return true;
        }
    }
    false
}

struct CustomAccumulator(Box<dyn AggregateFunctionAccumulator>);
impl Accumulator for CustomAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        self.0.accumulate(element);
        Ok(())
    }
    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.0.finish()
    }
}

struct SumAccumulator {
    sum: Option<ExpressionTerm>,
}

impl Default for SumAccumulator {
    fn default() -> Self {
        Self {
            sum: Some(ExpressionTerm::IntegerLiteral(Integer::default())),
        }
    }
}

impl Accumulator for SumAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        let Some(sum) = self.sum.take() else {
            return Ok(());
        };
        self.sum = if let Some(operands) = NumericBinaryOperands::new(sum, element) {
            // TODO: unify with addition?
            match operands {
                NumericBinaryOperands::Float(v1, v2) => Some(ExpressionTerm::FloatLiteral(v1 + v2)),
                NumericBinaryOperands::Double(v1, v2) => {
                    Some(ExpressionTerm::DoubleLiteral(v1 + v2))
                }
                NumericBinaryOperands::Integer(v1, v2) => {
                    v1.checked_add(v2).map(ExpressionTerm::IntegerLiteral)
                }
                NumericBinaryOperands::Decimal(v1, v2) => {
                    v1.checked_add(v2).map(ExpressionTerm::DecimalLiteral)
                }
                #[cfg(feature = "sep-0002")]
                _ => None,
            }
        } else {
            None
        };
        Ok(())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.sum.take()
    }
}

#[derive(Default)]
struct AvgAccumulator {
    sum: SumAccumulator,
    count: i64,
}

impl Accumulator for AvgAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        self.sum.accumulate(element)?;
        self.count += 1;
        Ok(())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        let sum = self.sum.finish()?;
        if self.count == 0 {
            return Some(ExpressionTerm::IntegerLiteral(0.into()));
        }
        // TODO: duration?
        let count = Integer::from(self.count);
        match sum {
            ExpressionTerm::FloatLiteral(sum) => {
                Some(ExpressionTerm::FloatLiteral(sum / Float::from(count)))
            }
            ExpressionTerm::DoubleLiteral(sum) => {
                Some(ExpressionTerm::DoubleLiteral(sum / Double::from(count)))
            }
            ExpressionTerm::IntegerLiteral(sum) => Some(ExpressionTerm::DecimalLiteral(
                Decimal::from(sum).checked_div(count)?,
            )),
            ExpressionTerm::DecimalLiteral(sum) => {
                Some(ExpressionTerm::DecimalLiteral(sum.checked_div(count)?))
            }
            _ => None,
        }
    }
}

#[derive(Default)]
struct MinAccumulator {
    min: Option<ExpressionTerm>,
}

impl Accumulator for MinAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        if self
            .min
            .as_ref()
            .is_none_or(|current| cmp_terms(Some(&element), Some(current)) == Ordering::Less)
        {
            self.min = Some(element);
        }
        Ok(())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.min.take()
    }
    fn text_size(&self) -> usize {
        self.min.as_ref().map_or(0, aggregate::text_size)
    }
}

#[derive(Default)]
struct MaxAccumulator {
    max: Option<ExpressionTerm>,
}

impl Accumulator for MaxAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        if self
            .max
            .as_ref()
            .is_none_or(|current| cmp_terms(Some(&element), Some(current)) == Ordering::Greater)
        {
            self.max = Some(element);
        }
        Ok(())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.max.take()
    }
    fn text_size(&self) -> usize {
        self.max.as_ref().map_or(0, aggregate::text_size)
    }
}

struct GroupConcatAccumulator {
    blocks: Vec<String>,
    valid: bool,
    separator: OxString,
    memory: crate::limits::UsedMemory,
}

impl GroupConcatAccumulator {
    fn new(separator: OxString, limits: &Limits) -> Self {
        Self {
            blocks: Vec::new(),
            valid: true,
            separator,
            memory: crate::limits::UsedMemory::new(limits),
        }
    }

    fn append(&mut self, mut text: &str) -> Result<(), QueryEvaluationError> {
        while !text.is_empty() {
            self.memory.ensure_alive()?;
            let Some(block) = self.blocks.last_mut() else {
                return Ok(());
            };
            let n = text.floor_char_boundary(crate::text::BLOCK - block.len());
            if n == 0 {
                let capacity = self.blocks.capacity();
                self.blocks.push(String::new());
                self.memory.add_growth(&self.blocks, capacity)?;
                continue;
            }
            let old = block.capacity();
            block.push_str(&text[..n]);
            self.memory.change(old, block.capacity())?;
            text = &text[n..];
        }
        Ok(())
    }
}

impl Accumulator for GroupConcatAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError> {
        if !self.valid {
            return Ok(());
        }
        let value = match element {
            ExpressionTerm::StringLiteral(value) => value,
            ExpressionTerm::LangStringLiteral { value, .. } => value,
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::DirLangStringLiteral { value, .. } => value,
            _ => {
                self.valid = false;
                return Ok(());
            }
        };
        if self.blocks.is_empty() {
            self.blocks.push(String::new());
            self.memory.add_growth(&self.blocks, 0)?;
        } else {
            self.append(&self.separator.clone())?;
        }
        self.append(&value)?;
        Ok(())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        if !self.valid {
            return None;
        }
        let result = if self.blocks.len() <= 1 {
            self.blocks.pop().unwrap_or_default()
        } else {
            let mut result = crate::text::buffer(self.blocks.iter().map(String::len).sum());
            for block in &self.blocks {
                self.memory.ensure_alive().ok()?;
                result.push_str(block);
            }
            result
        };
        Some(ExpressionTerm::StringLiteral(result.into()))
    }
}

fn encode_variable(variables: &mut Vec<Variable>, variable: &Variable) -> usize {
    if let Some(key) = slice_key(variables, variable) {
        key
    } else {
        variables.push(variable.clone());
        variables.len() - 1
    }
}

fn bnode_key(blank_nodes: &mut Vec<BlankNode>, blank_node: &BlankNode) -> usize {
    if let Some(key) = slice_key(blank_nodes, blank_node) {
        key
    } else {
        blank_nodes.push(blank_node.clone());
        blank_nodes.len() - 1
    }
}

fn slice_key<T: Eq>(slice: &[T], element: &T) -> Option<usize> {
    for (i, item) in slice.iter().enumerate() {
        if item == element {
            return Some(i);
        }
    }
    None
}

/// Comparison for ordering
///
/// Must be a super order of the one used for the <= operator
pub(crate) fn cmp_terms(a: Option<&ExpressionTerm>, b: Option<&ExpressionTerm>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => match a {
            ExpressionTerm::BlankNode(a) => match b {
                ExpressionTerm::BlankNode(b) => a.as_str().cmp(b.as_str()),
                _ => Ordering::Less,
            },
            ExpressionTerm::NamedNode(a) => match b {
                ExpressionTerm::BlankNode(_) => Ordering::Greater,
                ExpressionTerm::NamedNode(b) => a.as_str().cmp(b.as_str()),
                _ => Ordering::Less,
            },
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::Triple(a) => match b {
                ExpressionTerm::Triple(b) => cmp_triples(a, b),
                _ => Ordering::Greater,
            },
            _ => match b {
                ExpressionTerm::NamedNode(_) | ExpressionTerm::BlankNode(_) => Ordering::Greater,
                #[cfg(feature = "sparql-12")]
                ExpressionTerm::Triple(_) => Ordering::Less,
                _ => LiteralSortKey::new(a).cmp(&LiteralSortKey::new(b)),
            },
        },
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

// Each literal belongs to a fixed group. Comparing by value within a group and
// by group between them keeps the order transitive.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LiteralSortKey<'a> {
    Numeric(NumericSortKey),
    Calendar(NamedNode, i128, bool),
    #[cfg(feature = "sep-0002")]
    Duration(i128, Decimal),
    Lexical(&'a str, NamedNode, Option<&'a str>, Option<&'static str>),
}

impl<'a> LiteralSortKey<'a> {
    pub(crate) fn new(term: &'a ExpressionTerm) -> Self {
        match term {
            ExpressionTerm::IntegerLiteral(value) => {
                Self::Numeric(NumericSortKey::Decimal((*value).into()))
            }
            ExpressionTerm::DecimalLiteral(value) => Self::Numeric(NumericSortKey::Decimal(*value)),
            ExpressionTerm::FloatLiteral(value) => {
                Self::Numeric(NumericSortKey::Double((*value).into()))
            }
            ExpressionTerm::DoubleLiteral(value) => Self::Numeric(NumericSortKey::Double(*value)),
            ExpressionTerm::BooleanLiteral(value) => {
                Self::Numeric(NumericSortKey::Decimal((*value).into()))
            }
            ExpressionTerm::DateTimeLiteral(value) => {
                Self::calendar(xsd::DATE_TIME, value.to_be_bytes())
            }
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::DateLiteral(value) => Self::calendar(xsd::DATE, value.to_be_bytes()),
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::TimeLiteral(value) => Self::calendar(xsd::TIME, value.to_be_bytes()),
            #[cfg(feature = "calendar-ext")]
            ExpressionTerm::GYearLiteral(value) => Self::calendar(xsd::G_YEAR, value.to_be_bytes()),
            #[cfg(feature = "calendar-ext")]
            ExpressionTerm::GYearMonthLiteral(value) => {
                Self::calendar(xsd::G_YEAR_MONTH, value.to_be_bytes())
            }
            #[cfg(feature = "calendar-ext")]
            ExpressionTerm::GMonthLiteral(value) => {
                Self::calendar(xsd::G_MONTH, value.to_be_bytes())
            }
            #[cfg(feature = "calendar-ext")]
            ExpressionTerm::GMonthDayLiteral(value) => {
                Self::calendar(xsd::G_MONTH_DAY, value.to_be_bytes())
            }
            #[cfg(feature = "calendar-ext")]
            ExpressionTerm::GDayLiteral(value) => Self::calendar(xsd::G_DAY, value.to_be_bytes()),
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::DurationLiteral(value) => Self::duration(*value),
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::YearMonthDurationLiteral(value) => Self::duration((*value).into()),
            #[cfg(feature = "sep-0002")]
            ExpressionTerm::DayTimeDurationLiteral(value) => Self::duration((*value).into()),
            ExpressionTerm::StringLiteral(value) => Self::Lexical(value, xsd::STRING, None, None),
            ExpressionTerm::LangStringLiteral { value, language } => {
                Self::Lexical(value, rdf::LANG_STRING, Some(language), None)
            }
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::DirLangStringLiteral {
                value,
                language,
                direction,
            } => Self::Lexical(
                value,
                rdf::DIR_LANG_STRING,
                Some(language),
                Some(match direction {
                    BaseDirection::Ltr => "ltr",
                    BaseDirection::Rtl => "rtl",
                }),
            ),
            ExpressionTerm::OtherTypedLiteral { value, datatype } => {
                Self::Lexical(value, datatype.clone(), None, None)
            }
            ExpressionTerm::BlankNode(_) | ExpressionTerm::NamedNode(_) => {
                unreachable!("expected a literal")
            }
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::Triple(_) => unreachable!("expected a literal"),
        }
    }

    fn calendar(datatype: NamedNode, bytes: [u8; 18]) -> Self {
        // The encoded timestamp is UTC-normalized when a timezone is present.
        // Use UTC for ordering unzoned values, breaking ties by timezone presence.
        let (timestamp, timezone) = bytes.split_first_chunk::<16>().unwrap();
        Self::Calendar(
            datatype,
            i128::from_be_bytes(*timestamp),
            timezone != i16::MIN.to_be_bytes(),
        )
    }

    #[cfg(feature = "sep-0002")]
    fn duration(duration: Duration) -> Self {
        const MONTHS_PER_CYCLE: i64 = 400 * 12;
        const DAYS_PER_CYCLE: i128 = 146_097;
        const SECONDS_PER_DAY: i64 = 86_400;
        // Measure months from a fixed calendar date. A Gregorian cycle has an exact
        // length, so only the remaining months need date arithmetic.
        let reference = DateTime::from_be_bytes([0; 18]); // 0001-01-01T00:00:00Z
        let months = duration.years() * 12 + duration.months();
        let cycles = i128::from(months.div_euclid(MONTHS_PER_CYCLE));
        let remaining_months = YearMonthDuration::new(months.rem_euclid(MONTHS_PER_CYCLE));
        let remaining_days = reference
            .checked_add_year_month_duration(remaining_months)
            .unwrap()
            .checked_sub(reference)
            .unwrap()
            .days();
        let seconds = duration
            .seconds()
            .checked_add(duration.hours() * 3600 + duration.minutes() * 60)
            .unwrap();

        // Keep the seconds within a day nonnegative so the tuple sorts chronologically.
        Self::Duration(
            cycles * DAYS_PER_CYCLE + i128::from(remaining_days) + i128::from(duration.days())
                - i128::from(seconds.is_negative()),
            seconds.checked_rem_euclid(SECONDS_PER_DAY).unwrap(),
        )
    }
}

pub(crate) enum NumericSortKey {
    Decimal(Decimal),
    Double(Double),
}

impl Ord for NumericSortKey {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Decimal(a), Self::Decimal(b)) => a.cmp(b),
            (Self::Decimal(a), Self::Double(b)) => cmp_decimal_and_double(*a, *b),
            (Self::Double(a), Self::Decimal(b)) => cmp_decimal_and_double(*b, *a).reverse(),
            (Self::Double(a), Self::Double(b)) => a
                .partial_cmp(b)
                .unwrap_or_else(|| a.is_nan().cmp(&b.is_nan())),
        }
    }
}

impl PartialOrd for NumericSortKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for NumericSortKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for NumericSortKey {}

pub(crate) fn cmp_decimal_and_double(decimal: Decimal, double: Double) -> Ordering {
    // Decimal encodes a signed integer in units of 10^-18.
    const DECIMAL_SCALE: u128 = 1_000_000_000_000_000_000;

    let double = f64::from(double);
    if double.is_nan() || double == f64::INFINITY {
        return Ordering::Less;
    }
    if double == f64::NEG_INFINITY {
        return Ordering::Greater;
    }

    let value = i128::from_be_bytes(decimal.to_be_bytes());
    let negative = value < 0;
    let double_negative = double < 0.0;
    if negative != double_negative {
        return double_negative.cmp(&negative);
    }

    // Express the double's magnitude in decimal units as scaled × 2^exponent.
    let bits = double.to_bits();
    let biased_exponent = i32::try_from((bits >> 52) & 0x7ff).unwrap();
    let fraction = bits & ((1 << 52) - 1);
    let significand = fraction | (u64::from(biased_exponent != 0) << 52);
    let scaled = u128::from(significand) * DECIMAL_SCALE;
    let magnitude = value.unsigned_abs();
    let exponent = biased_exponent.max(1) - 1023 - 52;

    // Move the power of two to the numerator where it becomes a right shift.
    // A nonzero remainder puts the shifted value above its integer quotient.
    let swapped = exponent < 0;
    let (numerator, integer) = if swapped {
        (scaled, magnitude)
    } else {
        (magnitude, scaled)
    };
    let shift = exponent.unsigned_abs();
    let quotient = numerator.checked_shr(shift).unwrap_or_default();
    let has_remainder = numerator != 0 && shift > numerator.trailing_zeros();
    let order = (quotient, has_remainder).cmp(&(integer, false));
    if swapped == negative {
        order
    } else {
        order.reverse()
    }
}

#[cfg(feature = "sparql-12")]
fn cmp_triples(a: &ExpressionTriple, b: &ExpressionTriple) -> Ordering {
    match match &a.subject {
        NamedOrBlankNode::BlankNode(a) => match &b.subject {
            NamedOrBlankNode::BlankNode(b) => a.as_str().cmp(b.as_str()),
            NamedOrBlankNode::NamedNode(_) => Ordering::Less,
        },
        NamedOrBlankNode::NamedNode(a) => match &b.subject {
            NamedOrBlankNode::BlankNode(_) => Ordering::Greater,
            NamedOrBlankNode::NamedNode(b) => a.as_str().cmp(b.as_str()),
        },
    } {
        Ordering::Equal => match a.predicate.as_str().cmp(b.predicate.as_str()) {
            Ordering::Equal => cmp_terms(Some(&a.object), Some(&b.object)),
            o => o,
        },
        o => o,
    }
}

enum TupleSelector<T> {
    Constant(T),
    Variable(usize),
    #[cfg(feature = "sparql-12")]
    TriplePattern(Rc<TripleTupleSelector<T>>),
}

impl<T> TupleSelector<T> {
    fn from_term_pattern<'a>(
        term_pattern: &TermPattern,
        variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(match term_pattern {
            TermPattern::Variable(variable) => Self::Variable(encode_variable(variables, variable)),
            TermPattern::NamedNode(term) => {
                Self::Constant(dataset.internalize_term(term.clone().into())?)
            }
            TermPattern::Literal(term) => {
                Self::Constant(dataset.internalize_term(term.clone().into())?)
            }
            #[cfg(feature = "sparql-12")]
            TermPattern::Triple(triple) => {
                match (
                    Self::from_term_pattern(&triple.subject, variables, dataset)?,
                    Self::from_named_node_pattern(&triple.predicate, variables, dataset)?,
                    Self::from_term_pattern(&triple.object, variables, dataset)?,
                ) {
                    (
                        Self::Constant(subject),
                        Self::Constant(predicate),
                        Self::Constant(object),
                    ) => Self::Constant(
                        dataset.internalize_expression_term(
                            ExpressionTriple::new(
                                dataset.externalize_expression_term(subject)?,
                                dataset.externalize_expression_term(predicate)?,
                                dataset.externalize_expression_term(object)?,
                            )
                            .ok_or_else(|| QueryEvaluationError::InvalidStorageTripleTerm)?
                            .into(),
                        )?,
                    ),
                    (subject, predicate, object) => {
                        Self::TriplePattern(Rc::new(TripleTupleSelector {
                            subject,
                            predicate,
                            object,
                        }))
                    }
                }
            }
        })
    }

    fn from_named_node_pattern<'a>(
        named_node_pattern: &NamedNodePattern,
        variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(match named_node_pattern {
            NamedNodePattern::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            NamedNodePattern::NamedNode(term) => {
                Self::Constant(dataset.internalize_term(term.clone().into())?)
            }
        })
    }
}

impl<T: Clone> TupleSelector<T> {
    #[cfg_attr(
        not(feature = "sparql-12"),
        expect(
            unused_lifetimes,
            clippy::unnecessary_wraps,
            clippy::extra_unused_lifetimes
        )
    )]
    fn get_pattern_value<'a>(
        &self,
        tuple: &InternalTuple<T>,
        #[cfg(feature = "sparql-12")] dataset: &EvalDataset<
            'a,
            impl QueryableDataset<'a, InternalTerm = T>,
        >,
    ) -> Result<Option<T>, QueryEvaluationError> {
        Ok(match self {
            Self::Constant(c) => Some(c.clone()),
            Self::Variable(v) => tuple.get(*v).cloned(),
            #[cfg(feature = "sparql-12")]
            Self::TriplePattern(triple) => {
                let Some(subject) = triple.subject.get_pattern_value(tuple, dataset)? else {
                    return Ok(None);
                };
                let Some(predicate) = triple.predicate.get_pattern_value(tuple, dataset)? else {
                    return Ok(None);
                };
                let Some(object) = triple.object.get_pattern_value(tuple, dataset)? else {
                    return Ok(None);
                };
                Some(
                    dataset.internalize_expression_term(
                        ExpressionTriple::new(
                            dataset.externalize_expression_term(subject)?,
                            dataset.externalize_expression_term(predicate)?,
                            dataset.externalize_expression_term(object)?,
                        )
                        .ok_or(QueryEvaluationError::InvalidStorageTripleTerm)?
                        .into(),
                    )?,
                )
            }
        })
    }
}

impl<T: Clone> Clone for TupleSelector<T> {
    fn clone(&self) -> Self {
        match self {
            Self::Constant(c) => Self::Constant(c.clone()),
            Self::Variable(v) => Self::Variable(*v),
            #[cfg(feature = "sparql-12")]
            Self::TriplePattern(t) => Self::TriplePattern(Rc::clone(t)),
        }
    }
}

#[cfg(feature = "sparql-12")]
struct TripleTupleSelector<T> {
    subject: TupleSelector<T>,
    predicate: TupleSelector<T>,
    object: TupleSelector<T>,
}

#[cfg_attr(not(feature = "sparql-12"), expect(clippy::unnecessary_wraps))]
fn put_pattern_value<'a, D: QueryableDataset<'a>>(
    selector: &TupleSelector<D::InternalTerm>,
    value: D::InternalTerm,
    tuple: &mut InternalTuple<D::InternalTerm>,
    #[cfg(feature = "sparql-12")] dataset: &EvalDataset<'a, D>,
) -> Result<bool, QueryEvaluationError> {
    Ok(match selector {
        TupleSelector::Constant(c) => *c == value,
        TupleSelector::Variable(v) => {
            if let Some(old) = tuple.get(*v) {
                value == *old
            } else {
                tuple.set(*v, value);
                true
            }
        }
        #[cfg(feature = "sparql-12")]
        TupleSelector::TriplePattern(triple) => {
            let ExpressionTerm::Triple(value) = dataset.externalize_expression_term(value)? else {
                return Ok(false);
            };
            put_pattern_value(
                &triple.subject,
                dataset.internalize_expression_term(value.subject.into())?,
                tuple,
                dataset,
            )? && put_pattern_value(
                &triple.predicate,
                dataset.internalize_expression_term(value.predicate.into())?,
                tuple,
                dataset,
            )? && put_pattern_value(
                &triple.object,
                dataset.internalize_expression_term(value.object)?,
                tuple,
                dataset,
            )?
        }
    })
}

pub fn are_compatible_and_not_disjointed<T: Eq>(a: &InternalTuple<T>, b: &[Option<T>]) -> bool {
    let mut found_intersection = false;
    for (a_value, b_value) in a.inner.iter().zip(b) {
        if let (Some(a_value), Some(b_value)) = (a_value, b_value) {
            if a_value != b_value {
                return false;
            }
            found_intersection = true;
        }
    }
    found_intersection
}

pub enum PropertyPath<T> {
    Path(T),
    Reverse(Rc<Self>),
    Sequence(Rc<Self>, Rc<Self>),
    Alternative(Rc<Self>, Rc<Self>),
    ZeroOrMore(Rc<Self>),
    OneOrMore(Rc<Self>),
    ZeroOrOne(Rc<Self>),
    NegatedPropertySet(Rc<[T]>),
    Distinct(Rc<Self>),
}

struct PathEvaluator<'a, D: QueryableDataset<'a>> {
    dataset: Rc<EvalDataset<'a, D>>,
}

impl<'a, D: QueryableDataset<'a>> PathEvaluator<'a, D> {
    /// Returns one item per solution.
    fn eval_closed(
        &self,
        path: &PropertyPath<D::InternalTerm>,
        start: &D::InternalTerm,
        end: &D::InternalTerm,
        graph_name: Option<&D::InternalTerm>,
    ) -> Box<dyn Iterator<Item = Result<(), QueryEvaluationError>> + 'a> {
        match path {
            PropertyPath::Path(p) => Box::new(
                self.dataset
                    .internal_quads_for_pattern(Some(start), Some(p), Some(end), Some(graph_name))
                    .map(|t| t.map(|_| ())),
            ),
            PropertyPath::Reverse(p) => self.eval_closed(p, end, start, graph_name),
            PropertyPath::Sequence(a, b) => {
                let eval = self.clone();
                let b = Rc::clone(b);
                let end = end.clone();
                let graph_name2 = graph_name.cloned();
                Box::new(
                    self.eval_from(a, start, graph_name)
                        .flat_map_ok(move |middle| {
                            eval.eval_closed(&b, &middle, &end, graph_name2.as_ref())
                        }),
                )
            }
            PropertyPath::Alternative(a, b) => {
                let eval = self.clone();
                let b = Rc::clone(b);
                let start2 = start.clone();
                let end2 = end.clone();
                let graph_name2 = graph_name.cloned();
                Box::new(
                    self.eval_closed(a, start, end, graph_name).chain(
                        // Lazy to not evaluate b if a single solution is enough
                        once_with(move || {
                            eval.eval_closed(&b, &start2, &end2, graph_name2.as_ref())
                        })
                        .flatten(),
                    ),
                )
            }
            PropertyPath::ZeroOrMore(p) => {
                if start == end {
                    Box::new(once(Ok(())))
                } else {
                    Box::new(
                        look_in_transitive_closure(
                            &self.dataset.limits,
                            self.eval_from(p, start, graph_name),
                            move |e| self.eval_from(p, &e, graph_name),
                            end,
                        )
                        .map(|found| found.then_some(()))
                        .transpose()
                        .into_iter(),
                    )
                }
            }
            PropertyPath::OneOrMore(p) => Box::new(
                look_in_transitive_closure(
                    &self.dataset.limits,
                    self.eval_from(p, start, graph_name),
                    move |e| self.eval_from(p, &e, graph_name),
                    end,
                )
                .map(|found| found.then_some(()))
                .transpose()
                .into_iter(),
            ),
            PropertyPath::ZeroOrOne(p) => {
                if start == end {
                    Box::new(once(Ok(())))
                } else {
                    Box::new(self.eval_closed(p, start, end, graph_name).take(1))
                }
            }
            PropertyPath::NegatedPropertySet(ps) => {
                let ps = Rc::clone(ps);
                Box::new(
                    self.dataset
                        .internal_quads_for_pattern(Some(start), None, Some(end), Some(graph_name))
                        .filter_map(move |t| match t {
                            Ok(t) => {
                                if ps.contains(&t.predicate) {
                                    None
                                } else {
                                    Some(Ok(()))
                                }
                            }
                            Err(e) => Some(Err(e)),
                        }),
                )
            }
            PropertyPath::Distinct(p) => {
                Box::new(self.eval_closed(p, start, end, graph_name).take(1))
            }
        }
    }

    fn eval_from(
        &self,
        path: &PropertyPath<D::InternalTerm>,
        start: &D::InternalTerm,
        graph_name: Option<&D::InternalTerm>,
    ) -> Box<dyn Iterator<Item = Result<D::InternalTerm, QueryEvaluationError>> + 'a> {
        match path {
            PropertyPath::Path(p) => Box::new(
                self.dataset
                    .internal_quads_for_pattern(Some(start), Some(p), None, Some(graph_name))
                    .map(|t| Ok(t?.object)),
            ),
            PropertyPath::Reverse(p) => self.eval_to(p, start, graph_name),
            PropertyPath::Sequence(a, b) => {
                let eval = self.clone();
                let b = Rc::clone(b);
                let graph_name2 = graph_name.cloned();
                Box::new(
                    self.eval_from(a, start, graph_name)
                        .flat_map_ok(move |middle| {
                            eval.eval_from(&b, &middle, graph_name2.as_ref())
                        }),
                )
            }
            PropertyPath::Alternative(a, b) => Box::new(
                self.eval_from(a, start, graph_name)
                    .chain(self.eval_from(b, start, graph_name)),
            ),
            PropertyPath::ZeroOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(&self.dataset.limits, Some(Ok(start.clone())), move |e| {
                    eval.eval_from(&p, &e, graph_name2.as_ref())
                })
            }
            PropertyPath::OneOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(
                    &self.dataset.limits,
                    self.eval_from(&p, start, graph_name),
                    move |e| eval.eval_from(&p, &e, graph_name2.as_ref()),
                )
            }
            PropertyPath::ZeroOrOne(p) => Box::new(deduplicate(
                &self.dataset.limits,
                once(Ok(start.clone())).chain(self.eval_from(p, start, graph_name)),
            )),
            PropertyPath::NegatedPropertySet(ps) => {
                let ps = Rc::clone(ps);
                Box::new(
                    self.dataset
                        .internal_quads_for_pattern(Some(start), None, None, Some(graph_name))
                        .filter_map(move |t| match t {
                            Ok(t) => {
                                if ps.contains(&t.predicate) {
                                    None
                                } else {
                                    Some(Ok(t.object))
                                }
                            }
                            Err(e) => Some(Err(e)),
                        }),
                )
            }
            PropertyPath::Distinct(p) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_from(p, start, graph_name),
            )),
        }
    }

    fn eval_to(
        &self,
        path: &PropertyPath<D::InternalTerm>,
        end: &D::InternalTerm,
        graph_name: Option<&D::InternalTerm>,
    ) -> Box<dyn Iterator<Item = Result<D::InternalTerm, QueryEvaluationError>> + 'a> {
        match path {
            PropertyPath::Path(p) => Box::new(
                self.dataset
                    .internal_quads_for_pattern(None, Some(p), Some(end), Some(graph_name))
                    .map(|t| Ok(t?.subject)),
            ),
            PropertyPath::Reverse(p) => self.eval_from(p, end, graph_name),
            PropertyPath::Sequence(a, b) => {
                let eval = self.clone();
                let a = Rc::clone(a);
                let graph_name2 = graph_name.cloned();
                Box::new(
                    self.eval_to(b, end, graph_name)
                        .flat_map_ok(move |middle| eval.eval_to(&a, &middle, graph_name2.as_ref())),
                )
            }
            PropertyPath::Alternative(a, b) => Box::new(
                self.eval_to(a, end, graph_name)
                    .chain(self.eval_to(b, end, graph_name)),
            ),
            PropertyPath::ZeroOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(&self.dataset.limits, Some(Ok(end.clone())), move |e| {
                    eval.eval_to(&p, &e, graph_name2.as_ref())
                })
            }
            PropertyPath::OneOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(
                    &self.dataset.limits,
                    self.eval_to(&p, end, graph_name),
                    move |e| eval.eval_to(&p, &e, graph_name2.as_ref()),
                )
            }
            PropertyPath::ZeroOrOne(p) => Box::new(deduplicate(
                &self.dataset.limits,
                once(Ok(end.clone())).chain(self.eval_to(p, end, graph_name)),
            )),
            PropertyPath::NegatedPropertySet(ps) => {
                let ps = Rc::clone(ps);
                Box::new(
                    self.dataset
                        .internal_quads_for_pattern(None, None, Some(end), Some(graph_name))
                        .filter_map(move |t| match t {
                            Ok(t) => {
                                if ps.contains(&t.predicate) {
                                    None
                                } else {
                                    Some(Ok(t.subject))
                                }
                            }
                            Err(e) => Some(Err(e)),
                        }),
                )
            }
            PropertyPath::Distinct(p) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_to(p, end, graph_name),
            )),
        }
    }

    fn eval_open(
        &self,
        path: &PropertyPath<D::InternalTerm>,
        graph_name: Option<&D::InternalTerm>,
    ) -> Box<
        dyn Iterator<Item = Result<(D::InternalTerm, D::InternalTerm), QueryEvaluationError>> + 'a,
    > {
        match path {
            PropertyPath::Path(p) => Box::new(
                self.dataset
                    .internal_quads_for_pattern(None, Some(p), None, Some(graph_name))
                    .map(|t| {
                        let t = t?;
                        Ok((t.subject, t.object))
                    }),
            ),
            PropertyPath::Reverse(p) => Box::new(
                self.eval_open(p, graph_name)
                    .map(|t| t.map(|(s, o)| (o, s))),
            ),
            PropertyPath::Sequence(a, b) => {
                let eval = self.clone();
                let b = Rc::clone(b);
                let graph_name2 = graph_name.cloned();
                Box::new(
                    self.eval_open(a, graph_name)
                        .flat_map_ok(move |(start, middle)| {
                            eval.eval_from(&b, &middle, graph_name2.as_ref())
                                .map(move |end| Ok((start.clone(), end?)))
                        }),
                )
            }
            PropertyPath::Alternative(a, b) => Box::new(
                self.eval_open(a, graph_name)
                    .chain(self.eval_open(b, graph_name)),
            ),
            PropertyPath::ZeroOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(
                    &self.dataset.limits,
                    self.get_subject_or_object_identity_pairs(graph_name),
                    move |(start, middle)| {
                        eval.eval_from(&p, &middle, graph_name2.as_ref())
                            .map(move |end| Ok((start.clone(), end?)))
                    },
                )
            }
            PropertyPath::OneOrMore(p) => {
                let eval = self.clone();
                let p = Rc::clone(p);
                let graph_name2 = graph_name.cloned();
                transitive_closure(
                    &self.dataset.limits,
                    self.eval_open(&p, graph_name),
                    move |(start, middle)| {
                        eval.eval_from(&p, &middle, graph_name2.as_ref())
                            .map(move |end| Ok((start.clone(), end?)))
                    },
                )
            }
            PropertyPath::ZeroOrOne(p) => Box::new(deduplicate(
                &self.dataset.limits,
                self.get_subject_or_object_identity_pairs(graph_name)
                    .chain(self.eval_open(p, graph_name)),
            )),
            PropertyPath::NegatedPropertySet(ps) => {
                let ps = Rc::clone(ps);
                Box::new(
                    self.dataset
                        .internal_quads_for_pattern(None, None, None, Some(graph_name))
                        .filter_map(move |t| match t {
                            Ok(t) => {
                                if ps.contains(&t.predicate) {
                                    None
                                } else {
                                    Some(Ok((t.subject, t.object)))
                                }
                            }
                            Err(e) => Some(Err(e)),
                        }),
                )
            }
            PropertyPath::Distinct(p) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_open(p, graph_name),
            )),
        }
    }

    fn get_subject_or_object_identity_pairs(
        &self,
        graph_name: Option<&D::InternalTerm>,
    ) -> impl Iterator<Item = Result<(D::InternalTerm, D::InternalTerm), QueryEvaluationError>>
    + use<'a, D> {
        self.dataset
            .internal_quads_for_pattern(None, None, None, Some(graph_name))
            .flat_map_ok(|t| {
                [
                    Ok((t.subject.clone(), t.subject)),
                    Ok((t.object.clone(), t.object)),
                ]
            })
    }
}

impl<'a, D: QueryableDataset<'a>> Clone for PathEvaluator<'a, D> {
    fn clone(&self) -> Self {
        Self {
            dataset: Rc::clone(&self.dataset),
        }
    }
}

pub(crate) type LeftCondition<'a, T> =
    Rc<dyn Fn(&InternalTuple<T>) -> Result<Option<bool>, QueryEvaluationError> + 'a>;

/// Probe one candidate at a time. A skewed key must not create a second
/// result table before the first result can be consumed.
struct JoinIterator<'a, T> {
    probe: InternalTuplesIterator<'a, T>,
    built: JoinTable<T>,
    probe_value: Option<ValueEvaluator<'a, T>>,
    condition: Option<LeftCondition<'a, T>>,
    current: Option<InternalTuple<T>>,
    candidates: JoinCandidates,
    matched: bool,
    graph_name: Option<T>,
    unmatched: Option<(Vec<bool>, usize, crate::limits::UsedMemory)>,
}

impl<'a, T> JoinIterator<'a, T> {
    fn new(
        probe: InternalTuplesIterator<'a, T>,
        built: JoinTable<T>,
        condition: Option<LeftCondition<'a, T>>,
    ) -> Self {
        Self {
            probe,
            built,
            condition,
            probe_value: None,
            unmatched: None,
            graph_name: None,
            current: None,
            candidates: JoinCandidates::default(),
            matched: false,
        }
    }
}

impl<T: Clone + Eq + Hash> Iterator for JoinIterator<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(current) = &self.current {
                while let Some(row) = self.built.next_index(&mut self.candidates) {
                    let values = self.built.get(row);
                    if let Err(error) = self.built.check() {
                        return Some(Err(error));
                    }
                    let Some(tuple) = current.combine_values(values) else {
                        continue;
                    };
                    if let Some(test) = &self.condition {
                        match test(&tuple) {
                            Ok(Some(true)) => (),
                            Ok(Some(false) | None) => continue,
                            Err(e) => {
                                self.matched = true;
                                return Some(Err(e));
                            }
                        }
                    }
                    if let Some((matched, _, _)) = &mut self.unmatched {
                        matched[row] = true;
                    }
                    self.matched = true;
                    return Some(Ok(tuple));
                }
                if self.unmatched.is_none() && self.condition.is_some() && !self.matched {
                    return self.current.take().map(Ok);
                }
                self.current = None;
            }
            let probe = match self.probe.next() {
                Some(Ok(t)) => t,
                Some(Err(error)) => return Some(Err(error)),
                None => {
                    let (matched, offset, _) = self.unmatched.as_mut()?;
                    while let Some(found) = matched.get(*offset) {
                        if let Err(error) = self.built.check() {
                            return Some(Err(error));
                        }
                        let row = *offset;
                        *offset += 1;
                        if !found {
                            return Some(Ok(InternalTuple {
                                inner: self.built.get(row).to_vec(),
                                blank_nodes: BlankNodeScope::default(),
                                graph_name: self.graph_name.clone(),
                            }));
                        }
                    }
                    return None;
                }
            };
            if let Some(value) = &self.probe_value {
                self.candidates = match value(&probe) {
                    Ok(Some(hash)) => self.built.candidates_with_value(&probe, hash),
                    Ok(None) => JoinCandidates::default(),
                    Err(error) => return Some(Err(error)),
                };
            } else {
                self.candidates = match self.built.candidates(&probe) {
                    Ok(c) => c,
                    Err(error) => return Some(Err(error)),
                };
            }
            self.current = Some(probe);
            self.matched = false;
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        if self.unmatched.is_some() {
            return (0, None);
        }
        (
            0,
            self.probe
                .size_hint()
                .1
                .and_then(|n| n.checked_add(usize::from(self.current.is_some())))
                .and_then(|n| n.checked_mul(self.built.len().max(1))),
        )
    }
}

#[cfg(feature = "sep-0006")]
struct ForLoopLeftJoinIterator<'a, T> {
    right_evaluator: InternalTupleEvaluator<'a, T>,
    left_iter: InternalTuplesIterator<'a, T>,
    current_right: InternalTuplesIterator<'a, T>,
    left_tuple_to_yield: Option<InternalTuple<T>>,
}

#[cfg(feature = "sep-0006")]
impl<T: Clone> Iterator for ForLoopLeftJoinIterator<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(tuple) = self.current_right.next() {
                if tuple.is_ok() {
                    // No need to yield left, we have a tuple combined with right
                    self.left_tuple_to_yield = None;
                }
                return Some(tuple);
            }
            if let Some(left_tuple) = self.left_tuple_to_yield.take() {
                return Some(Ok(left_tuple));
            }
            let left_tuple = match self.left_iter.next()? {
                Ok(left_tuple) => left_tuple,
                Err(error) => return Some(Err(error)),
            };
            self.current_right = (self.right_evaluator)(left_tuple.clone());
            self.left_tuple_to_yield = Some(left_tuple);
        }
    }
}

struct UnionIterator<'a, T> {
    plans: Rc<[InternalTupleEvaluator<'a, T>]>,
    input: InternalTuple<T>,
    current_iterator: InternalTuplesIterator<'a, T>,
    current_plan: usize,
}

impl<T: Clone> Iterator for UnionIterator<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(tuple) = self.current_iterator.next() {
                return Some(tuple);
            }
            if self.current_plan >= self.plans.len() {
                return None;
            }
            self.current_iterator = self.plans[self.current_plan](self.input.clone());
            self.current_plan += 1;
        }
    }
}

struct ConsecutiveDeduplication<'a, T> {
    inner: InternalTuplesIterator<'a, T>,
    current: Option<InternalTuple<T>>,
}

impl<T: Eq> Iterator for ConsecutiveDeduplication<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        // Basic idea. We buffer the previous result and we only emit it when we know the next one or it's the end
        loop {
            if let Some(next) = self.inner.next() {
                match next {
                    Ok(next) => match self.current.take() {
                        Some(current) if current != next => {
                            // We found a relevant value
                            self.current = Some(next);
                            return Some(Ok(current));
                        }
                        _ => {
                            //  We discard the value and move to the next one
                            self.current = Some(next);
                        }
                    },
                    Err(error) => return Some(Err(error)), // We swap but it's fine. It's an error.
                }
            } else {
                return self.current.take().map(Ok);
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let (min, max) = self.inner.size_hint();
        ((min != 0).into(), max)
    }
}

/// It allows to look for duplicates before building the terms.
enum TemplateCell<T> {
    Constant(T),
    Variable(usize),
}

struct ConstructIterator<'a, D: QueryableDataset<'a>> {
    eval: SimpleEvaluator<'a, D>,
    iter: InternalTuplesIterator<'a, D::InternalTerm>,
    template: Vec<TripleTemplateValue>,
    buffered_results: Vec<Result<Triple, QueryEvaluationError>>,
    template_cells: Vec<Option<[TemplateCell<D::InternalTerm>; 3]>>,
    already_emitted_results: RowSet<D::InternalTerm>,
    bnodes: Vec<BlankNode>,
}

impl<'a, D: QueryableDataset<'a>> Iterator for ConstructIterator<'a, D> {
    type Item = Result<Triple, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(result) = self.buffered_results.pop() {
                return Some(result);
            }
            {
                let tuple = match self.iter.next()? {
                    Ok(tuple) => tuple,
                    Err(error) => return Some(Err(error)),
                };
                for (template, cells) in self.template.iter().zip(&self.template_cells) {
                    if let Some(cells) = cells {
                        let cells = cells.each_ref().map(|cell| match cell {
                            TemplateCell::Constant(term) => Some(term.clone()),
                            TemplateCell::Variable(variable) => tuple.get(*variable).cloned(),
                        });
                        if cells.contains(&None) {
                            continue;
                        }
                        if self.already_emitted_results.len() > 1024 * 1024 {
                            // We don't want to have a too big memory impact
                            self.already_emitted_results = RowSet::new(&self.eval.dataset.limits);
                        }
                        match self.already_emitted_results.insert(0, &cells) {
                            Ok((_, true)) => (),
                            Ok((_, false)) => continue,
                            Err(error) => return Some(Err(error)),
                        }
                    }
                    let (subject, predicate, object) = match (
                        get_triple_template_value(
                            &template.subject,
                            &tuple,
                            &mut self.bnodes,
                            &self.eval.dataset,
                        ),
                        get_triple_template_value(
                            &template.predicate,
                            &tuple,
                            &mut self.bnodes,
                            &self.eval.dataset,
                        ),
                        get_triple_template_value(
                            &template.object,
                            &tuple,
                            &mut self.bnodes,
                            &self.eval.dataset,
                        ),
                    ) {
                        (Ok(Some(subject)), Ok(Some(predicate)), Ok(Some(object))) => {
                            (subject, predicate, object)
                        }
                        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                            self.bnodes.clear();
                            return Some(Err(error));
                        }
                        _ => continue,
                    };
                    if let (Ok(subject), Ok(predicate)) = (subject.try_into(), predicate.try_into())
                    {
                        let triple = Triple {
                            subject,
                            predicate,
                            object,
                        };
                        self.buffered_results.push(Ok(triple));
                    }
                }
                self.bnodes.clear(); // We do not reuse blank nodes
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let (min, max) = self.iter.size_hint();
        (
            min.saturating_mul(self.template.len()),
            max.map(|v| v.saturating_mul(self.template.len())),
        )
    }
}

pub struct TripleTemplateValue {
    pub subject: TermTemplateValue,
    pub predicate: TermTemplateValue,
    pub object: TermTemplateValue,
}

pub enum TermTemplateValue {
    Constant(Term),
    BlankNode(usize),
    Variable(usize),
    #[cfg(feature = "sparql-12")]
    Triple(Box<TripleTemplateValue>),
}

impl TermTemplateValue {
    #[cfg_attr(not(feature = "sparql-12"), expect(clippy::unnecessary_wraps))]
    fn from_term_or_variable(
        term_or_variable: &TermTemplate,
        variables: &mut Vec<Variable>,
        bnodes: &mut Vec<BlankNode>,
    ) -> Option<Self> {
        Some(match term_or_variable {
            TermTemplate::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            TermTemplate::NamedNode(node) => Self::Constant(node.clone().into()),
            TermTemplate::BlankNode(bnode) => Self::BlankNode(bnode_key(bnodes, bnode)),
            TermTemplate::Literal(literal) => Self::Constant(literal.clone().into()),
            #[cfg(feature = "sparql-12")]
            TermTemplate::Triple(triple) => {
                match (
                    Self::from_term_or_variable(&triple.subject, variables, bnodes)?,
                    Self::from_named_node_or_variable(&triple.predicate, variables),
                    Self::from_term_or_variable(&triple.object, variables, bnodes)?,
                ) {
                    (
                        Self::Constant(subject),
                        Self::Constant(predicate),
                        Self::Constant(object),
                    ) => Self::Constant(
                        Triple {
                            subject: subject.try_into().ok()?,
                            predicate: predicate.try_into().ok()?,
                            object,
                        }
                        .into(),
                    ),
                    (subject, predicate, object) => {
                        TermTemplateValue::Triple(Box::new(TripleTemplateValue {
                            subject,
                            predicate,
                            object,
                        }))
                    }
                }
            }
        })
    }

    fn from_named_node_or_variable(
        named_node_or_variable: &NamedNodePattern,
        variables: &mut Vec<Variable>,
    ) -> TermTemplateValue {
        match named_node_or_variable {
            NamedNodePattern::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            NamedNodePattern::NamedNode(term) => Self::Constant(term.clone().into()),
        }
    }
}

fn get_triple_template_value<'a, D: QueryableDataset<'a>>(
    selector: &TermTemplateValue,
    tuple: &InternalTuple<D::InternalTerm>,
    bnodes: &mut Vec<BlankNode>,
    dataset: &EvalDataset<'a, D>,
) -> Result<Option<Term>, QueryEvaluationError> {
    match selector {
        TermTemplateValue::Constant(term) => Ok(Some(term.clone())),
        TermTemplateValue::Variable(v) => tuple
            .get(*v)
            .map(|t| dataset.externalize_term(t.clone()))
            .transpose(),
        TermTemplateValue::BlankNode(bnode) => {
            if *bnode >= bnodes.len() {
                bnodes.resize_with(*bnode + 1, BlankNode::default)
            }
            Ok(Some(bnodes[*bnode].clone().into()))
        }
        #[cfg(feature = "sparql-12")]
        TermTemplateValue::Triple(triple) => {
            let (Some(subject), Some(predicate), Some(object)) = (
                get_triple_template_value(&triple.subject, tuple, bnodes, dataset)?,
                get_triple_template_value(&triple.predicate, tuple, bnodes, dataset)?,
                get_triple_template_value(&triple.object, tuple, bnodes, dataset)?,
            ) else {
                return Ok(None);
            };
            let (Ok(subject), Ok(predicate)) = (subject.try_into(), predicate.try_into()) else {
                return Ok(None);
            };
            Ok(Some(
                Triple {
                    subject,
                    predicate,
                    object,
                }
                .into(),
            ))
        }
    }
}

struct DescribeIterator<'a, D: QueryableDataset<'a>> {
    eval: SimpleEvaluator<'a, D>,
    tuples_to_describe: InternalTuplesIterator<'a, D::InternalTerm>,
    nodes_described: RowSet<D::InternalTerm>,
    nodes_to_describe: Vec<D::InternalTerm>,
    quads:
        Box<dyn Iterator<Item = Result<InternalQuad<D::InternalTerm>, QueryEvaluationError>> + 'a>,
}

impl<'a, D: QueryableDataset<'a>> Iterator for DescribeIterator<'a, D> {
    type Item = Result<Triple, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(quad) = self.quads.next() {
                let quad = match quad {
                    Ok(quad) => quad,
                    Err(error) => return Some(Err(error)),
                };
                // We yield the triple
                let subject = match self.eval.dataset.externalize_term(quad.subject) {
                    Ok(t) => t,
                    Err(e) => return Some(Err(e)),
                };
                let predicate = match self.eval.dataset.externalize_term(quad.predicate) {
                    Ok(t) => t,
                    Err(e) => return Some(Err(e)),
                };
                let object = match self.eval.dataset.externalize_term(quad.object.clone()) {
                    Ok(t) => t,
                    Err(e) => return Some(Err(e)),
                };
                // If there is a blank node object, we need to describe it too
                if object.is_blank_node()
                    && let Some(value) = insert_new(&mut self.nodes_described, Ok(quad.object))
                {
                    match value {
                        Ok(node) => self.nodes_to_describe.push(node),
                        Err(e) => return Some(Err(e)),
                    }
                }
                return Some(Ok(Triple {
                    subject: subject.try_into().ok()?,
                    predicate: predicate.try_into().ok()?,
                    object,
                }));
            }
            if let Some(node_to_describe) = self.nodes_to_describe.pop() {
                // We have a new node to describe
                self.quads = self.eval.dataset.internal_quads_for_pattern(
                    Some(&node_to_describe),
                    None,
                    None,
                    Some(None),
                );
            } else {
                let tuple = match self.tuples_to_describe.next()? {
                    Ok(tuple) => tuple,
                    Err(error) => return Some(Err(error)),
                };
                for node in tuple.into_iter().flatten() {
                    if let Some(value) = insert_new(&mut self.nodes_described, Ok(node)) {
                        match value {
                            Ok(node) => self.nodes_to_describe.push(node),
                            Err(e) => return Some(Err(e)),
                        }
                    }
                }
            }
        }
    }
}

/// Drops the values that have already been returned
fn deduplicate<T: Clone + Eq + Hash, I: Iterator<Item = Result<T, QueryEvaluationError>>>(
    limits: &Limits,
    iter: I,
) -> impl Iterator<Item = Result<T, QueryEvaluationError>> + use<T, I> {
    let mut found = RowSet::new(limits);
    iter.filter_map(move |value| insert_new(&mut found, value))
}

/// Returns the value if it is a new one
fn insert_new<T: Clone + Eq + Hash>(
    found: &mut RowSet<T>,
    value: Result<T, QueryEvaluationError>,
) -> Option<Result<T, QueryEvaluationError>> {
    let value = match value {
        Ok(value) => [Some(value)],
        Err(error) => return Some(Err(error)),
    };
    match found.insert(0, &value) {
        Ok((_, true)) => {
            let [value] = value;
            value.map(Ok)
        }
        Ok((_, false)) => None,
        Err(error) => Some(Err(error)),
    }
}

/// The values that can be reached from the start, each of them once and as soon as it is found
fn transitive_closure<'a, T: Clone + Eq + Hash + 'a, SI, NI>(
    limits: &Limits,
    start: SI,
    mut next: impl FnMut(T) -> NI + 'a,
) -> Box<dyn Iterator<Item = Result<T, QueryEvaluationError>> + 'a>
where
    SI: IntoIterator<Item = Result<T, QueryEvaluationError>>,
    SI::IntoIter: 'a,
    NI: Iterator<Item = Result<T, QueryEvaluationError>> + 'a,
{
    let mut start = start.into_iter().fuse();
    let mut found = RowSet::new(limits);
    let mut followed = 0; // We already know what comes after the first values of `found`
    let mut following: Option<NI> = None;
    Box::new(from_fn(move || {
        loop {
            let value = start.next().or_else(|| following.as_mut()?.next());
            if let Some(value) = value {
                if let Some(value) = insert_new(&mut found, value) {
                    return Some(value);
                }
            } else if followed < found.len() {
                following = found.get(followed)[0].clone().map(&mut next);
                followed += 1;
            } else {
                return None;
            }
        }
    }))
}

fn look_in_transitive_closure<'a, T: Clone + Eq + Hash + 'a, NI>(
    limits: &Limits,
    start: impl Iterator<Item = Result<T, QueryEvaluationError>> + 'a,
    next: impl FnMut(T) -> NI + 'a,
    target: &T,
) -> Result<bool, QueryEvaluationError>
where
    NI: Iterator<Item = Result<T, QueryEvaluationError>> + 'a,
{
    for value in transitive_closure(limits, start, next) {
        if value? == *target {
            return Ok(true);
        }
    }
    Ok(false)
}

fn internal_triple_to_quad<T>(triple: InternalTriple<T>) -> InternalQuad<T> {
    InternalQuad {
        subject: triple.subject,
        predicate: triple.predicate,
        object: triple.object,
        graph_name: None,
    }
}

trait ResultIterator<T, E>: Iterator<Item = Result<T, E>> + Sized {
    fn flat_map_ok<O, F: FnMut(T) -> U, U: IntoIterator<Item = Result<O, E>>>(
        self,
        f: F,
    ) -> FlatMapOk<T, E, O, Self, F, U>;
}

impl<T, E, I: Iterator<Item = Result<T, E>> + Sized> ResultIterator<T, E> for I {
    #[inline]
    fn flat_map_ok<O, F: FnMut(T) -> U, U: IntoIterator<Item = Result<O, E>>>(
        self,
        f: F,
    ) -> FlatMapOk<T, E, O, Self, F, U> {
        FlatMapOk {
            inner: self,
            f,
            current: None,
        }
    }
}

struct FlatMapOk<
    T,
    E,
    O,
    I: Iterator<Item = Result<T, E>>,
    F: FnMut(T) -> U,
    U: IntoIterator<Item = Result<O, E>>,
> {
    inner: I,
    f: F,
    current: Option<U::IntoIter>,
}

impl<
    T,
    E,
    O,
    I: Iterator<Item = Result<T, E>>,
    F: FnMut(T) -> U,
    U: IntoIterator<Item = Result<O, E>>,
> Iterator for FlatMapOk<T, E, O, I, F, U>
{
    type Item = Result<O, E>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(current) = &mut self.current
                && let Some(next) = current.next()
            {
                return Some(next);
            }
            self.current = None;
            match self.inner.next()? {
                Ok(e) => self.current = Some((self.f)(e).into_iter()),
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

struct StatsIterator<'a, T> {
    inner: InternalTuplesIterator<'a, T>,
    stats: Rc<EvalNodeWithStats>,
}

impl<T> Iterator for StatsIterator<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        let start = Timer::now();
        let result = self.inner.next();
        let duration = start.elapsed()?;
        self.stats.exec_duration.set(
            self.stats
                .exec_duration
                .get()
                .and_then(|d| d.checked_add(duration)),
        );
        if matches!(result, Some(Ok(_))) {
            self.stats.exec_count.set(self.stats.exec_count.get() + 1);
        }
        result
    }
}

pub struct EvalNodeWithStats {
    pub label: String,
    pub children: Vec<Rc<EvalNodeWithStats>>,
    pub exec_count: Cell<usize>,
    pub exec_duration: Cell<Option<DayTimeDuration>>,
}

impl EvalNodeWithStats {
    pub(crate) fn empty() -> Self {
        Self {
            label: String::new(),
            children: Vec::new(),
            exec_count: Cell::new(0),
            exec_duration: Cell::new(None),
        }
    }

    pub fn json_node(
        &self,
        serializer: &mut WriterJsonSerializer<impl io::Write>,
        with_stats: bool,
    ) -> io::Result<()> {
        serializer.serialize_event(JsonEvent::StartObject)?;
        serializer.serialize_event(JsonEvent::ObjectKey("name".into()))?;
        serializer.serialize_event(JsonEvent::String((&self.label).into()))?;
        if with_stats {
            serializer.serialize_event(JsonEvent::ObjectKey("number of results".into()))?;
            serializer
                .serialize_event(JsonEvent::Number(self.exec_count.get().to_string().into()))?;
            if let Some(duration) = self.exec_duration.get() {
                serializer.serialize_event(JsonEvent::ObjectKey("duration in seconds".into()))?;
                serializer
                    .serialize_event(JsonEvent::Number(duration.as_seconds().to_string().into()))?;
            }
        }
        serializer.serialize_event(JsonEvent::ObjectKey("children".into()))?;
        serializer.serialize_event(JsonEvent::StartArray)?;
        for child in &self.children {
            child.json_node(serializer, with_stats)?;
        }
        serializer.serialize_event(JsonEvent::EndArray)?;
        serializer.serialize_event(JsonEvent::EndObject)
    }
}

impl fmt::Debug for EvalNodeWithStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut obj = f.debug_struct("Node");
        obj.field("name", &self.label);
        if let Some(exec_duration) = self.exec_duration.get() {
            obj.field("number of results", &self.exec_count.get());
            obj.field(
                "duration in seconds",
                &f32::from(Float::from(exec_duration.as_seconds())),
            );
        }
        if !self.children.is_empty() {
            obj.field("children", &self.children);
        }
        obj.finish()
    }
}

fn eval_node_label(node: &QueryExpression) -> String {
    match node {
        QueryExpression::Distinct { .. } => "Distinct(Hash)".to_owned(),
        QueryExpression::ExtendSequence { bindings, .. } => format!(
            "ExtendSequence({})",
            bindings
                .iter()
                .map(|(variable, expression)| format!(
                    "{} -> {variable}",
                    display_expression(expression)
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        QueryExpression::Extend {
            expression,
            variable,
            ..
        } => format!("Extend({} -> {variable})", display_expression(expression)),
        QueryExpression::Filter { expression, .. } => {
            format!("Filter({})", display_expression(expression))
        }
        QueryExpression::Graph { graph_name, .. } => format!("Graph({graph_name})"),
        QueryExpression::Group {
            variables,
            aggregates,
            ..
        } => {
            format!(
                "Aggregate({})",
                format_list(variables.iter().map(ToString::to_string).chain(
                    aggregates.iter().map(|(v, agg)| format!(
                        "{} -> {v}",
                        spargebra::algebra::AggregateExpression::from(agg)
                    ))
                ))
            )
        }
        QueryExpression::Join { algorithm, .. } => match algorithm {
            JoinAlgorithm::HashBuildLeftProbeRight { keys } => format!(
                "Join(HashBuildLeftProbeRight, keys = {})",
                format_list(keys)
            ),
        },
        #[cfg(feature = "sep-0006")]
        QueryExpression::Lateral { right, .. }
            if let QueryExpression::LeftJoin {
                left: nested_left,
                expression,
                ..
            } = right.as_ref()
                && nested_left.is_empty_singleton() =>
        {
            format!(
                "ForLoopLeftJoin(expression = {})",
                display_expression(expression)
            )
        }
        #[cfg(feature = "sep-0006")]
        QueryExpression::Lateral { .. } => "Lateral".to_owned(),
        QueryExpression::LeftJoin {
            algorithm,
            expression,
            ..
        } => match algorithm {
            LeftJoinAlgorithm::HashBuildRightProbeLeft { keys } => format!(
                "LeftJoin(HashBuildRightProbeLeft, keys = {}, expression = {})",
                format_list(keys),
                display_expression(expression)
            ),
        },
        QueryExpression::Minus { algorithm, .. } => match algorithm {
            MinusAlgorithm::HashBuildRightProbeLeft { keys } => format!(
                "AntiJoin(HashBuildRightProbeLeft, keys = {})",
                format_list(keys)
            ),
        },
        QueryExpression::OrderBy { expression, .. } => {
            format!(
                "Sort({})",
                format_list(expression.iter().map(display_order_expression))
            )
        }
        QueryExpression::Path {
            subject,
            path,
            object,
        } => format!("Path({subject} {path} {object})"),
        QueryExpression::Project { variables, .. } => {
            format!("Project({})", format_list(variables))
        }
        QueryExpression::QuadPattern {
            subject,
            predicate,
            object,
            graph_name,
        } => {
            if let Some(graph_name) = graph_name {
                format!("QuadPattern({subject} {predicate} {object} {graph_name})")
            } else {
                format!("QuadPattern({subject} {predicate} {object})")
            }
        }
        QueryExpression::Reduced { .. } => "Reduced".to_owned(),
        QueryExpression::Service { name, silent, .. } => {
            if *silent {
                format!("Service({name}, Silent)")
            } else {
                format!("Service({name})")
            }
        }
        QueryExpression::Slice { offset, limit, .. } => {
            if let Some(limit) = limit {
                format!("Slice(offset = {offset}, limit = {limit})")
            } else {
                format!("Slice(offset = {offset})")
            }
        }
        QueryExpression::Union { .. } => "Union".to_owned(),
        QueryExpression::Values {
            variables,
            bindings,
        } => {
            format!(
                "StaticBindings(({}), ({}))",
                format_list(variables),
                format_list(bindings.iter().map(|b| {
                    format!(
                        "({})",
                        format_list(b.iter().map(|t| {
                            t.as_ref()
                                .map_or_else(|| "UNDEF".into(), GroundTerm::to_string)
                        }))
                    )
                }))
            )
        }
    }
}

fn display_expression(expression: &Expression) -> impl Display {
    fmt::from_fn(move |f| {
        if spargebra::algebra::Expression::from(expression)
            .fmt(f)
            .is_err()
        {
            f.write_char('?')?;
        }
        Ok(())
    })
}

fn display_order_expression(order: &OrderExpression) -> impl Display {
    fmt::from_fn(move |f| match order {
        OrderExpression::Asc(expression) => write!(f, "ASC({})", display_expression(expression)),
        OrderExpression::Desc(expression) => write!(f, "DESC({})", display_expression(expression)),
    })
}

fn format_list<T: ToString>(values: impl IntoIterator<Item = T>) -> String {
    values
        .into_iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

pub struct Timer {
    start: DateTime,
}

impl Timer {
    pub fn now() -> Self {
        Self {
            start: DateTime::now(),
        }
    }

    pub fn elapsed(&self) -> Option<DayTimeDuration> {
        DateTime::now().checked_sub(self.start)
    }
}

/// A token that can be used to mark something as canceled.
///
/// To cancel run [`CancellationToken::cancel`] and to check if the token is canceled run [`CancellationToken::is_cancelled`].
#[derive(Clone, Default)]
pub struct CancellationToken {
    value: Arc<AtomicBool>,
    check: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

impl CancellationToken {
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a token that cancels itself once `check` returns `true`, for example after a given time.
    ///
    /// The evaluator calls `check` frequently, so it should be fast.
    ///
    /// ```
    /// use spareval::CancellationToken;
    /// use std::time::{Duration, Instant};
    ///
    /// let end = Instant::now() + Duration::from_secs(60);
    /// let token = CancellationToken::with_check(move || Instant::now() >= end);
    /// assert!(!token.is_cancelled());
    /// ```
    pub fn with_check(check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            check: Some(Arc::new(check)),
            ..Self::default()
        }
    }

    #[inline]
    pub fn cancel(&self) {
        self.value.store(true, atomic::Ordering::Relaxed);
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        if self.value.load(atomic::Ordering::Relaxed) {
            return true;
        }
        let cancelled = self.check.as_ref().is_some_and(|check| check());
        if cancelled {
            self.cancel();
        }
        cancelled
    }

    pub(crate) fn ensure_alive(&self) -> Result<(), QueryEvaluationError> {
        (!self.is_cancelled()).ok_or(QueryEvaluationError::Cancelled)
    }
}
