//! Use fixed filter terms as index keys. For a correlated value, probe the
//! index directly if only one RDF term can match, or group probes by value.
//! The original expression still decides which candidate rows survive.

use super::{
    Expression, ExpressionEvaluator, ExpressionTerm, InternalTuple, InternalTupleEvaluator,
    InternalTuplesIterator, JoinIterator, JoinTable, LeftCondition, Limits, QueryEvaluationError,
    QueryExpression, QueryableDataset, SimpleEvaluator, TermPattern, ValueEvaluator, ValueHash,
    Variable, encode_variable, error_before_drop,
};
use oxrdf::vocab::xsd;
use spargebra::vocab::sparql;
use std::collections::HashSet;
use std::hash::Hash;
use std::iter::{empty, once};
use std::mem::replace;
use std::rc::Rc;

type KeyReader<'a, T> = ExpressionEvaluator<'a, InternalTuple<T>, Key<T>, QueryEvaluationError>;

enum Key<T> {
    Term(T),
    Value(ValueHash),
}

struct Correlation<'a, T> {
    variable: usize,
    key: KeyReader<'a, T>,
    hash: ValueEvaluator<'a, T>,
}

pub(super) struct Probe<'a, T> {
    read: InternalTupleEvaluator<'a, T>,
    test: LeftCondition<'a, T>,
    subject: Option<usize>,
    constants: Vec<(usize, T)>,
    choices: Option<(usize, Rc<[T]>)>,
    correlation: Option<Correlation<'a, T>>,
    limits: Limits,
}

fn equality(expr: &Expression) -> Option<(&Expression, &Expression, bool)> {
    let Expression::FunctionCall(f, args) = expr else {
        return None;
    };
    let [a, b] = args.as_slice() else { return None };
    (*f == sparql::EQUALS || *f == sparql::SAME_TERM).then_some((a, b, *f == sparql::SAME_TERM))
}

fn fixed(expr: &Expression, same: bool) -> bool {
    match expr {
        Expression::NamedNode(_) => true,
        Expression::Literal(literal) => {
            same || literal.language().is_some() || literal.datatype() == &xsd::STRING
        }
        _ => false,
    }
}

fn constants(expr: &Expression) -> Option<(&Variable, Vec<&Expression>)> {
    if let Expression::FunctionCall(f, args) = expr
        && *f == sparql::IN
        && let [Expression::Variable(var), values @ ..] = args.as_slice()
        && !values.is_empty()
        && values.iter().all(|v| fixed(v, false))
    {
        return Some((var, values.iter().collect()));
    }
    let parts = if let Expression::Or(parts) = expr {
        parts.as_slice()
    } else {
        std::slice::from_ref(expr)
    };
    let mut name = None;
    let mut values = Vec::new();
    for part in parts {
        let (a, b, same) = equality(part)?;
        let ((Expression::Variable(var), value) | (value, Expression::Variable(var))) = (a, b)
        else {
            return None;
        };
        if !fixed(value, same) || name.replace(var).is_some_and(|v| v != var) {
            return None;
        }
        values.push(value);
    }
    Some((name?, values))
}

// Never move an arbitrary callback or an EXISTS into a different scope.
fn repeatable(expr: &Expression, callbacks: &super::CustomFunctionRegistry) -> bool {
    match expr {
        Expression::Variable(_) | Expression::NamedNode(_) | Expression::Literal(_) => true,
        Expression::And(args) | Expression::Or(args) => {
            args.iter().all(|e| repeatable(e, callbacks))
        }
        Expression::FunctionCall(f, args)
            if [
                sparql::EQUALS,
                sparql::NOT_EQUALS,
                sparql::LOGICAL_NOT,
                sparql::SAME_TERM,
                sparql::IN,
                sparql::ADD,
                sparql::SUBTRACT,
                sparql::MULTIPLY,
                sparql::DIVIDE,
                sparql::STR,
                sparql::CONCAT,
                sparql::LCASE,
                xsd::INTEGER,
            ]
            .contains(f)
                && !callbacks.contains_key(f) =>
        {
            args.iter().all(|e| repeatable(e, callbacks))
        }
        _ => false,
    }
}

fn exact(value: &ExpressionTerm) -> bool {
    matches!(
        value,
        ExpressionTerm::NamedNode(_)
            | ExpressionTerm::BlankNode(_)
            | ExpressionTerm::StringLiteral(_)
            | ExpressionTerm::LangStringLiteral { .. }
    )
}

fn key_reader<'a, D: QueryableDataset<'a>>(
    evaluator: &SimpleEvaluator<'a, D>,
    expr: &Expression,
    same: bool,
    vars: &mut Vec<Variable>,
    children: &mut Vec<Rc<super::EvalNodeWithStats>>,
) -> Result<KeyReader<'a, D::InternalTerm>, QueryEvaluationError> {
    let dataset = Rc::clone(&evaluator.dataset);
    if let Expression::Variable(var) = expr {
        let at = encode_variable(vars, var);
        return Ok(Rc::new(move |row| {
            let Some(term) = row.get(at) else {
                return Ok(None);
            };
            if same {
                return Ok(Some(Key::Term(term.clone())));
            }
            let value = dataset.externalize_expression_term(term.clone())?;
            if exact(&value) {
                return Ok(Some(Key::Term(term.clone())));
            }
            Ok(ValueHash::new(&value, false).map(Key::Value))
        }));
    }
    let value = evaluator.expression_evaluator(expr, vars, children)?;
    Ok(Rc::new(move |row| {
        let Some(value) = value(row)? else {
            return Ok(None);
        };
        if same || exact(&value) {
            return Ok(Some(Key::Term(dataset.internalize_expression_term(value)?)));
        }
        Ok(ValueHash::new(&value, false).map(Key::Value))
    }))
}

// A named subject or a string computed from the other pattern can be
// looked up directly. Do not correlate a subquery, a service or a path.
pub(super) fn indexed_join<'q>(
    inner: &'q QueryExpression,
    filter: &Expression,
) -> Option<(&'q QueryExpression, &'q QueryExpression)> {
    // The optimizer can lift the test out of LATERAL. Its right side
    // still sees the left bindings, just as in the unoptimized form.
    #[cfg(feature = "sep-0006")]
    if let QueryExpression::Lateral { left, right } = inner {
        return Some((left, right));
    }
    let QueryExpression::Join { left, right, .. } = inner else {
        return None;
    };
    let (a, b, _) = equality(filter)?;
    for (source, target) in [
        (left.as_ref(), right.as_ref()),
        (right.as_ref(), left.as_ref()),
    ] {
        let QueryExpression::QuadPattern { subject, .. } = target else {
            return None;
        };
        if !matches!(source, QueryExpression::QuadPattern { .. }) {
            return None;
        }
        let mut given = HashSet::new();
        source.lookup_used_variables(&mut |v| {
            given.insert(v);
        });
        let mut wanted = HashSet::new();
        target.lookup_used_variables(&mut |v| {
            wanted.insert(v);
        });
        if !given.is_disjoint(&wanted) {
            return None;
        }
        for (var, expr) in [(a, b), (b, a)] {
            if let Expression::Variable(v) = var
                && wanted.contains(v)
                && (matches!(subject, TermPattern::Variable(s) if s==v)
                    || matches!(expr,Expression::FunctionCall(f,_) if *f==sparql::CONCAT))
                && !expr.used_variables().is_empty()
                && expr.used_variables().is_subset(&given)
            {
                return Some((source, target));
            }
        }
    }
    None
}

pub(super) fn compile<'a, D: QueryableDataset<'a>>(
    evaluator: &SimpleEvaluator<'a, D>,
    inner: &QueryExpression,
    filter: &Expression,
    vars: &mut Vec<Variable>,
    children: &mut Vec<Rc<super::EvalNodeWithStats>>,
) -> Result<Option<Probe<'a, D::InternalTerm>>, QueryEvaluationError> {
    let QueryExpression::QuadPattern { subject, .. } = inner else {
        return Ok(None);
    };
    if !repeatable(filter, &evaluator.custom_functions) {
        return Ok(None);
    }
    let mut available = HashSet::new();
    inner.lookup_used_variables(&mut |v| {
        available.insert(v);
    });
    let conditions = if let Expression::And(parts) = filter {
        parts.as_slice()
    } else {
        std::slice::from_ref(filter)
    };
    let mut bindings = Vec::new();
    let mut choices = None;
    let mut correlation = None;
    for condition in conditions {
        if let Some((var, values)) = constants(condition)
            && available.contains(var)
        {
            let mut seen = HashSet::new();
            let terms = values
                .into_iter()
                .filter(|v| seen.insert(*v))
                .map(|v| match v {
                    Expression::NamedNode(n) => evaluator.encode_term(n.clone()),
                    Expression::Literal(l) => evaluator.encode_term(l.clone()),
                    _ => unreachable!(),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let index = encode_variable(vars, var);
            if terms.len() == 1 {
                bindings.push((index, terms.into_iter().next().unwrap()));
            } else if choices.is_none() && matches!(subject, TermPattern::Variable(_)) {
                choices = Some((index, terms.into()));
            }
        } else if correlation.is_none()
            && let Some((a, b, same)) = equality(condition)
        {
            for (pattern, value) in [(a, b), (b, a)] {
                if let Expression::Variable(var) = pattern
                    && available.contains(var)
                    && !value.used_variables().is_empty()
                    && value
                        .used_variables()
                        .iter()
                        .all(|v| !available.contains(v))
                {
                    correlation = Some(Correlation {
                        variable: encode_variable(vars, var),
                        key: key_reader(evaluator, value, same, vars, children)?,
                        hash: evaluator.value_evaluator(pattern, same, vars, children)?,
                    });
                    break;
                }
            }
        }
    }
    if bindings.is_empty() && choices.is_none() && correlation.is_none() {
        return Ok(None);
    }
    let (read, stats) = evaluator.query_expression_evaluator(inner, vars);
    children.push(stats);
    Ok(Some(Probe {
        read: read?,
        test: evaluator.effective_boolean_value_expression_evaluator(filter, vars, children)?,
        subject: if let TermPattern::Variable(v) = subject {
            Some(encode_variable(vars, v))
        } else {
            None
        },
        constants: bindings,
        choices,
        correlation,
        limits: evaluator.dataset.limits.clone(),
    }))
}
impl<'a, T: Clone + Eq + Hash + 'a> Probe<'a, T> {
    fn bind(&self, row: &mut InternalTuple<T>) {
        for (i, term) in &self.constants {
            if !row.contains(*i) {
                row.set(*i, term.clone());
            }
        }
    }

    fn read_row(&self, row: InternalTuple<T>) -> InternalTuplesIterator<'a, T> {
        if let Some((i, terms)) = &self.choices
            && !row.contains(*i)
            && self.subject.is_some_and(|s| !row.contains(s))
        {
            let read = Rc::clone(&self.read);
            let index = *i;
            let terms = Rc::clone(terms);
            let limits = self.limits.clone();
            return Box::new((0..terms.len()).flat_map(
                move |n| -> InternalTuplesIterator<'a, T> {
                    if let Err(e) = limits.ensure_alive() {
                        return Box::new(once(Err(e)));
                    }
                    let mut start = row.clone();
                    start.set(index, terms[n].clone());
                    read(start)
                },
            ));
        }
        (self.read)(row)
    }

    fn filter(&self, input: InternalTuplesIterator<'a, T>) -> InternalTuplesIterator<'a, T> {
        let test = Rc::clone(&self.test);
        Box::new(input.filter_map(move |row| {
            let row = match row {
                Ok(row) => row,
                Err(e) => return Some(Err(e)),
            };
            match test(&row) {
                Ok(Some(true)) => Some(Ok(row)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }
        }))
    }

    pub(super) fn single(&self, mut row: InternalTuple<T>) -> InternalTuplesIterator<'a, T> {
        self.bind(&mut row);
        if let Some(c) = &self.correlation
            && !row.contains(c.variable)
        {
            match (c.key)(&row) {
                Ok(Some(Key::Term(t))) => row.set(c.variable, t),
                Ok(Some(Key::Value(_))) => (),
                Ok(None) => return Box::new(empty()),
                Err(e) => return Box::new(once(Err(e))),
            }
        }
        self.filter(self.read_row(row))
    }

    pub(super) fn batch(
        self,
        left: InternalTupleEvaluator<'a, T>,
    ) -> InternalTupleEvaluator<'a, T> {
        let probe = Rc::new(self);
        Rc::new(move |mut from| {
            let left = left(from.clone());
            probe.bind(&mut from);
            let kept = JoinTable::new(&[], &probe.limits);
            probe.filter(Box::new(Batch {
                probe: Rc::clone(&probe),
                left,
                from,
                kept,
                threshold: 1_000,
                current: Box::new(empty()),
                done: false,
            }))
        })
    }
}

struct Batch<'a, T> {
    probe: Rc<Probe<'a, T>>,
    left: InternalTuplesIterator<'a, T>,
    from: InternalTuple<T>,
    kept: JoinTable<T>,
    threshold: usize,
    current: InternalTuplesIterator<'a, T>,
    done: bool,
}

impl<'a, T: Clone + Eq + Hash + 'a> Batch<'a, T> {
    fn add(&mut self, mut row: InternalTuple<T>) -> Result<(), QueryEvaluationError> {
        self.probe.limits.ensure_alive()?;
        self.probe.bind(&mut row);
        if let Some(c) = &self.probe.correlation
            && !row.contains(c.variable)
        {
            match (c.key)(&row)? {
                Some(Key::Term(term)) => row.set(c.variable, term),
                Some(Key::Value(value)) => {
                    if !self
                        .probe
                        .subject
                        .is_some_and(|v| row.contains(v) && !self.from.contains(v))
                    {
                        return self.kept.push_with_value(row.values(), value);
                    }
                }
                None => return Ok(()),
            }
        }
        self.current = self.probe.read_row(row);
        Ok(())
    }

    fn flush(&mut self) -> InternalTuplesIterator<'a, T> {
        let mut kept = replace(&mut self.kept, JoinTable::new(&[], &self.probe.limits));
        self.threshold = self.threshold.saturating_mul(100);
        if let Err(e) = kept.index() {
            return error_before_drop(e, kept);
        }
        let mut join = JoinIterator::new(self.probe.read_row(self.from.clone()), kept, None);
        join.probe_value = self.probe.correlation.as_ref().map(|c| Rc::clone(&c.hash));
        Box::new(join)
    }
}

impl<'a, T: Clone + Eq + Hash + 'a> Iterator for Batch<'a, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(row) = self.current.next() {
                return Some(row);
            }
            if self.done || self.kept.len() >= self.threshold {
                if !self.kept.is_empty() {
                    self.current = self.flush();
                    continue;
                }
                if self.done {
                    return None;
                }
            }
            match self.left.next() {
                Some(Ok(row)) => {
                    if let Err(e) = self.add(row) {
                        return Some(Err(e));
                    }
                }
                Some(Err(e)) => return Some(Err(e)),
                None => self.done = true,
            }
        }
    }
}
