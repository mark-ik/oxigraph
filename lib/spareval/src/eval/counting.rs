//! COUNT and DISTINCT over a single quad pattern, for the datasets that can count without returning each quad

use super::{EvalDataset, InternalTuple, InternalTuplesIterator, TupleSelector, encode_variable};
use crate::aggregate::to_integer;
use crate::dataset::{QuadPlace, QueryableDataset};
use crate::error::QueryEvaluationError;
use crate::expression::CustomFunctionRegistry;
use oxrdf::Variable;
use spargebra::vocab::sparql;
use sparopt::algebra::{AggregateExpression, Expression, OrderExpression, QueryExpression};
use std::iter::{empty, once};
use std::rc::Rc;

pub type Counts<'a, T> = Box<dyn Iterator<Item = Result<(T, u64), QueryEvaluationError>> + 'a>;

/// A quad pattern that has a constant or a variable of its own in each place,
/// so there is one solution for each quad and all of them are different
struct CountablePattern<T> {
    subject: TupleSelector<T>,
    predicate: TupleSelector<T>,
    object: TupleSelector<T>,
    /// `None` for the active graph
    graph_name: Option<TupleSelector<T>>,
}

impl<T: Clone> CountablePattern<T> {
    fn new<'a>(
        pattern: &QueryExpression,
        encoded_variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Option<Self>, QueryEvaluationError> {
        let QueryExpression::QuadPattern {
            subject,
            predicate,
            object,
            graph_name,
        } = pattern
        else {
            return Ok(None);
        };
        let pattern = Self {
            subject: TupleSelector::from_term_pattern(subject, encoded_variables, dataset)?,
            predicate: TupleSelector::from_named_node_pattern(
                predicate,
                encoded_variables,
                dataset,
            )?,
            object: TupleSelector::from_term_pattern(object, encoded_variables, dataset)?,
            graph_name: graph_name
                .as_ref()
                .map(|name| {
                    TupleSelector::from_named_node_pattern(name, encoded_variables, dataset)
                })
                .transpose()?,
        };
        let mut variables = Vec::new();
        for (_, selector) in pattern.places() {
            match selector {
                TupleSelector::Constant(_) => (),
                TupleSelector::Variable(variable) => {
                    if variables.contains(variable) {
                        return Ok(None);
                    }
                    variables.push(*variable);
                }
                #[cfg(feature = "sparql-12")]
                TupleSelector::TriplePattern(_) => return Ok(None),
            }
        }
        Ok(Some(pattern))
    }

    fn places(&self) -> impl Iterator<Item = (QuadPlace, &TupleSelector<T>)> {
        [
            (QuadPlace::Subject, &self.subject),
            (QuadPlace::Predicate, &self.predicate),
            (QuadPlace::Object, &self.object),
        ]
        .into_iter()
        .chain((self.graph_name.as_ref()).map(|name| (QuadPlace::GraphName, name)))
    }

    fn variables(&self) -> impl Iterator<Item = (QuadPlace, usize)> {
        self.places().filter_map(|(place, selector)| {
            if let TupleSelector::Variable(variable) = selector {
                Some((place, *variable))
            } else {
                None
            }
        })
    }

    fn place(&self, variable: usize) -> Option<QuadPlace> {
        self.variables()
            .find_map(|(place, v)| (v == variable).then_some(place))
    }

    /// What is looked for in a place
    fn value<'b>(&'b self, place: QuadPlace, from: &'b InternalTuple<T>) -> Option<&'b T> {
        let selector = match place {
            QuadPlace::Subject => &self.subject,
            QuadPlace::Predicate => &self.predicate,
            QuadPlace::Object => &self.object,
            QuadPlace::GraphName => self.graph_name.as_ref()?,
        };
        match selector {
            TupleSelector::Constant(value) => Some(value),
            TupleSelector::Variable(variable) => from.get(*variable),
            #[cfg(feature = "sparql-12")]
            TupleSelector::TriplePattern(_) => None,
        }
    }

    fn graph_name<'b>(&'b self, from: &'b InternalTuple<T>) -> Option<Option<&'b T>> {
        if self.graph_name.is_some() {
            self.value(QuadPlace::GraphName, from).map(Some)
        } else {
            Some(from.graph_name.as_ref())
        }
    }

    /// The number of quads, or `None` if the dataset has to return each of them
    fn count<'a>(
        &self,
        from: &InternalTuple<T>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Option<Result<u64, QueryEvaluationError>> {
        dataset.count_internal_quads(
            self.value(QuadPlace::Subject, from),
            self.value(QuadPlace::Predicate, from),
            self.value(QuadPlace::Object, from),
            self.graph_name(from),
        )
    }

    /// The different terms in a place, each with its number of quads,
    /// or `None` if the dataset has to return each of the quads
    fn count_by<'a>(
        &self,
        place: QuadPlace,
        from: &InternalTuple<T>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Option<Counts<'a, T>>
    where
        T: 'a,
    {
        if let Some(value) = self.value(place, from) {
            let value = value.clone();
            return Some(match self.count(from, dataset)? {
                Ok(0) => Box::new(empty()),
                count => Box::new(once(count.map(|count| (value, count)))),
            });
        }
        dataset.count_internal_quads_by(
            self.value(QuadPlace::Subject, from),
            self.value(QuadPlace::Predicate, from),
            self.value(QuadPlace::Object, from),
            self.graph_name(from),
            place,
        )
    }
}

/// A GROUP BY with at most one variable that only counts
pub struct CountedGroups<T> {
    pattern: CountablePattern<T>,
    key: Option<(usize, QuadPlace)>,
    aggregates: Rc<[(usize, Counted)]>,
}

#[derive(Clone, Copy)]
enum Counted {
    Quads,
    DifferentTerms(QuadPlace),
}

impl<T: Clone> CountedGroups<T> {
    /// `None` if it does something else than counting the quads of a pattern
    pub fn new<'a>(
        inner: &QueryExpression,
        keys: &[Variable],
        aggregates: &[(Variable, AggregateExpression)],
        encoded_variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Option<Self>, QueryEvaluationError> {
        // COUNT(DISTINCT *) can introduce a projection of the entire
        // input. A projection that drops a variable can change multiplicity.
        let inner = if let QueryExpression::Project {
            inner: input,
            variables,
        } = inner
        {
            let mut complete = true;
            input.lookup_used_variables(&mut |v| complete &= variables.contains(v));
            if !complete {
                return Ok(None);
            }
            input
        } else {
            inner
        };
        let Some(pattern) = CountablePattern::new(inner, encoded_variables, dataset)? else {
            return Ok(None);
        };
        let key = match keys {
            [] => None,
            [key] => {
                let key = encode_variable(encoded_variables, key);
                let Some(place) = pattern.place(key) else {
                    return Ok(None);
                };
                Some((key, place))
            }
            _ => return Ok(None),
        };
        let counted = |aggregate: &AggregateExpression, encoded_variables: &mut Vec<Variable>| {
            let (variable, distinct) = match aggregate {
                AggregateExpression::CountSolutions { .. } => return Some(Counted::Quads),
                AggregateExpression::FunctionCall {
                    name,
                    expr: Expression::Variable(variable),
                    distinct,
                    ..
                } if *name == sparql::AGG_COUNT => {
                    (encode_variable(encoded_variables, variable), *distinct)
                }
                AggregateExpression::FunctionCall { .. } => return None,
            };
            let place = pattern.place(variable)?;
            let is_only_difference = pattern
                .variables()
                .all(|(_, v)| v == variable || key.is_some_and(|(key, _)| v == key));
            if !distinct || is_only_difference {
                Some(Counted::Quads)
            } else {
                key.is_none().then_some(Counted::DifferentTerms(place))
            }
        };
        let aggregates = aggregates
            .iter()
            .map(|(variable, aggregate)| {
                let counted = counted(aggregate, encoded_variables)?;
                Some((encode_variable(encoded_variables, variable), counted))
            })
            .collect::<Option<_>>();
        Ok(aggregates.map(|aggregates| Self {
            pattern,
            key,
            aggregates,
        }))
    }

    /// `None` if the dataset has to return each of the quads
    pub fn evaluate<'a, D: QueryableDataset<'a, InternalTerm = T>>(
        &self,
        from: &InternalTuple<T>,
        dataset: &Rc<EvalDataset<'a, D>>,
    ) -> Option<InternalTuplesIterator<'a, T>>
    where
        T: 'a,
    {
        let Some((key, place)) = self.key else {
            return Some(Box::new(once(self.count_all(from, dataset).transpose()?)));
        };
        let counts = self.pattern.count_by(place, from, dataset)?;
        let aggregates = Rc::clone(&self.aggregates);
        let capacity = from.capacity();
        let graph_name = from.graph_name.clone();
        let dataset = Rc::clone(dataset);
        Some(Box::new(counts.map(move |count| {
            let (term, count) = count?;
            let mut result = InternalTuple::with_capacity(capacity);
            result.graph_name.clone_from(&graph_name);
            result.set(key, term);
            for (variable, _) in &*aggregates {
                set_count(&mut result, *variable, count, &dataset)?;
            }
            Ok(result)
        })))
    }

    fn count_all<'a>(
        &self,
        from: &InternalTuple<T>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Option<InternalTuple<T>>, QueryEvaluationError>
    where
        T: 'a,
    {
        let mut result = InternalTuple::with_capacity(from.capacity());
        result.graph_name.clone_from(&from.graph_name);
        for (variable, counted) in &*self.aggregates {
            let count = match counted {
                Counted::Quads => self.pattern.count(from, dataset),
                Counted::DifferentTerms(place) => (self.pattern.count_by(*place, from, dataset))
                    .map(|mut terms| terms.try_fold(0, |count, term| term.map(|_| count + 1))),
            };
            let Some(count) = count else {
                return Ok(None);
            };
            set_count(&mut result, *variable, count?, dataset)?;
        }
        Ok(Some(result))
    }
}

fn set_count<'a, T: Clone>(
    result: &mut InternalTuple<T>,
    variable: usize,
    count: u64,
    dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
) -> Result<(), QueryEvaluationError> {
    if let Some(count) = to_integer(count) {
        result.set(variable, dataset.internalize_expression_term(count)?);
    }
    Ok(())
}

/// An order depending only on the projected value can be applied once
/// per distinct value. Do not move callbacks, RAND or other variables.
pub(super) fn order<'a>(
    pattern: &'a QueryExpression,
    functions: &CustomFunctionRegistry,
) -> Option<&'a [OrderExpression]> {
    fn on_value(
        expression: &Expression,
        variable: &Variable,
        functions: &CustomFunctionRegistry,
    ) -> bool {
        match expression {
            Expression::Variable(v) => v == variable,
            Expression::FunctionCall(name, args)
                if (*name == sparql::STR || *name == sparql::STRLEN)
                    && args.len() == 1
                    && !functions.contains_key(name) =>
            {
                on_value(&args[0], variable, functions)
            }
            _ => false,
        }
    }
    let QueryExpression::Project { inner, variables } = pattern else {
        return None;
    };
    let [variable] = variables.as_slice() else {
        return None;
    };
    let QueryExpression::OrderBy { expression, inner } = inner.as_ref() else {
        return None;
    };
    if !matches!(inner.as_ref(), QueryExpression::QuadPattern { .. }) {
        return None;
    }
    expression
        .iter()
        .all(|item| match item {
            OrderExpression::Asc(expr) | OrderExpression::Desc(expr) => {
                on_value(expr, variable, functions)
            }
        })
        .then_some(expression.as_slice())
}

/// A SELECT DISTINCT of one variable of a quad pattern
pub struct DifferentTerms<T> {
    pattern: CountablePattern<T>,
    place: QuadPlace,
    variable: usize,
}

impl<T: Clone> DifferentTerms<T> {
    /// `pattern` is what DISTINCT is applied to
    pub fn new<'a>(
        pattern: &QueryExpression,
        sort_after_projection: bool,
        encoded_variables: &mut Vec<Variable>,
        dataset: &EvalDataset<'a, impl QueryableDataset<'a, InternalTerm = T>>,
    ) -> Result<Option<Self>, QueryEvaluationError> {
        let QueryExpression::Project { inner, variables } = pattern else {
            return Ok(None);
        };
        let [variable] = variables.as_slice() else {
            return Ok(None);
        };
        // The other variables of the pattern are not the ones outside of the projection
        let inner = if let QueryExpression::OrderBy { inner, .. } = inner.as_ref() {
            if !sort_after_projection {
                return Ok(None);
            }
            inner
        } else {
            inner
        };
        let mut inner_variables = variables.clone();
        let Some(counted) = CountablePattern::new(inner, &mut inner_variables, dataset)? else {
            return Ok(None);
        };
        Ok(counted.place(0).map(|place| Self {
            pattern: counted,
            place,
            variable: encode_variable(encoded_variables, variable),
        }))
    }

    /// `None` if the dataset has to return each of the quads
    pub fn evaluate<'a, D: QueryableDataset<'a, InternalTerm = T>>(
        &self,
        from: &InternalTuple<T>,
        dataset: &Rc<EvalDataset<'a, D>>,
    ) -> Option<InternalTuplesIterator<'a, T>>
    where
        T: 'a,
    {
        let variable = self.variable;
        let mut projected = InternalTuple::with_capacity(1);
        projected.graph_name.clone_from(&from.graph_name);
        if let Some(value) = from.get(variable) {
            projected.set(0, value.clone());
        }
        let counts = self.pattern.count_by(self.place, &projected, dataset)?;
        let from = from.clone();
        Some(Box::new(counts.map(move |count| {
            let mut result = from.clone();
            result.set(variable, count?.0);
            Ok(result)
        })))
    }
}
