use crate::algebra::{Expression, GraphPattern, JoinAlgorithm, LeftJoinAlgorithm, MinusAlgorithm};
use crate::type_inference::VariableTypes;
use oxrdf::vocab::rdf;
use oxrdf::{GraphName, Term};
#[cfg(feature = "sparql-12")]
use oxrdf::{NamedOrBlankNode, Triple};
use spargebra::algebra::{Function, PropertyPathExpression};
use spargebra::term::{GroundTermPattern, NamedNodePattern};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::{Add, AddAssign, Mul};

/// What the optimizer asks about the data to choose the order of the joins.
///
/// `()` knows nothing.
pub trait Statistics {
    /// Estimates the quads that have the given terms.
    ///
    /// `None` is any term, and for `graph_name` any named graph.
    /// The optimizer calls it for the triple patterns of a query, and guesses if it returns `None`.
    fn estimate_quads(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<&GraphName>,
    ) -> Option<QuadsEstimate>;
}

impl Statistics for () {
    fn estimate_quads(
        &self,
        _: Option<&Term>,
        _: Option<&Term>,
        _: Option<&Term>,
        _: Option<&GraphName>,
    ) -> Option<QuadsEstimate> {
        None
    }
}

/// About how many quads fit a pattern, and what terms they have in each place.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct QuadsEstimate {
    pub quads: usize,
    pub subjects: TermsEstimate,
    pub predicates: TermsEstimate,
    pub objects: TermsEstimate,
    pub graph_names: TermsEstimate,
}

/// About the terms that some quads have in one place.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TermsEstimate {
    /// How many different terms there are.
    pub different: usize,
    /// How many of the quads have the same term as one of them, on average over the quads.
    ///
    /// It is the number of quads divided by `different` if each term has as many quads as the others,
    /// and more if a few terms have most of the quads.
    pub alike: usize,
}

impl Add for QuadsEstimate {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        let quads = self.quads.saturating_add(rhs.quads);
        let add = |left: TermsEstimate, right: TermsEstimate| TermsEstimate {
            different: left.different.saturating_add(right.different),
            alike: left
                .alike
                .saturating_mul(self.quads)
                .saturating_add(right.alike.saturating_mul(rhs.quads))
                .div_ceil(quads.max(1)),
        };
        Self {
            quads,
            subjects: add(self.subjects, rhs.subjects),
            predicates: add(self.predicates, rhs.predicates),
            objects: add(self.objects, rhs.objects),
            graph_names: add(self.graph_names, rhs.graph_names),
        }
    }
}

impl AddAssign for QuadsEstimate {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

impl Mul<usize> for QuadsEstimate {
    type Output = Self;

    fn mul(self, rhs: usize) -> Self {
        let mul = |terms: TermsEstimate| TermsEstimate {
            different: terms.different.saturating_mul(rhs),
            alike: terms.alike,
        };
        Self {
            quads: self.quads.saturating_mul(rhs),
            subjects: mul(self.subjects),
            predicates: mul(self.predicates),
            objects: mul(self.objects),
            graph_names: mul(self.graph_names),
        }
    }
}

impl QuadsEstimate {
    fn guess(subject: bool, predicate: Option<&Term>, object: bool) -> Self {
        fn quads(subject: bool, predicate: bool, object: bool) -> usize {
            match (subject, predicate, object) {
                (true, true, true) => 1,
                (true, true, false) => 10,
                (true, false, true) => 2,
                (false, true, true) => 1_000,
                (true, false, false) => 100,
                (false, false, false) => 1_000_000_000,
                (false, true, false) => 1_000_000,
                (false, false, true) => 10_000,
            }
        }
        let has_predicate = predicate.is_some();
        let all = quads(subject, has_predicate, object);
        let terms = |given, quads_with_one| TermsEstimate {
            different: if given { 1 } else { all / quads_with_one },
            alike: if given { all } else { quads_with_one },
        };
        Self {
            // The types select less than the other predicates
            quads: all + usize::from(predicate.is_some_and(|p| *p == rdf::TYPE.into())),
            subjects: terms(subject, quads(true, has_predicate, object)),
            predicates: terms(has_predicate, quads(subject, true, object)),
            objects: terms(object, quads(subject, has_predicate, true)),
            graph_names: TermsEstimate {
                different: 100,
                alike: all.div_ceil(100),
            },
        }
    }

    /// If there is no quad at all, it does not matter how the other patterns are evaluated.
    /// But the estimate might be wrong, so they still have to be planned as if there was one.
    fn at_least_one(self) -> Self {
        let at_least_one = |terms: TermsEstimate| TermsEstimate {
            different: terms.different.max(1),
            alike: terms.alike.max(1),
        };
        Self {
            quads: self.quads.max(1),
            subjects: at_least_one(self.subjects),
            predicates: at_least_one(self.predicates),
            objects: at_least_one(self.objects),
            graph_names: at_least_one(self.graph_names),
        }
    }

    fn values(&self, terms: TermsEstimate) -> Values {
        Values {
            different: to_float(terms.different),
            skew: to_float(terms.alike) * to_float(terms.different) / to_float(self.quads),
        }
    }
}

/// Only asks once about each pattern
pub struct Remembered<'a> {
    statistics: &'a dyn Statistics,
    known: RefCell<HashMap<QuadTerms, Option<QuadsEstimate>>>,
}

type QuadTerms = (Option<Term>, Option<Term>, Option<Term>, Option<GraphName>);

impl<'a> Remembered<'a> {
    pub fn new(statistics: &'a dyn Statistics) -> Self {
        Self {
            statistics,
            known: RefCell::default(),
        }
    }
}

impl Statistics for Remembered<'_> {
    fn estimate_quads(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<&GraphName>,
    ) -> Option<QuadsEstimate> {
        let terms = (
            subject.cloned(),
            predicate.cloned(),
            object.cloned(),
            graph_name.cloned(),
        );
        *self.known.borrow_mut().entry(terms).or_insert_with(|| {
            self.statistics
                .estimate_quads(subject, predicate, object, graph_name)
        })
    }
}

// The costs are counted in quads that are read one after the other

/// To find the first quad of a pattern
const LOOKUP: f64 = 10.;
/// To keep a solution in memory
const BUILD: f64 = 3.;
/// To find the solutions kept in memory that have the same keys
const PROBE: f64 = 2.;
/// To ask another endpoint
const SERVICE: f64 = 1_000_000.;

/// What is expected of some solutions
#[derive(Clone, Debug)]
pub struct Estimate {
    /// How many there are
    pub size: f64,
    /// What it costs to get all of them
    pub cost: f64,
    /// For each variable by its id
    pub values: Vec<Values>,
}

/// The values of a variable
#[derive(Clone, Copy, Debug, Default)]
pub struct Values {
    /// How many different ones there are, 0 if it is never bound
    different: f64,
    /// How many times more solutions have the same value as one of them, on average over the solutions,
    /// than if each value had as many solutions as the others
    skew: f64,
}

impl Values {
    fn even(different: f64) -> Self {
        Self {
            different,
            skew: 1.,
        }
    }

    /// The share of the pairs with one solution of each side that have the same value.
    ///
    /// The side with fewer values is expected to only have values that the other side has too,
    /// and the values that a lot of solutions have on one side to be the ones that have a lot on the other side.
    fn share_of_join(self, other: Self) -> f64 {
        (self.skew.min(other.skew).max(1.) / self.different.max(other.different).max(1.)).min(1.)
    }
}

impl Estimate {
    /// A single solution without any variable
    pub fn single() -> Self {
        Self::new(1.)
    }

    fn new(size: f64) -> Self {
        Self {
            size,
            cost: 0.,
            values: Vec::new(),
        }
    }

    /// The same solutions if they are already there
    pub fn without_cost(&self) -> Self {
        Self {
            size: self.size,
            cost: 0.,
            values: self.values.clone(),
        }
    }

    /// Only keeps the variables with these ids, like a projection does
    pub fn restricted_to(&self, variables: &[usize]) -> Self {
        let mut result = self.without_cost();
        for (id, values) in result.values.iter_mut().enumerate() {
            if !variables.contains(&id) {
                *values = Values::default();
            }
        }
        result
    }

    fn values(&self, id: usize) -> Values {
        self.values.get(id).copied().unwrap_or_default()
    }

    fn has(&self, id: usize) -> bool {
        self.values(id).different > 0.
    }

    /// The variables that are bound in at least some of the solutions
    fn bound(&self) -> impl Iterator<Item = (usize, Values)> {
        self.values
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, values)| values.different > 0.)
    }

    fn set_values(&mut self, id: usize, values: Values) {
        if id >= self.values.len() {
            self.values.resize(id + 1, Values::default());
        }
        self.values[id] = Values {
            different: at_least_some(values.different),
            ..values
        };
    }

    /// Joins with solutions that have these values for a variable
    fn bind(&mut self, id: usize, values: Values) {
        if self.has(id) {
            let old = self.values(id);
            self.size *= old.share_of_join(values);
            self.set_values(
                id,
                Values {
                    different: old.different.min(values.different),
                    skew: old.skew.max(values.skew),
                },
            );
        } else {
            self.set_values(id, values);
        }
    }

    /// The size of the join with a pattern that is estimated on its own
    pub fn size_with(&self, pattern: &Self) -> f64 {
        pattern
            .bound()
            .filter(|(id, _)| self.has(*id))
            .fold(product(self.size, pattern.size), |size, (id, values)| {
                size * self.values(id).share_of_join(values)
            })
    }

    /// Joins with a pattern that is estimated on its own
    pub fn join(&mut self, pattern: &Self) {
        self.size = product(self.size, pattern.size);
        for (id, values) in pattern.bound() {
            self.bind(id, values);
        }
        self.limit_values();
    }

    /// Joins with other solutions that also start from `input`
    fn join_from(&mut self, other: &Self, input: &Self) {
        self.size = product(self.size, other.size) / at_least_some(input.size);
        for (id, values) in other.bound() {
            if input.has(id) {
                let different = self.values(id).different.min(values.different);
                self.set_values(
                    id,
                    Values {
                        different,
                        ..values
                    },
                );
            } else {
                self.bind(id, values);
            }
        }
        self.limit_values();
    }

    /// Same as [`join_from`](Self::join_from) but the solutions that have nothing to join with stay
    pub fn left_join_from(&mut self, other: &Self, input: &Self) {
        let left = self.clone();
        self.join_from(other, input);
        self.keep_all_of(&left);
    }

    /// Same as [`join`](Self::join) but the solutions that have nothing to join with stay
    pub fn left_join(&mut self, pattern: &Self) {
        let left = self.clone();
        self.join(pattern);
        self.keep_all_of(&left);
    }

    fn keep_all_of(&mut self, left: &Self) {
        self.size = self.size.max(left.size);
        for (id, values) in left.bound() {
            self.set_values(id, values);
        }
    }

    /// The cost of a hash join with these solutions in memory. Without keys all of them are compared.
    ///
    /// Both sides start from `input`.
    pub fn hash_join_cost(&self, probe: &Self, input: &Self, has_keys: bool) -> f64 {
        finite(
            self.cost
                + self.size * BUILD
                + probe.cost
                + if has_keys {
                    probe.size * PROBE
                } else {
                    product(self.size, probe.size) / at_least_some(input.size)
                },
        )
    }

    /// What has to be done for each solution of `input` before the hash join returns its first solution
    pub fn hash_join_start(&self, input: &Self) -> f64 {
        (self.cost + self.size * BUILD) / input.size.max(1.)
    }

    /// Only a share of the solutions stays
    pub fn keep(&mut self, share: f64) {
        self.size *= share;
        self.limit_values();
    }

    /// For each solution of `input` the values of the other variables are different
    fn keep_different(&mut self, input: &Self) {
        let most = self
            .bound()
            .filter(|(id, _)| !input.has(*id))
            .fold(input.size, |size, (_, values)| {
                product(size, values.different)
            });
        self.size = self.size.min(most);
        self.limit_values();
    }

    fn limit_values(&mut self) {
        let most = at_least_some(self.size);
        for values in &mut self.values {
            values.different = values.different.min(most);
        }
    }

    fn add_cost(&mut self, cost: f64) {
        self.cost = finite(self.cost + cost);
    }

    /// The share of the solutions for which an expression is true
    pub fn share(&self, expression: &Expression, ids: &VariableTypes) -> f64 {
        const SOME: f64 = 0.3;
        const FEW: f64 = 0.1;
        match expression {
            Expression::And(inner) => inner.iter().map(|e| self.share(e, ids)).product(),
            Expression::Or(inner) => {
                let sum = inner.iter().map(|e| self.share(e, ids)).sum::<f64>();
                sum.min(1.)
            }
            // Nothing is known about EXISTS
            Expression::Not(inner) if matches!(**inner, Expression::Exists(_)) => 1.,
            Expression::Not(inner) => (1. - self.share(inner, ids)).max(FEW),
            Expression::Equal(left, right) | Expression::SameTerm(left, right) => {
                let values = |e: &Expression| match e {
                    Expression::NamedNode(_) | Expression::Literal(_) => Values::even(1.),
                    Expression::Variable(variable) => self.values(ids.id(variable)),
                    _ => Values::even(1. / FEW),
                };
                values(left).share_of_join(values(right))
            }
            Expression::Greater(..)
            | Expression::GreaterOrEqual(..)
            | Expression::Less(..)
            | Expression::LessOrEqual(..) => SOME,
            Expression::FunctionCall(
                Function::Contains
                | Function::StrStarts
                | Function::StrEnds
                | Function::Regex
                | Function::LangMatches,
                _,
            ) => FEW,
            _ => 1.,
        }
    }
}

/// 0 times an infinite size would not be a number
fn finite(value: f64) -> f64 {
    value.min(1e300)
}

fn product(a: f64, b: f64) -> f64 {
    finite(a * b)
}

/// To divide by it
fn at_least_some(size: f64) -> f64 {
    size.max(f64::MIN_POSITIVE)
}

#[expect(clippy::cast_precision_loss)]
fn to_float(count: usize) -> f64 {
    count as f64
}

/// The nodes that a property path connects
struct Pairs {
    count: f64,
    /// The nodes at each end
    starts: Values,
    ends: Values,
}

#[derive(Clone, Copy)]
pub struct Estimator<'a> {
    pub statistics: &'a dyn Statistics,
    /// The graph of the patterns that do not name one, `None` is any named graph
    pub graph_name: Option<&'a GraphName>,
}

impl Estimator<'_> {
    /// Estimates the evaluation of a pattern for each solution of `input`. The variables are numbered by `ids`.
    pub fn estimate(
        &self,
        input: &Estimate,
        pattern: &GraphPattern,
        ids: &VariableTypes,
    ) -> Estimate {
        match pattern {
            GraphPattern::QuadPattern {
                subject,
                predicate,
                object,
                graph_name,
            } => self.estimate_quad_pattern(
                input,
                subject,
                predicate,
                object,
                graph_name.as_ref(),
                ids,
            ),
            GraphPattern::Path {
                subject,
                path,
                object,
            } => {
                let pairs = self.pairs(path, term(subject).as_ref(), term(object).as_ref());
                let visited = if is_known(subject, input, ids) {
                    pairs.count / pairs.starts.different.max(1.)
                } else if is_known(object, input, ids) {
                    pairs.count / pairs.ends.different.max(1.)
                } else {
                    pairs.count
                };
                let mut nodes = Estimate::new(pairs.count);
                bind_term(&mut nodes, subject, pairs.starts, ids);
                bind_term(&mut nodes, object, pairs.ends, ids);
                let mut output = input.clone();
                output.join(&nodes);
                output.add_cost(product(input.size, LOOKUP * (1. + visited)));
                output
            }
            GraphPattern::Values {
                variables,
                bindings,
            } => {
                let mut rows = Estimate::new(to_float(bindings.len()));
                for (i, variable) in variables.iter().enumerate() {
                    let values = bindings.iter().filter_map(|row| row[i].as_ref());
                    let values = values.collect::<HashSet<_>>().len();
                    if values > 0 {
                        rows.set_values(ids.id(variable), Values::even(to_float(values)));
                    }
                }
                let mut output = input.clone();
                output.join(&rows);
                output.add_cost(product(input.size, rows.size));
                output
            }
            GraphPattern::Graph { graph_name, inner } => {
                self.estimate_graph(input, graph_name, inner, ids)
            }
            GraphPattern::Join {
                left,
                right,
                algorithm,
            } => {
                let JoinAlgorithm::HashBuildLeftProbeRight { keys } = algorithm;
                let start = input.without_cost();
                let mut output = self.estimate(&start, left, ids);
                let right = self.estimate(&start, right, ids);
                let cost = output.hash_join_cost(&right, input, !keys.is_empty());
                output.join_from(&right, input);
                output.cost = finite(input.cost + cost + output.size);
                output
            }
            #[cfg(feature = "sep-0006")]
            GraphPattern::Lateral { left, right } => {
                self.estimate(&self.estimate(input, left, ids), right, ids)
            }
            GraphPattern::LeftJoin {
                left,
                right,
                algorithm,
                ..
            } => {
                if left.is_empty_singleton() {
                    // It is a for loop
                    let mut output = self.estimate(input, right, ids);
                    output.keep_all_of(input);
                    return output;
                }
                let LeftJoinAlgorithm::HashBuildRightProbeLeft { keys } = algorithm;
                let start = input.without_cost();
                let mut output = self.estimate(&start, left, ids);
                let right = self.estimate(&start, right, ids);
                let cost = right.hash_join_cost(&output, input, !keys.is_empty());
                output.left_join_from(&right, input);
                output.cost = finite(input.cost + cost + output.size);
                output
            }
            GraphPattern::Minus {
                left,
                right,
                algorithm,
            } => {
                let MinusAlgorithm::HashBuildRightProbeLeft { keys } = algorithm;
                let start = input.without_cost();
                let mut output = self.estimate(&start, left, ids);
                let right = self.estimate(&start, right, ids);
                let cost = right.hash_join_cost(&output, input, !keys.is_empty());
                output.cost = finite(input.cost + cost);
                output
            }
            GraphPattern::Union { inner } => {
                let mut output = Estimate::new(0.);
                output.cost = input.cost;
                let start = input.without_cost();
                for inner in inner {
                    let part = self.estimate(&start, inner, ids);
                    output.size = finite(output.size + part.size);
                    output.add_cost(part.cost);
                    for (id, values) in part.bound() {
                        let old = output.values(id);
                        output.set_values(
                            id,
                            Values {
                                different: old.different + values.different,
                                skew: old.skew.max(values.skew),
                            },
                        );
                    }
                }
                for (id, values) in input.bound() {
                    let different = output.values(id).different.min(values.different);
                    output.set_values(
                        id,
                        Values {
                            different,
                            ..values
                        },
                    );
                }
                output.limit_values();
                output
            }
            GraphPattern::Filter { inner, expression } => {
                let mut output = self.estimate(input, inner, ids);
                output.keep(output.share(expression, ids));
                output
            }
            GraphPattern::Extend {
                inner, variable, ..
            } => {
                let mut output = self.estimate(input, inner, ids);
                output.set_values(ids.id(variable), Values::even(output.size));
                output
            }
            GraphPattern::Project { inner, variables } => {
                let variables = variables.iter().map(|v| ids.id(v)).collect::<Vec<_>>();
                self.estimate_in_scope(input, inner, &variables, ids)
            }
            GraphPattern::Group {
                inner,
                variables,
                aggregates,
            } => {
                let variables = variables.iter().map(|v| ids.id(v)).collect::<Vec<_>>();
                let mut output = self.estimate_in_scope(input, inner, &variables, ids);
                output.add_cost(input.size * LOOKUP + output.size * BUILD);
                output.keep_different(input);
                for (variable, _) in aggregates {
                    output.set_values(ids.id(variable), Values::even(output.size));
                }
                output
            }
            GraphPattern::Distinct { inner } => {
                let mut output = self.estimate(input, inner, ids);
                output.add_cost(input.size * LOOKUP + output.size * BUILD);
                output.keep_different(input);
                output
            }
            GraphPattern::OrderBy { inner, .. } => {
                let mut output = self.estimate(input, inner, ids);
                output.add_cost((input.size + output.size) * LOOKUP);
                output
            }
            GraphPattern::Reduced { inner } => self.estimate(input, inner, ids),
            GraphPattern::Slice {
                inner,
                start,
                length,
            } => {
                let mut output = self.estimate(input, inner, ids);
                output.size = (output.size - input.size * to_float(*start)).max(0.);
                if let Some(length) = length {
                    output.size = output.size.min(input.size * to_float(*length));
                }
                output.limit_values();
                output
            }
            GraphPattern::Service { inner, .. } => {
                // The other endpoint has other data
                let other = Estimator {
                    statistics: &(),
                    ..*self
                };
                let mut output = other.estimate(input, inner, ids);
                output.cost = finite(input.cost + input.size * SERVICE + output.size);
                output
            }
        }
    }

    fn estimate_quad_pattern(
        &self,
        input: &Estimate,
        subject: &GroundTermPattern,
        predicate: &NamedNodePattern,
        object: &GroundTermPattern,
        graph_name: Option<&NamedNodePattern>,
        ids: &VariableTypes,
    ) -> Estimate {
        let named;
        let graph = match graph_name {
            None => self.graph_name,
            Some(NamedNodePattern::NamedNode(name)) => {
                named = GraphName::from(name.clone());
                Some(&named)
            }
            Some(NamedNodePattern::Variable(_)) => None,
        };
        let predicate_term = match predicate {
            NamedNodePattern::NamedNode(predicate) => Some(predicate.clone().into()),
            NamedNodePattern::Variable(_) => None,
        };
        let found = self.quads(
            term(subject).as_ref(),
            predicate_term.as_ref(),
            term(object).as_ref(),
            graph,
        );
        let mut quads = Estimate::new(to_float(found.quads));
        bind_term(&mut quads, subject, found.values(found.subjects), ids);
        if let NamedNodePattern::Variable(variable) = predicate {
            quads.bind(ids.id(variable), found.values(found.predicates));
        }
        bind_term(&mut quads, object, found.values(found.objects), ids);
        if let Some(NamedNodePattern::Variable(variable)) = graph_name {
            quads.bind(ids.id(variable), found.values(found.graph_names));
        }
        let mut output = input.clone();
        output.join(&quads);
        output.add_cost(input.size * LOOKUP + output.size);
        output
    }

    fn estimate_graph(
        &self,
        input: &Estimate,
        graph_name: &NamedNodePattern,
        inner: &GraphPattern,
        ids: &VariableTypes,
    ) -> Estimate {
        match graph_name {
            NamedNodePattern::NamedNode(name) => {
                let name = GraphName::from(name.clone());
                let named = Estimator {
                    graph_name: Some(&name),
                    ..*self
                };
                named.estimate(input, inner, ids)
            }
            NamedNodePattern::Variable(variable) => {
                let any = Estimator {
                    graph_name: None,
                    ..*self
                };
                let quads = any.quads(None, None, None, None);
                let graph_names = quads.values(quads.graph_names);
                let graphs = graph_names.different;
                let mut output = any.estimate(input, inner, ids);
                // The inner pattern is evaluated in each graph
                output.add_cost(product(input.size * LOOKUP, graphs));
                if inner.is_empty_singleton() {
                    output.size = product(output.size, graphs);
                }
                output.bind(ids.id(variable), graph_names);
                output.limit_values();
                output
            }
        }
    }

    /// Estimates something that only sees some of the variables, the other ones do not leave it either
    fn estimate_in_scope(
        &self,
        input: &Estimate,
        inner: &GraphPattern,
        variables: &[usize],
        ids: &VariableTypes,
    ) -> Estimate {
        let inner = self.estimate(&input.restricted_to(variables), inner, ids);
        let mut output = Estimate {
            size: inner.size,
            cost: finite(input.cost + inner.cost),
            values: input.values.clone(),
        };
        for (id, values) in inner.bound() {
            if variables.contains(&id) {
                output.set_values(id, values);
            }
        }
        output.limit_values();
        output
    }

    fn quads(
        &self,
        subject: Option<&Term>,
        predicate: Option<&Term>,
        object: Option<&Term>,
        graph_name: Option<&GraphName>,
    ) -> QuadsEstimate {
        self.statistics
            .estimate_quads(subject, predicate, object, graph_name)
            .unwrap_or_else(|| QuadsEstimate::guess(subject.is_some(), predicate, object.is_some()))
            .at_least_one()
    }

    fn pairs(
        &self,
        path: &PropertyPathExpression,
        start: Option<&Term>,
        end: Option<&Term>,
    ) -> Pairs {
        let step = |predicate: Option<Term>| {
            let quads = self.quads(start, predicate.as_ref(), end, self.graph_name);
            Pairs {
                count: to_float(quads.quads),
                starts: quads.values(quads.subjects),
                ends: quads.values(quads.objects),
            }
        };
        let more = |left: Values, right: Values| Values {
            different: left.different.max(right.different),
            skew: left.skew.max(right.skew),
        };
        // Each node is also connected to itself
        let with_nodes = |pairs: Pairs| {
            let nodes = if start.is_some() || end.is_some() {
                1.
            } else {
                let quads = self.quads(None, None, None, self.graph_name);
                to_float(quads.subjects.different) + to_float(quads.objects.different)
            };
            Pairs {
                count: finite(pairs.count + nodes),
                starts: more(pairs.starts, Values::even(nodes)),
                ends: more(pairs.ends, Values::even(nodes)),
            }
        };
        match path {
            PropertyPathExpression::NamedNode(predicate) => step(Some(predicate.clone().into())),
            PropertyPathExpression::NegatedPropertySet(_) => step(None),
            PropertyPathExpression::Reverse(path) => {
                let pairs = self.pairs(path, end, start);
                Pairs {
                    count: pairs.count,
                    starts: pairs.ends,
                    ends: pairs.starts,
                }
            }
            PropertyPathExpression::Sequence(first, second) => {
                let first = self.pairs(first, start, None);
                let second = self.pairs(second, None, end);
                let count =
                    product(first.count, second.count) * first.ends.share_of_join(second.starts);
                let at_most = |values: Values| Values {
                    different: values.different.min(count),
                    ..values
                };
                Pairs {
                    count,
                    starts: at_most(first.starts),
                    ends: at_most(second.ends),
                }
            }
            PropertyPathExpression::Alternative(first, second) => {
                let first = self.pairs(first, start, end);
                let second = self.pairs(second, start, end);
                let both = |left: Values, right: Values| Values {
                    different: left.different + right.different,
                    ..more(left, right)
                };
                Pairs {
                    count: finite(first.count + second.count),
                    starts: both(first.starts, second.starts),
                    ends: both(first.ends, second.ends),
                }
            }
            PropertyPathExpression::OneOrMore(path) => {
                let step = self.pairs(path, start, end);
                let (mut starts, mut ends) = (step.starts, step.ends);
                if start.is_some() || end.is_some() {
                    let all = self.pairs(path, None, None);
                    let one = Values::even(1.);
                    starts = if start.is_some() { one } else { all.starts };
                    ends = if end.is_some() { one } else { all.ends };
                }
                // How far it goes is not known, so it is the middle between a single step and everything
                let most = product(starts.different, ends.different);
                Pairs {
                    count: (step.count.sqrt() * most.sqrt()).max(step.count),
                    starts,
                    ends,
                }
            }
            PropertyPathExpression::ZeroOrMore(path) => {
                with_nodes(self.pairs(&PropertyPathExpression::OneOrMore(path.clone()), start, end))
            }
            PropertyPathExpression::ZeroOrOne(path) => with_nodes(self.pairs(path, start, end)),
        }
    }
}

fn is_known(pattern: &GroundTermPattern, input: &Estimate, ids: &VariableTypes) -> bool {
    if let GroundTermPattern::Variable(variable) = pattern {
        input.has(ids.id(variable))
    } else {
        term(pattern).is_some()
    }
}

fn term(pattern: &GroundTermPattern) -> Option<Term> {
    match pattern {
        GroundTermPattern::NamedNode(term) => Some(term.clone().into()),
        GroundTermPattern::Literal(term) => Some(term.clone().into()),
        GroundTermPattern::Variable(_) => None,
        #[cfg(feature = "sparql-12")]
        GroundTermPattern::Triple(triple) => Some(
            Triple {
                subject: match term(&triple.subject)? {
                    Term::NamedNode(term) => NamedOrBlankNode::NamedNode(term),
                    Term::BlankNode(term) => NamedOrBlankNode::BlankNode(term),
                    Term::Literal(_) | Term::Triple(_) => return None,
                },
                predicate: match &triple.predicate {
                    NamedNodePattern::NamedNode(predicate) => predicate.clone(),
                    NamedNodePattern::Variable(_) => return None,
                },
                object: term(&triple.object)?,
            }
            .into(),
        ),
    }
}

fn bind_term(
    estimate: &mut Estimate,
    pattern: &GroundTermPattern,
    values: Values,
    ids: &VariableTypes,
) {
    match pattern {
        GroundTermPattern::NamedNode(_) | GroundTermPattern::Literal(_) => (),
        GroundTermPattern::Variable(variable) => estimate.bind(ids.id(variable), values),
        #[cfg(feature = "sparql-12")]
        GroundTermPattern::Triple(triple) => {
            bind_term(estimate, &triple.subject, values, ids);
            if let NamedNodePattern::Variable(predicate) = &triple.predicate {
                estimate.bind(ids.id(predicate), Values::even(1.));
            }
            bind_term(estimate, &triple.object, values, ids);
        }
    }
}
