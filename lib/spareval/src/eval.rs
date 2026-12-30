use crate::aggregate::{
    Accumulator, AggregateBuilder, accumulate, count, count_solutions, sample, text_size,
};
use crate::counting::{CountedGroups, Counts, DifferentTerms};
#[cfg(feature = "sparql-12")]
use crate::dataset::ExpressionTriple;
use crate::dataset::{ExpressionTerm, InternalQuad, InternalTriple, QuadPlace, QueryableDataset};
use crate::error::QueryEvaluationError;
use crate::expression::{
    CustomFunctionRegistry, ExpressionEvaluator, ExpressionEvaluatorContext, NumericBinaryOperands,
    build_expression_evaluator, try_build_internal_expression_evaluator,
};
use crate::limits::Limits;
use crate::lookup::{
    ComputedValue, Condition, KnownValue, KnownVariable, LookUp, LookUpPattern, LookUpSubject,
};
#[cfg(feature = "sep-0006")]
use crate::lookup_join::LookUpJoinIterator;
use crate::model::{QuerySolutionIter, QueryTripleIter};
use crate::rows::{JoinCandidates, JoinTable, RowSet};
use crate::service::ServiceHandlerRegistry;
use crate::sort::{Sorter, write_sort_key};
use crate::values::{ValueHash, is_only_equal_to_itself};
use crate::{
    AggregateFunctionAccumulator, CustomAggregateFunctionRegistry, QueryDatasetSpecification,
};
use json_event_parser::{JsonEvent, WriterJsonSerializer};
use oxiri::Iri;
use oxrdf::vocab::{rdf, xsd};
#[cfg(feature = "sparql-12")]
use oxrdf::{BaseDirection, NamedOrBlankNode};
use oxrdf::{BlankNode, GraphName, Literal, NamedNode, NamedNodeRef, Term, Triple, Variable};
use oxsdatatypes::{DateTime, DayTimeDuration, Decimal, Double, Float, Integer};
#[cfg(feature = "sep-0002")]
use oxsdatatypes::{Duration, YearMonthDuration};
use rustc_hash::FxHashSet;
use spargebra::algebra::{AggregateFunction, PropertyPathExpression};
#[cfg(feature = "sparql-12")]
use spargebra::term::GroundTriple;
use spargebra::term::{
    GroundTerm, GroundTermPattern, NamedNodePattern, TermPattern, TriplePattern,
};
use sparopt::algebra::{
    AggregateExpression, EqualValues, Expression, GraphPattern, JoinAlgorithm, LeftJoinAlgorithm,
    MinusAlgorithm, OrderExpression,
};
use sparopt::{Optimizer, QuadsEstimate, Statistics, split_known_values};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::iter::{empty, from_fn, once};
use std::marker::PhantomData;
use std::mem::take;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, atomic};
use std::{fmt, io};
// TODO: make expression raise error when relevant (storage I/O)

pub type InternalTupleEvaluator<'a, T> =
    Rc<dyn Fn(InternalTuple<T>) -> InternalTuplesIterator<'a, T> + 'a>;

/// Wrapper on top of [`QueryableDataset`]
pub struct EvalDataset<'a, D: QueryableDataset<'a>> {
    dataset: Rc<D>,
    specification: EncodedDatasetSpec<D::InternalTerm>,
    limits: Limits,
    /// Error raised inside of an expression by EXISTS, because expressions can't return errors
    expression_error: Rc<RefCell<Option<QueryEvaluationError>>>,
    _lifetime: PhantomData<&'a ()>,
}

impl<'a, D: QueryableDataset<'a>> EvalDataset<'a, D> {
    fn new(
        dataset: D,
        specification: QueryDatasetSpecification,
        limits: Limits,
    ) -> Result<Self, QueryEvaluationError> {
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
                .map_err(|e: D::Error| QueryEvaluationError::Dataset(Box::new(e)))?
                .map(without_duplicates),
            named: specification
                .named
                .map(|graph_names| {
                    graph_names
                        .into_iter()
                        .map(|graph_name| dataset.internalize_term(graph_name.into()))
                        .collect()
                })
                .transpose()
                .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))?
                .map(without_duplicates),
        };
        Ok(Self {
            dataset: Rc::new(dataset),
            specification,
            limits,
            expression_error: Rc::default(),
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
        let limits = self.limits.clone();
        self.dataset
            .internal_quads_for_pattern(subject, predicate, object, graph_name)
            .map(move |r| {
                limits.ensure_alive()?;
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
        let limits = self.limits.clone();
        self.dataset
            .internal_triples_for_pattern(subject, predicate, object, graph_names)
            .map(move |r| {
                limits.ensure_alive()?;
                r.map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
            })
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
        if let Err(error) = self.limits.ensure_alive() {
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

    /// Counts what `internal_quads_for_pattern` returns, or returns `None` if the dataset can't do it faster
    pub fn count_internal_quads(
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
        Some(count.map_err(|e| QueryEvaluationError::Dataset(Box::new(e))))
    }

    /// Counts what `internal_quads_for_pattern` returns for each term in a place,
    /// or returns `None` if the dataset can't do it faster
    pub fn count_internal_quads_by(
        &self,
        subject: Option<&D::InternalTerm>,
        predicate: Option<&D::InternalTerm>,
        object: Option<&D::InternalTerm>,
        graph_name: Option<Option<&D::InternalTerm>>,
        place: QuadPlace,
    ) -> Option<Counts<'a, D::InternalTerm>> {
        let graph_name = self.graph_to_count(graph_name)?;
        let counts = (self.dataset)
            .count_internal_quads_by(subject, predicate, object, graph_name, place)?;
        let limits = self.limits.clone();
        Some(Box::new(counts.map(move |r| {
            limits.ensure_alive()?;
            r.map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))
        })))
    }

    /// The graph of the dataset that a pattern reads, with `Some(None)` for all the named ones,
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
            let limits = self.limits.clone();
            Box::new(self.dataset.internal_named_graphs().map(move |r| {
                limits.ensure_alive()?;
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

    pub fn internalize_expression_term(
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

impl<'a, D: QueryableDataset<'a>> Statistics for EvalDataset<'a, D> {
    fn estimate_quads(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<&GraphName>,
    ) -> Option<QuadsEstimate> {
        let internalize = |term: Option<&Term>| {
            term.map(|term| self.internalize_term(term.clone()))
                .transpose()
                .ok()
        };
        let subject = internalize(subject)?;
        let predicate = internalize(predicate)?;
        let object = internalize(object)?;
        let estimate = |graph_name: Option<Option<&D::InternalTerm>>| {
            self.dataset.estimate_internal_quads(
                subject.as_ref(),
                predicate.as_ref(),
                object.as_ref(),
                graph_name,
            )
        };
        let Some(graph_name) = graph_name else {
            return match &self.specification.named {
                Some(graph_names) => {
                    estimate_graphs(graph_names, |name| estimate(Some(Some(name))))
                }
                None => estimate(None),
            };
        };
        let graph_name = match graph_name {
            GraphName::DefaultGraph => {
                return match &self.specification.default {
                    Some(graph_names) => {
                        estimate_graphs(graph_names, |name| estimate(Some(name.as_ref())))
                    }
                    None => estimate(None),
                };
            }
            GraphName::NamedNode(name) => internalize(Some(&name.clone().into()))??,
            GraphName::BlankNode(name) => internalize(Some(&name.clone().into()))??,
        };
        if (self.specification.named.as_ref()).is_none_or(|names| names.contains(&graph_name)) {
            estimate(Some(Some(&graph_name)))
        } else {
            Some(QuadsEstimate::default())
        }
    }
}

/// Only looks at some of the graphs if there are a lot of them
fn estimate_graphs<T>(
    graph_names: &[T],
    estimate: impl Fn(&T) -> Option<QuadsEstimate>,
) -> Option<QuadsEstimate> {
    const MAX_GRAPHS: usize = 64;
    let step = graph_names.len().div_ceil(MAX_GRAPHS).max(1);
    let mut sum = QuadsEstimate::default();
    for graph_name in graph_names.iter().step_by(step) {
        sum += estimate(graph_name)?;
    }
    Some(sum * step)
}

impl<'a, D: QueryableDataset<'a>> Clone for EvalDataset<'a, D> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            dataset: Rc::clone(&self.dataset),
            specification: self.specification.clone(),
            limits: self.limits.clone(),
            expression_error: Rc::clone(&self.expression_error),
            _lifetime: self._lifetime,
        }
    }
}

#[derive(Clone)]
struct EncodedDatasetSpec<T> {
    default: Option<Vec<Option<T>>>,
    named: Option<Vec<T>>,
}

/// A graph is only once in a dataset, even if a query names it twice
fn without_duplicates<T: Clone + Eq + Hash>(mut graph_names: Vec<T>) -> Vec<T> {
    let mut already_seen = FxHashSet::default();
    graph_names.retain(|graph_name| already_seen.insert(graph_name.clone()));
    graph_names
}

#[derive(Clone)]
pub struct InternalTuple<T> {
    inner: Vec<Option<T>>,
    graph_name: Option<T>,
}

impl<T> InternalTuple<T> {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            inner: Vec::with_capacity(capacity),
            graph_name: None,
        }
    }

    pub fn contains(&self, index: usize) -> bool {
        self.inner.get(index).is_some_and(Option::is_some)
    }

    pub fn get(&self, index: usize) -> Option<&T> {
        self.inner.get(index).unwrap_or(&None).as_ref()
    }

    pub fn values(&self) -> &[Option<T>] {
        &self.inner
    }

    pub fn graph_name(&self) -> Option<&T> {
        self.graph_name.as_ref()
    }

    fn is_empty(&self) -> bool {
        self.inner.iter().all(Option::is_none)
    }
}

impl<T: Clone> InternalTuple<T> {
    pub fn iter(&self) -> impl Iterator<Item = Option<T>> + '_ {
        self.inner.iter().cloned()
    }

    /// The same graph and only the values at these places
    pub fn restricted_to(&self, indexes: &[usize]) -> Self {
        let mut restricted = Self {
            inner: Vec::new(),
            graph_name: self.graph_name.clone(),
        };
        for index in indexes {
            if let Some(value) = self.get(*index) {
                restricted.set(*index, value.clone());
            }
        }
        restricted
    }

    /// The same graph with only this value, which becomes the first one
    pub fn with_only(&self, index: usize) -> Self {
        Self {
            inner: vec![self.get(index).cloned()],
            graph_name: self.graph_name.clone(),
        }
    }

    pub fn set(&mut self, index: usize, value: T) {
        if self.inner.len() <= index {
            self.inner.resize(index + 1, None);
        }
        self.inner[index] = Some(value);
    }
}

impl<T: Clone + Eq> InternalTuple<T> {
    pub fn combine_with(&self, other: &Self) -> Option<Self> {
        self.combine_with_values(&other.inner)
    }

    pub fn combine_with_values(&self, other: &[Option<T>]) -> Option<Self> {
        // A join might look at a lot of incompatible tuples, so there is no allocation before we know
        if !are_compatible(&self.inner, other) {
            return None;
        }
        let (longer, shorter) = if self.inner.len() < other.len() {
            (other, self.inner.as_slice())
        } else {
            (self.inner.as_slice(), other)
        };
        let mut inner = longer.to_vec();
        for (value, other_value) in inner.iter_mut().zip(shorter) {
            if value.is_none() {
                value.clone_from(other_value);
            }
        }
        Some(Self {
            inner,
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

pub type InternalTuplesIterator<'a, T> =
    Box<dyn Iterator<Item = Result<InternalTuple<T>, QueryEvaluationError>> + 'a>;

/// Returns the error at once and frees what was kept when the iterator is dropped,
/// because that takes tens of milliseconds for millions of solutions
pub fn error_before_drop<'a, T: 'a>(
    error: QueryEvaluationError,
    kept: impl Sized + 'a,
) -> InternalTuplesIterator<'a, T> {
    Box::new(once(Err(error)).inspect(move |_| {
        let _: &_ = &kept;
    }))
}

pub struct SimpleEvaluator<'a, D: QueryableDataset<'a>> {
    dataset: EvalDataset<'a, D>,
    base_iri: Option<Arc<Iri<String>>>,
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
        base_iri: Option<Arc<Iri<String>>>,
        service_handler: Rc<ServiceHandlerRegistry>,
        custom_functions: Rc<CustomFunctionRegistry>,
        custom_aggregate_functions: Rc<CustomAggregateFunctionRegistry>,
        limits: Limits,
        dataset_spec: QueryDatasetSpecification,
        run_stats: bool,
        explain: bool,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(Self {
            dataset: EvalDataset::new(dataset, dataset_spec, limits)?,
            base_iri,
            now: DateTime::now(),
            service_handler,
            custom_functions,
            custom_aggregate_functions,
            run_stats,
            explain,
        })
    }

    pub fn optimize(&self, pattern: GraphPattern) -> GraphPattern {
        Optimizer::optimize_graph_pattern_with_statistics(pattern, &self.dataset)
    }

    pub fn evaluate_select(
        &self,
        pattern: &GraphPattern,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QuerySolutionIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.graph_pattern_evaluator(pattern, &mut variables);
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
                self.dataset.clone(),
                self.with_expression_errors(eval(from)),
                Arc::from(variables),
            )),
            stats,
        )
    }

    pub fn evaluate_ask(
        &self,
        pattern: &GraphPattern,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (Result<bool, QueryEvaluationError>, Rc<EvalNodeWithStats>) {
        let mut variables = Vec::new();
        let (eval, stats) = self.graph_pattern_evaluator(pattern, &mut variables);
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
        for solution in self.with_expression_errors(eval(from)) {
            match solution {
                // We have found a valid tuple
                Ok(_) => return (Ok(true), stats),
                Err(e) if e.can_be_silent() => {
                    // We keep the first error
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
        pattern: &GraphPattern,
        template: &[TriplePattern],
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QueryTripleIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.graph_pattern_evaluator(pattern, &mut variables);
        let eval = match eval {
            Ok(e) => e,
            Err(e) => return (Err(e), stats),
        };
        let mut bnodes = Vec::new();
        let template = template
            .iter()
            .filter_map(|t| {
                Some(TripleTemplate {
                    subject: TripleTemplateValue::from_term_or_variable(
                        &t.subject,
                        &mut variables,
                        &mut bnodes,
                    )?,
                    predicate: TripleTemplateValue::from_named_node_or_variable(
                        &t.predicate,
                        &mut variables,
                    ),
                    object: TripleTemplateValue::from_term_or_variable(
                        &t.object,
                        &mut variables,
                        &mut bnodes,
                    )?,
                })
            })
            .collect::<Vec<_>>();
        let template_cells = match template.iter().map(|t| self.template_cells(t)).collect() {
            Ok(template_cells) => template_cells,
            Err(e) => return (Err(e), stats),
        };
        let from = match encode_initial_bindings(&self.dataset, &variables, substitutions) {
            Ok(from) => from,
            Err(e) => return (Err(e), stats),
        };
        (
            Ok(QueryTripleIter::new(ConstructIterator {
                eval: self.clone(),
                iter: self.with_expression_errors(eval(from)),
                template_cells,
                template,
                buffered_results: Vec::default(),
                already_emitted_results: RowSet::new(&self.dataset.limits),
                bnodes: Vec::default(),
            })),
            stats,
        )
    }

    /// The parts of the template, or `None` if it gives another triple for each solution
    fn template_cells(
        &self,
        template: &TripleTemplate,
    ) -> Result<Option<[TemplateCell<D::InternalTerm>; 3]>, QueryEvaluationError> {
        let cell = |value: &TripleTemplateValue| {
            Ok::<_, QueryEvaluationError>(match value {
                TripleTemplateValue::Constant(term) => {
                    Some(TemplateCell::Constant(self.encode_term(term.clone())?))
                }
                TripleTemplateValue::Variable(variable) => Some(TemplateCell::Variable(*variable)),
                // We allocate new blank nodes for each solution
                TripleTemplateValue::BlankNode(_) => None,
                #[cfg(feature = "sparql-12")]
                TripleTemplateValue::Triple(_) => None,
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
        pattern: &GraphPattern,
        substitutions: impl IntoIterator<Item = (Variable, Term)>,
    ) -> (
        Result<QueryTripleIter<'a>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut variables = Vec::new();
        let (eval, stats) = self.graph_pattern_evaluator(pattern, &mut variables);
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
                tuples_to_describe: self.with_expression_errors(eval(from)),
                nodes_described: FxHashSet::default(),
                nodes_to_describe: Vec::default(),
                quads: Box::new(empty()),
            })),
            stats,
        )
    }

    /// Returns the errors raised inside of the expressions
    fn with_expression_errors(
        &self,
        mut iter: InternalTuplesIterator<'a, D::InternalTerm>,
    ) -> InternalTuplesIterator<'a, D::InternalTerm> {
        let expression_error = Rc::clone(&self.dataset.expression_error);
        Box::new(from_fn(move || {
            let next = iter.next();
            expression_error
                .take()
                .map_or(next, |error| Some(Err(error)))
        }))
    }

    pub fn graph_pattern_evaluator(
        &self,
        pattern: &GraphPattern,
        encoded_variables: &mut Vec<Variable>,
    ) -> (
        Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        self.first_solutions_evaluator(pattern, encoded_variables, None)
    }

    /// If only the first solutions are needed `needed` is their number
    fn first_solutions_evaluator(
        &self,
        pattern: &GraphPattern,
        encoded_variables: &mut Vec<Variable>,
        needed: Option<usize>,
    ) -> (
        Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError>,
        Rc<EvalNodeWithStats>,
    ) {
        let mut stat_children = Vec::new();
        let evaluator = self.build_graph_pattern_evaluator(
            pattern,
            encoded_variables,
            &mut stat_children,
            needed,
        );
        let stats = self.stats(pattern, stat_children);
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

    fn stats(
        &self,
        pattern: &GraphPattern,
        children: Vec<Rc<EvalNodeWithStats>>,
    ) -> Rc<EvalNodeWithStats> {
        Rc::new(EvalNodeWithStats {
            // Formatting recurses per IN item, so only when explaining.
            label: if self.explain {
                eval_node_label(pattern)
            } else {
                String::new()
            },
            children,
            exec_count: Cell::new(0),
            exec_duration: Cell::new(self.run_stats.then(DayTimeDuration::default)),
        })
    }

    fn build_graph_pattern_evaluator(
        &self,
        pattern: &GraphPattern,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
        needed: Option<usize>,
    ) -> Result<InternalTupleEvaluator<'a, D::InternalTerm>, QueryEvaluationError> {
        Ok(match pattern {
            GraphPattern::Values {
                variables,
                bindings,
            } => {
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
                                        GroundTerm::NamedNode(node) => {
                                            self.encode_term(node.clone())
                                        }
                                        GroundTerm::Literal(literal) => {
                                            self.encode_term(literal.clone())
                                        }
                                        #[cfg(feature = "sparql-12")]
                                        GroundTerm::Triple(triple) => self.encode_triple(triple),
                                    }?,
                                );
                            }
                        }
                        Ok(result)
                    })
                    .collect::<Result<Vec<_>, QueryEvaluationError>>()?;
                Rc::new(move |from| {
                    Box::new(
                        encoded_tuples
                            .iter()
                            .filter_map(move |t| from.combine_with(t))
                            .map(Ok)
                            .collect::<Vec<_>>()
                            .into_iter(),
                    )
                })
            }
            GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            } => {
                let subject_selector = TupleSelector::from_ground_term_pattern(
                    subject,
                    encoded_variables,
                    &self.dataset,
                )?;
                let predicate_selector = TupleSelector::from_named_node_pattern(
                    predicate,
                    encoded_variables,
                    &self.dataset,
                )?;
                let object_selector = TupleSelector::from_ground_term_pattern(
                    object,
                    encoded_variables,
                    &self.dataset,
                )?;
                let graph_name_selector = if let Some(graph_name) = graph_name.as_ref() {
                    Some(TupleSelector::from_named_node_pattern(
                        graph_name,
                        encoded_variables,
                        &self.dataset,
                    )?)
                } else {
                    None
                };
                let dataset = self.dataset.clone();
                Rc::new(move |from| {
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
                    let dataset = dataset.clone();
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
                })
            }
            GraphPattern::Path {
                subject,
                path,
                object,
            } => {
                let subject_selector = TupleSelector::from_ground_term_pattern(
                    subject,
                    encoded_variables,
                    &self.dataset,
                )?;
                let path = self.encode_property_path(path)?;
                let object_selector = TupleSelector::from_ground_term_pattern(
                    object,
                    encoded_variables,
                    &self.dataset,
                )?;
                let dataset = self.dataset.clone();
                Rc::new(move |from| {
                    let input_subject = match subject_selector.get_pattern_value(
                        &from,
                        #[cfg(feature = "sparql-12")]
                        &dataset,
                    ) {
                        Ok(value) => value,
                        Err(e) => return Box::new(once(Err(e))),
                    };
                    let path_eval = PathEvaluator {
                        dataset: dataset.clone(),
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
                        (Some(input_subject), Some(input_object)) => {
                            match path_eval.eval_closed(
                                &path,
                                &input_subject,
                                &input_object,
                                from.graph_name.as_ref(),
                            ) {
                                Ok(true) => Box::new(once(Ok(from))),
                                Ok(false) => Box::new(empty()),
                                Err(e) => Box::new(once(Err(e))),
                            }
                        }
                        (Some(input_subject), None) => {
                            let object_selector = object_selector.clone();
                            #[cfg(feature = "sparql-12")]
                            let dataset = dataset.clone();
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
                            let dataset = dataset.clone();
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
                            let dataset = dataset.clone();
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
                })
            }
            GraphPattern::Graph { graph_name, inner } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                let graph_name_selector = TupleSelector::from_named_node_pattern(
                    graph_name,
                    encoded_variables,
                    &self.dataset,
                )?;
                let dataset = self.dataset.clone();
                Rc::new(move |mut from| {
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
                        let dataset = dataset.clone();
                        let previous_graph_name = take(&mut from.graph_name);
                        Box::new(
                            dataset
                                .internal_named_graphs()
                                .flat_map_ok(move |graph_name| {
                                    let graph_name_selector = graph_name_selector.clone();
                                    #[cfg(feature = "sparql-12")]
                                    let dataset = dataset.clone();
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
                })
            }
            GraphPattern::Join {
                left,
                right,
                algorithm,
            } => {
                let (left, left_stats) = self.graph_pattern_evaluator(left, encoded_variables);
                stat_children.push(left_stats);
                let (right, right_stats) = self.graph_pattern_evaluator(right, encoded_variables);
                stat_children.push(right_stats);
                let left = left?;
                let right = right?;

                match algorithm {
                    JoinAlgorithm::HashBuildLeftProbeRight { keys, equal_values } => {
                        // Without keys and equal values it is a cartesian product
                        let build = left;
                        let probe = right;
                        let keys = keys
                            .iter()
                            .map(|v| encode_variable(encoded_variables, v))
                            .collect::<Vec<_>>();
                        let (build_value, probe_value) = self.equal_value_evaluators(
                            equal_values.as_deref(),
                            encoded_variables,
                            stat_children,
                        )?;
                        let limits = self.dataset.limits.clone();
                        Rc::new(move |from| {
                            let mut solutions = build(from.clone());
                            let mut built = JoinTable::new(&keys, &limits);
                            let error = match built.fill(&mut solutions, build_value.as_ref()) {
                                Ok(()) => None,
                                Err(error) if error.can_be_silent() => Some(error),
                                // We return non-silent errors proactively to abort execution
                                Err(error) => return error_before_drop(error, (built, solutions)),
                            };
                            drop(solutions);
                            if error.is_none() && built.is_empty() {
                                // We don't bother to execute the other side
                                return Box::new(empty());
                            }
                            let mut probe_iter = probe(from).peekable();
                            if probe_iter.peek().is_none() {
                                // We know it's empty and can discard errors
                                return Box::new(empty());
                            }
                            if let Some(error) = error {
                                return Box::new(once(Err(error)));
                            }
                            Box::new(HashJoinIterator::new(
                                probe_iter,
                                probe_value.clone(),
                                built,
                                &limits,
                            ))
                        })
                    }
                }
            }
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => {
                let (left, left_stats) = self.graph_pattern_evaluator(left, encoded_variables);
                stat_children.push(left_stats);
                let left = left?;

                if let GraphPattern::LeftJoin {
                    left: nested_left,
                    right: nested_right,
                    expression,
                    ..
                } = right.as_ref()
                {
                    if nested_left.is_empty_singleton() {
                        // We are in a ForLoopLeftJoin
                        let right =
                            GraphPattern::filter(nested_right.as_ref().clone(), expression.clone());
                        let (right, right_stats) =
                            self.graph_pattern_evaluator(&right, encoded_variables);
                        stat_children.push(right_stats);
                        let right = right?;
                        let limits = self.dataset.limits.clone();
                        return Ok(Rc::new(move |from| {
                            Box::new(ForLoopLeftJoinIterator {
                                right_evaluator: Rc::clone(&right),
                                left_iter: left(from.clone()),
                                current_right: Box::new(empty()),
                                left_tuple_to_yield: None,
                                limits: limits.clone(),
                            })
                        }));
                    }
                }
                if let GraphPattern::Filter { inner, expression } = right.as_ref() {
                    let mut right_children = Vec::new();
                    if let Some(look_up) =
                        self.look_up(inner, expression, encoded_variables, &mut right_children)?
                    {
                        let look_up = Rc::new(look_up);
                        let right_stats = self.stats(right, right_children);
                        stat_children.push(Rc::clone(&right_stats));
                        let run_stats = self.run_stats;
                        return Ok(Rc::new(move |from| {
                            let solutions = Box::new(LookUpJoinIterator::new(
                                left(from.clone()),
                                from,
                                Rc::clone(&look_up),
                            ));
                            if run_stats {
                                Box::new(StatsIterator {
                                    inner: solutions,
                                    stats: Rc::clone(&right_stats),
                                })
                            } else {
                                solutions
                            }
                        }));
                    }
                }
                let (right, right_stats) = self.graph_pattern_evaluator(right, encoded_variables);
                stat_children.push(right_stats);
                let right = right?;
                let limits = self.dataset.limits.clone();
                Rc::new(move |from| {
                    let right = Rc::clone(&right);
                    let limits = limits.clone();
                    Box::new(left(from.clone()).flat_map(move |t| {
                        match t.and_then(|t| {
                            // The right side might not read any quad
                            limits.ensure_alive()?;
                            Ok(t)
                        }) {
                            Ok(t) => right(t),
                            Err(e) => Box::new(once(Err(e))),
                        }
                    }))
                })
            }
            GraphPattern::Minus {
                left,
                right,
                algorithm,
            } => {
                let (left, left_stats) = self.graph_pattern_evaluator(left, encoded_variables);
                stat_children.push(left_stats);
                let (right, right_stats) = self.graph_pattern_evaluator(right, encoded_variables);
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
                        Rc::new(move |from| {
                            let mut solutions = right(from.clone());
                            let mut right = JoinTable::new(&keys, &limits);
                            if let Err(error) = right.fill(&mut solutions, None) {
                                return error_before_drop(error, (right, solutions));
                            }
                            drop(solutions);
                            if right.is_empty() {
                                return left(from);
                            }
                            let limits = limits.clone();
                            Box::new(left(from).filter_map(move |left_tuple| {
                                let is_removed = left_tuple.as_ref().map_or(Ok(false), |tuple| {
                                    let mut candidates = right.candidates(tuple)?;
                                    while let Some(values) = right.next(&mut candidates) {
                                        limits.ensure_alive()?;
                                        if are_compatible_and_not_disjointed(tuple.values(), values)
                                        {
                                            return Ok(true);
                                        }
                                    }
                                    Ok(false)
                                });
                                match is_removed {
                                    Ok(true) => None,
                                    Ok(false) => Some(left_tuple),
                                    Err(error) => Some(Err(error)),
                                }
                            }))
                        })
                    }
                }
            }
            GraphPattern::LeftJoin {
                left,
                right,
                expression,
                algorithm,
            } => {
                let (left, left_stats) = self.graph_pattern_evaluator(left, encoded_variables);
                stat_children.push(left_stats);
                let (right, right_stats) = self.graph_pattern_evaluator(right, encoded_variables);
                stat_children.push(right_stats);
                let left = left?;
                let right = right?;
                let expression = self.effective_boolean_value_expression_evaluator(
                    expression,
                    encoded_variables,
                    stat_children,
                )?;

                match algorithm {
                    LeftJoinAlgorithm::HashBuildRightProbeLeft { keys, equal_values } => {
                        // Real hash join
                        let keys = keys
                            .iter()
                            .map(|v| encode_variable(encoded_variables, v))
                            .collect::<Vec<_>>();
                        let (left_value, right_value) = self.equal_value_evaluators(
                            equal_values.as_deref(),
                            encoded_variables,
                            stat_children,
                        )?;
                        let limits = self.dataset.limits.clone();
                        Rc::new(move |from| {
                            let mut solutions = right(from.clone());
                            let mut right = JoinTable::new(&keys, &limits);
                            if let Err(error) = right.fill(&mut solutions, right_value.as_ref()) {
                                return error_before_drop(error, (right, solutions));
                            }
                            drop(solutions);
                            if right.is_empty() {
                                return left(from);
                            }
                            Box::new(HashLeftJoinIterator {
                                left_iter: left(from),
                                left_value: left_value.clone(),
                                left_tuple: None,
                                right,
                                candidates: JoinCandidates::default(),
                                is_joined: false,
                                expression: Rc::clone(&expression),
                                limits: limits.clone(),
                            })
                        })
                    }
                }
            }
            GraphPattern::Filter { inner, expression } => {
                if let Some(look_up) =
                    self.look_up(inner, expression, encoded_variables, stat_children)?
                {
                    return Ok(Rc::new(move |from| look_up.evaluate(from)));
                }
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                let condition = self.condition(expression, encoded_variables, stat_children)?;
                Rc::new(move |from| condition.filter(child(from)))
            }
            GraphPattern::Union { inner } => {
                let children = inner
                    .iter()
                    .map(|child| {
                        let (child, child_stats) =
                            self.graph_pattern_evaluator(child, encoded_variables);
                        stat_children.push(child_stats);
                        child
                    })
                    .collect::<Result<Vec<_>, _>>()?;

                Rc::new(move |from| {
                    Box::new(UnionIterator {
                        plans: children.clone(),
                        input: from,
                        current_iterator: Box::new(empty()),
                        current_plan: 0,
                    })
                })
            }
            GraphPattern::Extend {
                inner,
                variable,
                expression,
            } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;

                let position = encode_variable(encoded_variables, variable);
                if let Some(expression) = self.internal_expression_evaluator(
                    expression,
                    encoded_variables,
                    stat_children,
                )? {
                    return Ok(Rc::new(move |from| {
                        let expression = Rc::clone(&expression);
                        Box::new(child(from).map(move |tuple| {
                            let mut tuple = tuple?;
                            if let Some(value) = expression(&tuple) {
                                tuple.set(position, value);
                            }
                            Ok(tuple)
                        }))
                    }));
                }

                let expression =
                    self.expression_evaluator(expression, encoded_variables, stat_children)?;
                let dataset = self.dataset.clone();
                Rc::new(move |from| {
                    let expression = Rc::clone(&expression);
                    let dataset = dataset.clone();
                    Box::new(child(from).map(move |tuple| {
                        let mut tuple = tuple?;
                        if let Some(value) = expression(&tuple) {
                            tuple.set(position, dataset.internalize_expression_term(value)?);
                        }
                        Ok(tuple)
                    }))
                })
            }
            GraphPattern::OrderBy { inner, expression } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                let by = expression
                    .iter()
                    .map(|comp| {
                        Ok(match comp {
                            OrderExpression::Asc(expression) => {
                                ComparatorFunction::Asc(self.expression_evaluator(
                                    expression,
                                    encoded_variables,
                                    stat_children,
                                )?)
                            }
                            OrderExpression::Desc(expression) => {
                                ComparatorFunction::Desc(self.expression_evaluator(
                                    expression,
                                    encoded_variables,
                                    stat_children,
                                )?)
                            }
                        })
                    })
                    .collect::<Result<Vec<_>, QueryEvaluationError>>()?;
                let limits = self.dataset.limits.clone();
                Rc::new(move |from| {
                    // A projection might drop solutions that conflict with the already bound variables
                    let needed = needed.filter(|_| from.is_empty());
                    let graph_name = from.graph_name.clone();
                    let mut sorter = Sorter::new(needed, &limits);
                    let mut solutions = child(from);
                    let collected = solutions.try_for_each(|tuple| {
                        let tuple = tuple?;
                        sorter.push(tuple.values(), |key| {
                            for comp in &by {
                                let start = key.len();
                                match comp {
                                    ComparatorFunction::Asc(expression) => {
                                        write_sort_key(expression(&tuple).as_ref(), key);
                                    }
                                    ComparatorFunction::Desc(expression) => {
                                        write_sort_key(expression(&tuple).as_ref(), key);
                                        for byte in &mut key[start..] {
                                            *byte = !*byte;
                                        }
                                    }
                                }
                            }
                        })
                    });
                    if let Err(error) = collected {
                        return error_before_drop(error, (sorter, solutions));
                    }
                    drop(solutions);
                    Box::new(sorter.finish().map(move |values| {
                        Ok(InternalTuple {
                            inner: values?,
                            graph_name: graph_name.clone(),
                        })
                    }))
                })
            }
            GraphPattern::Distinct { inner } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                let terms = DifferentTerms::new(inner, encoded_variables, &self.dataset)?;
                let dataset = self.dataset.clone();
                Rc::new(move |from| {
                    let terms = terms.as_ref();
                    if let Some(terms) = terms.and_then(|terms| terms.evaluate(&from, &dataset)) {
                        return terms;
                    }
                    let mut already_seen = RowSet::new(&dataset.limits);
                    Box::new(child(from).filter_map(move |tuple| {
                        let is_new = tuple.as_ref().map_or(Ok(true), |tuple| {
                            Ok(already_seen.insert(0, tuple.values())?.1)
                        });
                        match is_new {
                            Ok(true) => Some(tuple),
                            Ok(false) => None,
                            Err(error) => Some(Err(error)),
                        }
                    }))
                })
            }
            GraphPattern::Reduced { inner } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                Rc::new(move |from| {
                    Box::new(ConsecutiveDeduplication {
                        inner: child(from),
                        current: None,
                    })
                })
            }
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => {
                let needed = length.and_then(|length| start.checked_add(length));
                let (child, child_stats) =
                    self.first_solutions_evaluator(inner, encoded_variables, needed);
                stat_children.push(child_stats);
                let mut child = child?;
                #[expect(clippy::shadow_same)]
                let start = *start;
                if start > 0 {
                    child = Rc::new(move |from| {
                        // We don't use Iterator::skip because it would skip the errors too
                        let mut to_skip = start;
                        Box::new(child(from).filter(move |tuple| {
                            if to_skip == 0 || tuple.is_err() {
                                return true;
                            }
                            to_skip -= 1;
                            false
                        }))
                    });
                }
                if let Some(length) = *length {
                    child = Rc::new(move |from| Box::new(child(from).take(length)));
                }
                child
            }
            GraphPattern::Project { inner, variables } => {
                let mut inner_encoded_variables = variables.clone();
                let (child, child_stats) =
                    self.first_solutions_evaluator(inner, &mut inner_encoded_variables, needed);
                stat_children.push(child_stats);
                let child = child?;
                let mapping = variables
                    .iter()
                    .enumerate()
                    .map(|(new_variable, variable)| {
                        (new_variable, encode_variable(encoded_variables, variable))
                    })
                    .collect::<Rc<[(usize, usize)]>>();
                Rc::new(move |from| {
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
                                        if let Some(existing_value) = output_tuple.get(*output_key)
                                        {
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
                })
            }
            GraphPattern::Group {
                inner,
                aggregates,
                variables,
            } => {
                let (child, child_stats) = self.graph_pattern_evaluator(inner, encoded_variables);
                stat_children.push(child_stats);
                let child = child?;
                let key_variables = variables
                    .iter()
                    .map(|k| encode_variable(encoded_variables, k))
                    .collect::<Rc<[_]>>();
                let aggregate_builders = aggregates
                    .iter()
                    .map(|(_, aggregate)| {
                        self.aggregate_builder(aggregate, encoded_variables, stat_children)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let aggregate_variables = aggregates
                    .iter()
                    .map(|(variable, _)| encode_variable(encoded_variables, variable))
                    .collect::<Rc<[_]>>();
                let counted = CountedGroups::new(
                    inner,
                    variables,
                    aggregates,
                    encoded_variables,
                    &self.dataset,
                )?;
                let dataset = self.dataset.clone();
                Rc::new(move |from| {
                    let counted = counted.as_ref();
                    if let Some(groups) =
                        counted.and_then(|groups| groups.evaluate(&from, &dataset))
                    {
                        return groups;
                    }
                    let limits = &dataset.limits;
                    let mut groups = RowSet::new(limits);
                    let mut aggregates = aggregate_builders
                        .iter()
                        .map(|builder| builder(limits))
                        .collect::<Vec<_>>();
                    let mut find_group = |tuple: &InternalTuple<_>, key: &mut Vec<_>| {
                        key.clear();
                        key.extend(key_variables.iter().map(|v| tuple.get(*v).cloned()));
                        groups.insert(0, key)
                    };
                    let mut key = Vec::with_capacity(key_variables.len());
                    let mut solutions = child(from.clone());
                    let grouped = (|| {
                        if key_variables.is_empty() {
                            // There is always a single group if there is no GROUP BY
                            find_group(&from, &mut key)?;
                            for aggregate in &mut aggregates {
                                aggregate.add_group()?;
                            }
                        }
                        for tuple in &mut solutions {
                            let tuple = tuple?;
                            let (group, is_new) = if key_variables.is_empty() {
                                (0, false)
                            } else {
                                find_group(&tuple, &mut key)?
                            };
                            for aggregate in &mut aggregates {
                                if is_new {
                                    aggregate.add_group()?;
                                }
                                aggregate.accumulate(group, &tuple)?;
                            }
                        }
                        Ok(())
                    })();
                    if let Err(error) = grouped {
                        return error_before_drop(error, (groups, aggregates, solutions));
                    }
                    drop(solutions);
                    let key_variables = Rc::clone(&key_variables);
                    let aggregate_variables = Rc::clone(&aggregate_variables);
                    let dataset = dataset.clone();
                    Box::new((0..groups.len()).map(move |group| {
                        dataset.limits.ensure_alive()?;
                        // The variables and the graph of the outer part of a for loop are kept
                        let mut result = from.clone();
                        for (variable, value) in key_variables.iter().zip(groups.get(group)) {
                            if let Some(value) = value {
                                result.set(*variable, value.clone());
                            }
                        }
                        for (aggregate, variable) in
                            aggregates.iter_mut().zip(&*aggregate_variables)
                        {
                            let value = aggregate.finish(group);
                            dataset.limits.ensure_alive()?;
                            if let Some(value) = value {
                                result.set(*variable, dataset.internalize_expression_term(value)?);
                            }
                        }
                        Ok(result)
                    }))
                })
            }
            GraphPattern::Service {
                name,
                inner,
                silent,
            } => {
                #[expect(clippy::shadow_same)]
                let silent = *silent;
                let service_name =
                    TupleSelector::from_named_node_pattern(name, encoded_variables, &self.dataset)?;
                inner.lookup_used_variables(&mut |v| {
                    encode_variable(encoded_variables, v);
                }); // We fill "encoded_variables"
                let graph_pattern = spargebra::algebra::GraphPattern::from(inner.as_ref());
                let variables = Rc::from(encoded_variables.as_slice());
                let eval = self.clone();
                Rc::new(move |from| {
                    match eval.evaluate_service(
                        &service_name,
                        &graph_pattern,
                        Rc::clone(&variables),
                        &from,
                    ) {
                        Ok(result) => Box::new(result.filter_map(move |binding| {
                            binding
                                // In this order it keeps the graph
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
                })
            }
        })
    }

    fn evaluate_service(
        &self,
        service_name: &TupleSelector<D::InternalTerm>,
        graph_pattern: &spargebra::algebra::GraphPattern,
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
                .handle(&service_name, graph_pattern, self.base_iri.as_deref())?;
        Ok(encode_bindings(self.dataset.clone(), variables, iter))
    }

    fn aggregate_builder(
        &self,
        expression: &AggregateExpression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<AggregateBuilder<'a, D::InternalTerm>, QueryEvaluationError> {
        let (name, distinct, expr) = match expression {
            AggregateExpression::CountSolutions { distinct } => {
                return Ok(count_solutions(*distinct));
            }
            AggregateExpression::FunctionCall {
                name,
                distinct,
                expr,
            } => (name, *distinct, expr),
        };
        if *name == AggregateFunction::Count {
            if let Some(evaluator) =
                self.internal_expression_evaluator(expr, encoded_variables, stat_children)?
            {
                return Ok(count(evaluator, |_| 0, distinct));
            }
        }
        let evaluator = self.expression_evaluator(expr, encoded_variables, stat_children)?;
        Ok(match name {
            AggregateFunction::Count => count(evaluator, text_size, distinct),
            AggregateFunction::Sum => accumulate(evaluator, distinct, SumAccumulator::default),
            AggregateFunction::Min => accumulate(evaluator, distinct, MinAccumulator::default),
            AggregateFunction::Max => accumulate(evaluator, distinct, MaxAccumulator::default),
            AggregateFunction::Avg => accumulate(evaluator, distinct, AvgAccumulator::default),
            AggregateFunction::Sample => sample(evaluator),
            AggregateFunction::GroupConcat { separator } => {
                let separator = Rc::<str>::from(separator.as_deref().unwrap_or(" "));
                let limits = self.dataset.limits.clone();
                accumulate(evaluator, distinct, move || {
                    GroupConcatAccumulator::new(Rc::clone(&separator), limits.clone())
                })
            }
            AggregateFunction::Custom(function_name) => {
                let Some(function) = self.custom_aggregate_functions.get(function_name) else {
                    return Err(QueryEvaluationError::UnsupportedCustomFunction(
                        function_name.clone(),
                    ));
                };
                let function = Arc::clone(function);
                accumulate(evaluator, distinct, move || CustomAccumulator(function()))
            }
        })
    }

    fn condition(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<Condition<'a, D::InternalTerm>, QueryEvaluationError> {
        Ok(Condition {
            evaluator: self.effective_boolean_value_expression_evaluator(
                expression,
                encoded_variables,
                stat_children,
            )?,
            error: Rc::clone(&self.dataset.expression_error),
        })
    }

    /// `None` if the filter does not tell what to read
    fn look_up(
        &self,
        pattern: &GraphPattern,
        filter: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<Option<LookUp<'a, D::InternalTerm>>, QueryEvaluationError> {
        let (known, others) = split_known_values(pattern, filter);
        if known.is_empty() {
            return Ok(None);
        }
        let (read, stats) = self.graph_pattern_evaluator(pattern, encoded_variables);
        stat_children.push(stats);
        let read = read?;
        let mut variables = Vec::new();
        pattern.lookup_used_variables(&mut |v| {
            variables.push(encode_variable(encoded_variables, v));
        });
        let subject = match pattern {
            GraphPattern::QuadPattern { subject, .. } | GraphPattern::Path { subject, .. } => {
                match subject {
                    GroundTermPattern::NamedNode(_) | GroundTermPattern::Literal(_) => {
                        LookUpSubject::Constant
                    }
                    GroundTermPattern::Variable(v) => {
                        LookUpSubject::Variable(encode_variable(encoded_variables, v))
                    }
                    #[cfg(feature = "sparql-12")]
                    GroundTermPattern::Triple(_) => LookUpSubject::Other,
                }
            }
            _ => LookUpSubject::Other,
        };
        let known_conditions = Expression::and_all(known.iter().map(|k| k.condition.clone()));
        let known_conditions =
            self.condition(&known_conditions, encoded_variables, stat_children)?;
        let other_conditions = if others.is_empty() {
            None
        } else {
            let others = Expression::and_all(others.into_iter().cloned());
            Some(self.condition(&others, encoded_variables, stat_children)?)
        };
        let known = known
            .into_iter()
            .map(|known| {
                Ok(KnownVariable {
                    variable: encode_variable(encoded_variables, known.variable),
                    value: self.known_value(&known, encoded_variables, stat_children)?,
                })
            })
            .collect::<Result<Vec<_>, QueryEvaluationError>>()?;
        Ok(Some(LookUp {
            pattern: LookUpPattern {
                read,
                variables,
                subject,
            },
            known,
            known_conditions,
            other_conditions,
            limits: self.dataset.limits.clone(),
            last_read: RefCell::new(None),
        }))
    }

    fn known_value(
        &self,
        known: &sparopt::KnownValue<'_>,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<KnownValue<'a, D::InternalTerm>, QueryEvaluationError> {
        let constants = known
            .values
            .iter()
            .map(|value| match value {
                Expression::NamedNode(node) => Some(self.encode_term(node.clone())),
                Expression::Literal(literal) => Some(self.encode_term(literal.clone())),
                _ => None,
            })
            .collect::<Option<Result<Rc<[_]>, _>>>();
        if let Some(constants) = constants {
            return Ok(KnownValue::Constants(constants?));
        }
        let [value] = known.values[..] else {
            unreachable!("Only constants are alternatives of each other")
        };
        let variable_hash = self.value_hash_evaluator(
            &known.variable.clone().into(),
            known.is_same_term,
            encoded_variables,
            stat_children,
        )?;
        let is_same_term = known.is_same_term;
        let dataset = self.dataset.clone();
        let internal_value =
            self.internal_expression_evaluator(value, encoded_variables, stat_children)?;
        let value: ExpressionEvaluator<'a, _, _> = if let Some(value) = internal_value {
            Rc::new(move |tuple| {
                let term = value(tuple)?;
                if is_same_term {
                    return Some(ComputedValue::Term(term));
                }
                let value = dataset.externalize_expression_term(term.clone()).ok()?;
                Some(if is_only_equal_to_itself(&value) {
                    ComputedValue::Term(term)
                } else {
                    ComputedValue::Comparable(ValueHash::new(&value, false)?)
                })
            })
        } else {
            let value = self.expression_evaluator(value, encoded_variables, stat_children)?;
            Rc::new(move |tuple| {
                let value = value(tuple)?;
                Some(if is_same_term || is_only_equal_to_itself(&value) {
                    ComputedValue::Term(dataset.internalize_expression_term(value).ok()?)
                } else {
                    ComputedValue::Comparable(ValueHash::new(&value, false)?)
                })
            })
        };
        Ok(KnownValue::Computed {
            value,
            variable_hash,
        })
    }

    /// Two solutions with equal values have a hash in common
    fn value_hash_evaluator(
        &self,
        expression: &Expression,
        is_same_term: bool,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, ValueHash>,
        QueryEvaluationError,
    > {
        let value = self.expression_evaluator(expression, encoded_variables, stat_children)?;
        Ok(Rc::new(move |tuple| {
            ValueHash::new(&value(tuple)?, is_same_term)
        }))
    }

    /// For the solutions of the left side and for the ones of the right side of a join
    #[expect(clippy::type_complexity)]
    fn equal_value_evaluators(
        &self,
        equal_values: Option<&EqualValues>,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        (
            Option<ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, ValueHash>>,
            Option<ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, ValueHash>>,
        ),
        QueryEvaluationError,
    > {
        let Some(EqualValues {
            left,
            right,
            is_same_term,
        }) = equal_values
        else {
            return Ok((None, None));
        };
        let mut evaluator = |value| {
            self.value_hash_evaluator(value, *is_same_term, encoded_variables, stat_children)
        };
        Ok((Some(evaluator(left)?), Some(evaluator(right)?)))
    }

    #[expect(clippy::type_complexity)]
    fn internal_expression_evaluator(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        Option<Rc<dyn Fn(&InternalTuple<D::InternalTerm>) -> Option<D::InternalTerm> + 'a>>,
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
    ) -> Result<ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, bool>, QueryEvaluationError>
    {
        // TODO: avoid dyn?
        if let Some(eval) =
            self.internal_expression_evaluator(expression, encoded_variables, stat_children)?
        {
            let dataset = self.dataset.clone();
            return Ok(Rc::new(move |tuple| {
                dataset
                    .internal_term_effective_boolean_value(eval(tuple)?)
                    .ok()?
            }));
        }
        let eval = self.expression_evaluator(expression, encoded_variables, stat_children)?;
        Ok(Rc::new(move |tuple| eval(tuple)?.effective_boolean_value()))
    }

    /// Evaluate an expression and return an explicit ExpressionTerm
    pub(crate) fn expression_evaluator(
        &self,
        expression: &Expression,
        encoded_variables: &mut Vec<Variable>,
        stat_children: &mut Vec<Rc<EvalNodeWithStats>>,
    ) -> Result<
        ExpressionEvaluator<'a, InternalTuple<D::InternalTerm>, ExpressionTerm>,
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

    fn encode_property_path(
        &self,
        path: &PropertyPathExpression,
    ) -> Result<Rc<PropertyPath<D::InternalTerm>>, QueryEvaluationError> {
        Ok(Rc::new(match path {
            PropertyPathExpression::NamedNode(node) => {
                PropertyPath::Path(self.encode_term(node.clone())?)
            }
            PropertyPathExpression::Reverse(p) => {
                PropertyPath::Reverse(self.encode_property_path(p)?)
            }
            PropertyPathExpression::Sequence(a, b) => {
                PropertyPath::Sequence(self.encode_property_path(a)?, self.encode_property_path(b)?)
            }
            PropertyPathExpression::Alternative(a, b) => PropertyPath::Alternative(
                self.encode_property_path(a)?,
                self.encode_property_path(b)?,
            ),
            PropertyPathExpression::ZeroOrMore(p) => {
                PropertyPath::ZeroOrMore(self.encode_property_path(p)?)
            }
            PropertyPathExpression::OneOrMore(p) => {
                PropertyPath::OneOrMore(self.encode_property_path(p)?)
            }
            PropertyPathExpression::ZeroOrOne(p) => {
                PropertyPath::ZeroOrOne(self.encode_property_path(p)?)
            }
            PropertyPathExpression::NegatedPropertySet(ps) => PropertyPath::NegatedPropertySet(
                ps.iter()
                    .map(|p| self.encode_term(p.clone()))
                    .collect::<Result<Rc<[_]>, _>>()?,
            ),
        }))
    }
}

impl<'a, D: QueryableDataset<'a>> Clone for SimpleEvaluator<'a, D> {
    fn clone(&self) -> Self {
        Self {
            dataset: self.dataset.clone(),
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
        plan: &GraphPattern,
    ) -> Result<impl Fn(&InternalTuple<D::InternalTerm>) -> bool + 'a, QueryEvaluationError> {
        let (eval, stats) = self
            .evaluator
            .graph_pattern_evaluator(plan, self.encoded_variables);
        self.stat_children.push(stats);
        let eval = eval?;
        let expression_error = Rc::clone(&self.evaluator.dataset.expression_error);
        Ok(move |tuple: &InternalTuple<D::InternalTerm>| {
            match eval(tuple.clone()).next() {
                Some(Ok(_)) => true,
                Some(Err(error)) => {
                    // The result does not matter, the error is going to be returned instead
                    expression_error.borrow_mut().get_or_insert(error);
                    false
                }
                None => false,
            }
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
    ) -> impl Fn(ExpressionTerm) -> Option<Self::Term> + 'a {
        let dataset = self.evaluator.dataset.clone();
        move |t| dataset.internalize_expression_term(t).ok()
    }

    fn build_externalize_expression_term(
        &mut self,
    ) -> impl Fn(Self::Term) -> Option<ExpressionTerm> + 'a {
        let dataset = self.evaluator.dataset.clone();
        move |t| dataset.externalize_expression_term(t).ok()
    }

    fn build_externalize_term(&mut self) -> impl Fn(Self::Term) -> Option<Term> + 'a {
        let dataset = self.evaluator.dataset.clone();
        move |t| dataset.externalize_term(t).ok()
    }

    fn now(&mut self) -> DateTime {
        self.evaluator.now
    }

    fn base_iri(&mut self) -> Option<Arc<Iri<String>>> {
        self.evaluator.base_iri.as_ref().map(Arc::clone)
    }

    fn custom_functions(&mut self) -> &CustomFunctionRegistry {
        &self.evaluator.custom_functions
    }
}

#[cfg(feature = "sparql-12")]
type LanguageWithMaybeBaseDirection = (String, Option<BaseDirection>);

#[cfg(feature = "sparql-12")]
fn to_string_and_language(
    term: ExpressionTerm,
) -> Option<(String, Option<LanguageWithMaybeBaseDirection>)> {
    match term {
        ExpressionTerm::StringLiteral(value) => Some((value, None)),
        ExpressionTerm::LangStringLiteral { value, language } => {
            Some((value, Some((language, None))))
        }
        ExpressionTerm::DirLangStringLiteral {
            value,
            language,
            direction,
        } => Some((value, Some((language, Some(direction))))),
        _ => None,
    }
}

#[cfg(not(feature = "sparql-12"))]
fn to_string_and_language(term: ExpressionTerm) -> Option<(String, Option<String>)> {
    match term {
        ExpressionTerm::StringLiteral(value) => Some((value, None)),
        ExpressionTerm::LangStringLiteral { value, language } => Some((value, Some(language))),
        _ => None,
    }
}

#[cfg(feature = "sparql-12")]
fn build_plain_literal(
    value: String,
    language: Option<LanguageWithMaybeBaseDirection>,
) -> ExpressionTerm {
    if let Some((language, direction)) = language {
        if let Some(direction) = direction {
            ExpressionTerm::DirLangStringLiteral {
                value,
                language,
                direction,
            }
        } else {
            ExpressionTerm::LangStringLiteral { value, language }
        }
    } else {
        ExpressionTerm::StringLiteral(value)
    }
}

#[cfg(not(feature = "sparql-12"))]
fn build_plain_literal(value: String, language: Option<String>) -> ExpressionTerm {
    if let Some(language) = language {
        ExpressionTerm::LangStringLiteral { value, language }
    } else {
        ExpressionTerm::StringLiteral(value)
    }
}

fn decode_bindings<'a, D: QueryableDataset<'a>>(
    dataset: EvalDataset<'a, D>,
    iter: InternalTuplesIterator<'a, D::InternalTerm>,
    variables: Arc<[Variable]>,
) -> QuerySolutionIter<'a> {
    let tuple_size = variables.len();
    QuerySolutionIter::from_cells(
        variables,
        dataset.limits.clone(),
        Box::new(iter.map(move |values| {
            let mut result = vec![None; tuple_size];
            for (i, value) in values?.iter().enumerate() {
                if let Some(term) = value {
                    result[i] = Some(
                        dataset
                            .dataset
                            .externalize_solution_term(term)
                            .map_err(|e| QueryEvaluationError::Dataset(Box::new(e)))?,
                    )
                }
            }
            Ok(result)
        })),
    )
}

// this is used to encode results from a BindingIterator into an InternalTuplesIterator. This happens when SERVICE clauses are evaluated
fn encode_bindings<'a, D: QueryableDataset<'a>>(
    dataset: EvalDataset<'a, D>,
    variables: Rc<[Variable]>,
    iter: QuerySolutionIter<'a>,
) -> InternalTuplesIterator<'a, D::InternalTerm> {
    Box::new(iter.map(move |solution| {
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
    fn accumulate(&mut self, element: ExpressionTerm) {
        let Some(sum) = &self.sum else {
            return;
        };
        self.sum = if let Some(operands) = NumericBinaryOperands::new(sum.clone(), element) {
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
    fn accumulate(&mut self, element: ExpressionTerm) {
        self.sum.accumulate(element);
        self.count += 1;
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
#[expect(clippy::option_option)]
struct MinAccumulator {
    min: Option<Option<ExpressionTerm>>,
}

impl Accumulator for MinAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) {
        if let Some(min) = &self.min {
            if cmp_terms(Some(&element), min.as_ref()) == Ordering::Less {
                self.min = Some(Some(element));
            }
        } else {
            self.min = Some(Some(element))
        }
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.min.take()?
    }

    fn text_size(&self) -> usize {
        self.min.iter().flatten().map(text_size).sum()
    }
}

#[derive(Default)]
#[expect(clippy::option_option)]
struct MaxAccumulator {
    max: Option<Option<ExpressionTerm>>,
}

impl Accumulator for MaxAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) {
        if let Some(max) = &self.max {
            if cmp_terms(Some(&element), max.as_ref()) == Ordering::Greater {
                self.max = Some(Some(element))
            }
        } else {
            self.max = Some(Some(element))
        }
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        self.max.take()?
    }

    fn text_size(&self) -> usize {
        self.max.iter().flatten().map(text_size).sum()
    }
}

// Use bounded allocations, including when one input or the separator is large.
// The order and contents of the solutions are unchanged. Do not expose a prefix:
// a later value may invalidate the entire group.
const CONCAT_BLOCK: usize = 64 * 1024;

struct GroupConcatAccumulator {
    blocks: Vec<String>,
    valid: bool,
    separator: Rc<str>,
    limits: Limits,
}

impl GroupConcatAccumulator {
    fn new(separator: Rc<str>, limits: Limits) -> Self {
        Self {
            blocks: Vec::new(),
            valid: true,
            separator,
            limits,
        }
    }

    fn append(&mut self, mut text: &str) {
        while !text.is_empty() {
            if self.limits.ensure_alive().is_err() {
                self.valid = false;
                return;
            }
            let Some(block) = self.blocks.last_mut() else {
                return;
            };
            let mut n = (CONCAT_BLOCK - block.len()).min(text.len());
            while !text.is_char_boundary(n) {
                n -= 1;
            }
            if n == 0 {
                self.blocks.push(String::new());
                continue;
            }
            block.push_str(&text[..n]);
            text = &text[n..];
        }
    }
}

impl Accumulator for GroupConcatAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) {
        if !self.valid {
            return;
        }
        let Some((value, _)) = to_string_and_language(element) else {
            self.valid = false;
            return;
        };
        if self.blocks.is_empty() {
            self.blocks.push(String::new());
        } else {
            self.append(&Rc::clone(&self.separator));
        }
        self.append(&value);
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        if !self.valid {
            return None;
        }
        let result = if self.blocks.len() <= 1 {
            self.blocks.pop().unwrap_or_default()
        } else {
            let mut result = String::with_capacity(self.blocks.iter().map(String::len).sum());
            for block in &self.blocks {
                self.limits.ensure_alive().ok()?;
                result.push_str(block);
            }
            result
        };
        Some(build_plain_literal(result, None))
    }

    fn text_size(&self) -> usize {
        self.blocks.len().saturating_sub(1) * CONCAT_BLOCK
            + self.blocks.last().map_or(0, String::capacity)
            + self.blocks.capacity() * size_of::<String>()
    }
}

struct CustomAccumulator(Box<dyn AggregateFunctionAccumulator + Send + Sync>);

impl Accumulator for CustomAccumulator {
    fn accumulate(&mut self, element: ExpressionTerm) {
        self.0.accumulate(element.into())
    }

    fn finish(&mut self) -> Option<ExpressionTerm> {
        Some(self.0.finish()?.into())
    }
}

pub fn encode_variable(variables: &mut Vec<Variable>, variable: &Variable) -> usize {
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
pub fn cmp_terms(a: Option<&ExpressionTerm>, b: Option<&ExpressionTerm>) -> Ordering {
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
pub enum LiteralSortKey<'a> {
    Numeric(NumericSortKey),
    Calendar(NamedNodeRef<'static>, i128, bool),
    #[cfg(feature = "sep-0002")]
    Duration(i128, Decimal),
    Lexical(
        &'a str,
        NamedNodeRef<'a>,
        Option<&'a str>,
        Option<&'static str>,
    ),
}

impl<'a> LiteralSortKey<'a> {
    pub fn new(term: &'a ExpressionTerm) -> Self {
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
                Self::Lexical(value, datatype.as_ref(), None, None)
            }
            ExpressionTerm::BlankNode(_) | ExpressionTerm::NamedNode(_) => {
                unreachable!("expected a literal")
            }
            #[cfg(feature = "sparql-12")]
            ExpressionTerm::Triple(_) => unreachable!("expected a literal"),
        }
    }

    fn calendar(datatype: NamedNodeRef<'static>, bytes: [u8; 18]) -> Self {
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

pub enum NumericSortKey {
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

pub fn cmp_decimal_and_double(decimal: Decimal, double: Double) -> Ordering {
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

pub enum TupleSelector<T> {
    Constant(T),
    Variable(usize),
    #[cfg(feature = "sparql-12")]
    TriplePattern(Rc<TripleTupleSelector<T>>),
}

impl<T> TupleSelector<T> {
    pub fn from_ground_term_pattern<'a>(
        term_pattern: &GroundTermPattern,
        variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(match term_pattern {
            GroundTermPattern::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            GroundTermPattern::NamedNode(term) => {
                Self::Constant(dataset.internalize_term(term.as_ref().into())?)
            }
            GroundTermPattern::Literal(term) => {
                Self::Constant(dataset.internalize_term(term.as_ref().into())?)
            }
            #[cfg(feature = "sparql-12")]
            GroundTermPattern::Triple(triple) => {
                match (
                    Self::from_ground_term_pattern(&triple.subject, variables, dataset)?,
                    Self::from_named_node_pattern(&triple.predicate, variables, dataset)?,
                    Self::from_ground_term_pattern(&triple.object, variables, dataset)?,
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

    pub fn from_named_node_pattern<'a>(
        named_node_pattern: &NamedNodePattern,
        variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Self, QueryEvaluationError> {
        Ok(match named_node_pattern {
            NamedNodePattern::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            NamedNodePattern::NamedNode(term) => {
                Self::Constant(dataset.internalize_term(term.as_ref().into())?)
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
pub struct TripleTupleSelector<T> {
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

fn are_compatible<T: Eq>(a: &[Option<T>], b: &[Option<T>]) -> bool {
    a.iter().zip(b).all(|(a, b)| match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    })
}

fn are_compatible_and_not_disjointed<T: Eq>(a: &[Option<T>], b: &[Option<T>]) -> bool {
    are_compatible(a, b) && a.iter().zip(b).any(|(a, b)| a.is_some() && b.is_some())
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
}

struct PathEvaluator<'a, D: QueryableDataset<'a>> {
    dataset: EvalDataset<'a, D>,
}

impl<'a, D: QueryableDataset<'a>> PathEvaluator<'a, D> {
    fn eval_closed(
        &self,
        path: &PropertyPath<D::InternalTerm>,
        start: &D::InternalTerm,
        end: &D::InternalTerm,
        graph_name: Option<&D::InternalTerm>,
    ) -> Result<bool, QueryEvaluationError> {
        Ok(match path {
            PropertyPath::Path(p) => self
                .dataset
                .internal_quads_for_pattern(Some(start), Some(p), Some(end), Some(graph_name))
                .next()
                .transpose()?
                .is_some(),
            PropertyPath::Reverse(p) => self.eval_closed(p, end, start, graph_name)?,
            PropertyPath::Sequence(a, b) => self
                .eval_from(a, start, graph_name)
                .find_map(|middle| {
                    middle
                        .and_then(|middle| {
                            Ok(self.eval_closed(b, &middle, end, graph_name)?.then_some(()))
                        })
                        .transpose()
                })
                .transpose()?
                .is_some(),
            PropertyPath::Alternative(a, b) => {
                self.eval_closed(a, start, end, graph_name)?
                    || self.eval_closed(b, start, end, graph_name)?
            }
            PropertyPath::ZeroOrMore(p) => {
                if start == end {
                    true
                } else {
                    look_in_transitive_closure(
                        &self.dataset.limits,
                        self.eval_from(p, start, graph_name),
                        move |e| self.eval_from(p, &e, graph_name),
                        end,
                    )?
                }
            }
            PropertyPath::OneOrMore(p) => look_in_transitive_closure(
                &self.dataset.limits,
                self.eval_from(p, start, graph_name),
                move |e| self.eval_from(p, &e, graph_name),
                end,
            )?,
            PropertyPath::ZeroOrOne(p) => {
                if start == end {
                    true
                } else {
                    self.eval_closed(p, start, end, graph_name)?
                }
            }
            PropertyPath::NegatedPropertySet(ps) => self
                .dataset
                .internal_quads_for_pattern(Some(start), None, Some(end), Some(graph_name))
                .find_map(move |t| match t {
                    Ok(t) => {
                        if ps.contains(&t.predicate) {
                            None
                        } else {
                            Some(Ok(()))
                        }
                    }
                    Err(e) => Some(Err(e)),
                })
                .transpose()?
                .is_some(),
        })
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
            PropertyPath::Alternative(a, b) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_from(a, start, graph_name)
                    .chain(self.eval_from(b, start, graph_name)),
            )),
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
                // There is a single solution even if there are multiple matching predicates
                Box::new(deduplicate(
                    &self.dataset.limits,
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
                ))
            }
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
            PropertyPath::Alternative(a, b) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_to(a, end, graph_name)
                    .chain(self.eval_to(b, end, graph_name)),
            )),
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
                // There is a single solution even if there are multiple matching predicates
                Box::new(deduplicate(
                    &self.dataset.limits,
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
                ))
            }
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
            PropertyPath::Alternative(a, b) => Box::new(deduplicate(
                &self.dataset.limits,
                self.eval_open(a, graph_name)
                    .chain(self.eval_open(b, graph_name)),
            )),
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
                // There is a single solution even if there are multiple matching predicates
                Box::new(deduplicate(
                    &self.dataset.limits,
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
                ))
            }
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
            dataset: self.dataset.clone(),
        }
    }
}

pub struct HashJoinIterator<'a, T, I> {
    probe_iter: I,
    /// If the rows are also to be found by a value
    probe_value: Option<ExpressionEvaluator<'a, InternalTuple<T>, ValueHash>>,
    probe_tuple: Option<InternalTuple<T>>,
    built: JoinTable<T>,
    candidates: JoinCandidates,
    limits: Limits,
}

impl<'a, T, I> HashJoinIterator<'a, T, I> {
    pub fn new(
        probe_iter: I,
        probe_value: Option<ExpressionEvaluator<'a, InternalTuple<T>, ValueHash>>,
        built: JoinTable<T>,
        limits: &Limits,
    ) -> Self {
        Self {
            probe_iter,
            probe_value,
            probe_tuple: None,
            built,
            candidates: JoinCandidates::default(),
            limits: limits.clone(),
        }
    }
}

/// The rows to compare with a solution of the other side
fn join_candidates<T: Clone + Hash>(
    table: &JoinTable<T>,
    solution: &InternalTuple<T>,
    value: Option<&ExpressionEvaluator<'_, InternalTuple<T>, ValueHash>>,
) -> Result<JoinCandidates, QueryEvaluationError> {
    match value {
        None => table.candidates(solution),
        Some(value) => Ok(value(solution)
            .map(|value| table.candidates_with_value(solution, value))
            .unwrap_or_default()),
    }
}

impl<T: Clone + Eq + Hash, I: Iterator<Item = Result<InternalTuple<T>, QueryEvaluationError>>>
    Iterator for HashJoinIterator<'_, T, I>
{
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(probe_tuple) = &self.probe_tuple {
                while let Some(built_values) = self.built.next(&mut self.candidates) {
                    // This loop might run for long without calling any other operator, so we check the cancellation here
                    if let Err(error) = self.limits.ensure_alive() {
                        return Some(Err(error));
                    }
                    if let Some(tuple) = probe_tuple.combine_with_values(built_values) {
                        return Some(Ok(tuple));
                    }
                }
            }
            match self.probe_iter.next()?.and_then(|probe_tuple| {
                self.candidates =
                    join_candidates(&self.built, &probe_tuple, self.probe_value.as_ref())?;
                Ok(probe_tuple)
            }) {
                Ok(probe_tuple) => self.probe_tuple = Some(probe_tuple),
                Err(error) => return Some(Err(error)),
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let max = self.probe_iter.size_hint().1;
        (
            0,
            max.and_then(|v| v.checked_add(1)?.checked_mul(self.built.len())),
        )
    }
}

struct HashLeftJoinIterator<'a, T> {
    left_iter: InternalTuplesIterator<'a, T>,
    /// If the rows are also to be found by a value
    left_value: Option<ExpressionEvaluator<'a, InternalTuple<T>, ValueHash>>,
    left_tuple: Option<InternalTuple<T>>,
    right: JoinTable<T>,
    candidates: JoinCandidates,
    is_joined: bool,
    expression: Rc<dyn Fn(&InternalTuple<T>) -> Option<bool> + 'a>,
    limits: Limits,
}

impl<T: Clone + Eq + Hash> Iterator for HashLeftJoinIterator<'_, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(left_tuple) = &self.left_tuple {
                while let Some(right_values) = self.right.next(&mut self.candidates) {
                    // This loop might run for long without calling any other operator, so we check the cancellation here
                    if let Err(error) = self.limits.ensure_alive() {
                        return Some(Err(error));
                    }
                    if let Some(tuple) = left_tuple.combine_with_values(right_values) {
                        if (self.expression)(&tuple).unwrap_or(false) {
                            self.is_joined = true;
                            return Some(Ok(tuple));
                        }
                    }
                }
                let left_tuple = self.left_tuple.take();
                if !self.is_joined {
                    // We have not manage to join with anything
                    return left_tuple.map(Ok);
                }
            }
            match self.left_iter.next()?.and_then(|left_tuple| {
                self.candidates =
                    join_candidates(&self.right, &left_tuple, self.left_value.as_ref())?;
                Ok(left_tuple)
            }) {
                Ok(left_tuple) => {
                    self.left_tuple = Some(left_tuple);
                    self.is_joined = false;
                }
                Err(error) => return Some(Err(error)),
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let max = self.left_iter.size_hint().1;
        (
            0,
            max.and_then(|v| v.checked_add(1)?.checked_mul(self.right.len())),
        )
    }
}

#[cfg(feature = "sep-0006")]
struct ForLoopLeftJoinIterator<'a, T> {
    right_evaluator: InternalTupleEvaluator<'a, T>,
    left_iter: InternalTuplesIterator<'a, T>,
    current_right: InternalTuplesIterator<'a, T>,
    left_tuple_to_yield: Option<InternalTuple<T>>,
    limits: Limits,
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
            if let Err(error) = self.limits.ensure_alive() {
                return Some(Err(error));
            }
            self.current_right = (self.right_evaluator)(left_tuple.clone());
            self.left_tuple_to_yield = Some(left_tuple);
        }
    }
}

struct UnionIterator<'a, T> {
    plans: Vec<Rc<dyn Fn(InternalTuple<T>) -> InternalTuplesIterator<'a, T> + 'a>>,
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

struct ConstructIterator<'a, D: QueryableDataset<'a>> {
    eval: SimpleEvaluator<'a, D>,
    iter: InternalTuplesIterator<'a, D::InternalTerm>,
    template: Vec<TripleTemplate>,
    template_cells: Vec<Option<[TemplateCell<D::InternalTerm>; 3]>>,
    buffered_results: Vec<Result<Triple, QueryEvaluationError>>,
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
                        self.buffered_results.push(Ok(Triple {
                            subject,
                            predicate,
                            object,
                        }));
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

/// A part of a triple template that gives the same term for the same solution.
/// It allows to look for duplicates before building the terms.
enum TemplateCell<T> {
    Constant(T),
    Variable(usize),
}

pub struct TripleTemplate {
    pub subject: TripleTemplateValue,
    pub predicate: TripleTemplateValue,
    pub object: TripleTemplateValue,
}

pub enum TripleTemplateValue {
    Constant(Term),
    BlankNode(usize),
    Variable(usize),
    #[cfg(feature = "sparql-12")]
    Triple(Box<TripleTemplate>),
}

impl TripleTemplateValue {
    #[cfg_attr(not(feature = "sparql-12"), expect(clippy::unnecessary_wraps))]
    fn from_term_or_variable(
        term_or_variable: &TermPattern,
        variables: &mut Vec<Variable>,
        bnodes: &mut Vec<BlankNode>,
    ) -> Option<Self> {
        Some(match term_or_variable {
            TermPattern::Variable(variable) => Self::Variable(encode_variable(variables, variable)),
            TermPattern::NamedNode(node) => Self::Constant(node.clone().into()),
            TermPattern::BlankNode(bnode) => Self::BlankNode(bnode_key(bnodes, bnode)),
            TermPattern::Literal(literal) => Self::Constant(literal.clone().into()),
            #[cfg(feature = "sparql-12")]
            TermPattern::Triple(triple) => {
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
                        TripleTemplateValue::Triple(Box::new(TripleTemplate {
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
    ) -> TripleTemplateValue {
        match named_node_or_variable {
            NamedNodePattern::Variable(variable) => {
                Self::Variable(encode_variable(variables, variable))
            }
            NamedNodePattern::NamedNode(term) => Self::Constant(term.clone().into()),
        }
    }
}

fn get_triple_template_value<'a, D: QueryableDataset<'a>>(
    selector: &TripleTemplateValue,
    tuple: &InternalTuple<D::InternalTerm>,
    bnodes: &mut Vec<BlankNode>,
    dataset: &EvalDataset<'a, D>,
) -> Result<Option<Term>, QueryEvaluationError> {
    match selector {
        TripleTemplateValue::Constant(term) => Ok(Some(term.clone())),
        TripleTemplateValue::Variable(v) => tuple
            .get(*v)
            .map(|t| dataset.externalize_term(t.clone()))
            .transpose(),
        TripleTemplateValue::BlankNode(bnode) => {
            if *bnode >= bnodes.len() {
                bnodes.resize_with(*bnode + 1, BlankNode::default)
            }
            Ok(Some(bnodes[*bnode].clone().into()))
        }
        #[cfg(feature = "sparql-12")]
        TripleTemplateValue::Triple(triple) => {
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
    nodes_described: FxHashSet<D::InternalTerm>,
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
                if object.is_blank_node() && self.nodes_described.insert(quad.object.clone()) {
                    self.nodes_to_describe.push(quad.object);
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
                    if self.nodes_described.insert(node.clone()) {
                        self.nodes_to_describe.push(node);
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
            if let Some(current) = &mut self.current {
                if let Some(next) = current.next() {
                    return Some(next);
                }
            }
            self.current = None;
            match self.inner.next()? {
                Ok(e) => self.current = Some((self.f)(e).into_iter()),
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

enum ComparatorFunction<'a, T> {
    Asc(Rc<dyn Fn(&InternalTuple<T>) -> Option<ExpressionTerm> + 'a>),
    Desc(Rc<dyn Fn(&InternalTuple<T>) -> Option<ExpressionTerm> + 'a>),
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

fn eval_node_label(node: &GraphPattern) -> String {
    match node {
        GraphPattern::Distinct { .. } => "Distinct(Hash)".to_owned(),
        GraphPattern::Extend {
            expression,
            variable,
            ..
        } => format!(
            "Extend({} -> {variable})",
            FormattableExpression(expression)
        ),
        GraphPattern::Filter { inner, expression } => {
            let is_look_up = !split_known_values(inner, expression).0.is_empty();
            format!(
                "{}({})",
                if is_look_up { "LookUp" } else { "Filter" },
                FormattableExpression(expression)
            )
        }
        GraphPattern::Graph { graph_name, .. } => format!("Graph({graph_name})"),
        GraphPattern::Group {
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
        GraphPattern::Join { algorithm, .. } => match algorithm {
            JoinAlgorithm::HashBuildLeftProbeRight { keys, equal_values } => format!(
                "Join(HashBuildLeftProbeRight, keys = {})",
                format_join_keys(keys, equal_values.as_deref())
            ),
        },
        #[cfg(feature = "sep-0006")]
        GraphPattern::Lateral { right, .. } => {
            if let GraphPattern::LeftJoin {
                left: nested_left,
                expression,
                ..
            } = right.as_ref()
            {
                if nested_left.is_empty_singleton() {
                    // We are in a ForLoopLeftJoin
                    return format!(
                        "ForLoopLeftJoin(expression = {})",
                        FormattableExpression(expression)
                    );
                }
            }
            "Lateral".to_owned()
        }
        GraphPattern::LeftJoin {
            algorithm,
            expression,
            ..
        } => match algorithm {
            LeftJoinAlgorithm::HashBuildRightProbeLeft { keys, equal_values } => format!(
                "LeftJoin(HashBuildRightProbeLeft, keys = {}, expression = {})",
                format_join_keys(keys, equal_values.as_deref()),
                FormattableExpression(expression)
            ),
        },
        GraphPattern::Minus { algorithm, .. } => match algorithm {
            MinusAlgorithm::HashBuildRightProbeLeft { keys } => format!(
                "AntiJoin(HashBuildRightProbeLeft, keys = {})",
                format_list(keys)
            ),
        },
        GraphPattern::OrderBy { expression, .. } => {
            format!(
                "Sort({})",
                format_list(expression.iter().map(FormattableOrderExpression))
            )
        }
        GraphPattern::Path {
            subject,
            path,
            object,
        } => format!("Path({subject} {path} {object})"),
        GraphPattern::Project { variables, .. } => format!("Project({})", format_list(variables)),
        GraphPattern::QuadPattern {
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
        GraphPattern::Reduced { .. } => "Reduced".to_owned(),
        GraphPattern::Service { name, silent, .. } => {
            if *silent {
                format!("Service({name}, Silent)")
            } else {
                format!("Service({name})")
            }
        }
        GraphPattern::Slice { start, length, .. } => {
            if let Some(length) = length {
                format!("Slice(start = {start}, length = {length})")
            } else {
                format!("Slice(start = {start})")
            }
        }
        GraphPattern::Union { .. } => "Union".to_owned(),
        GraphPattern::Values {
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

struct FormattableExpression<'a>(&'a Expression);

impl fmt::Display for FormattableExpression<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if spargebra::algebra::Expression::from(self.0).fmt(f).is_err() {
            f.write_char('?')?;
        }
        Ok(())
    }
}

struct FormattableOrderExpression<'a>(&'a OrderExpression);

impl fmt::Display for FormattableOrderExpression<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            OrderExpression::Asc(expression) => {
                write!(f, "ASC({})", FormattableExpression(expression))
            }
            OrderExpression::Desc(expression) => {
                write!(f, "DESC({})", FormattableExpression(expression))
            }
        }
    }
}

fn format_join_keys(keys: &[Variable], equal_values: Option<&EqualValues>) -> String {
    let equal_values = equal_values.map(|equal| {
        let (left, right) = (equal.left.clone(), equal.right.clone());
        let condition = if equal.is_same_term {
            Expression::same_term(left, right)
        } else {
            Expression::equal(left, right)
        };
        FormattableExpression(&condition).to_string()
    });
    format_list(keys.iter().map(ToString::to_string).chain(equal_values))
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
    /// The evaluator calls `check` for each quad that it reads, so it should be fast.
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
}
