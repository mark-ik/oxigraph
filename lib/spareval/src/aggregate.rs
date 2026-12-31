//! The aggregates of GROUP BY

use crate::dataset::ExpressionTerm;
use crate::error::QueryEvaluationError;
use crate::eval::InternalTuple;
use crate::limits::{Limits, UsedMemory};
use crate::rows::RowSet;
#[cfg(feature = "sparql-12")]
use oxrdf::NamedOrBlankNode;
use std::hash::Hash;
use std::rc::Rc;

const STATES_PER_PIECE: usize = 1024;

/// An aggregate with its state for each group
pub trait Aggregate<T> {
    /// The groups get the numbers 0, 1, 2...
    fn add_group(&mut self) -> Result<(), QueryEvaluationError>;

    fn accumulate(
        &mut self,
        group: usize,
        solution: &InternalTuple<T>,
    ) -> Result<(), QueryEvaluationError>;

    fn finish(&mut self, group: usize) -> Option<ExpressionTerm>;
}

pub type AggregateBuilder<'a, T> = Box<dyn Fn(&Limits) -> Box<dyn Aggregate<T> + 'a> + 'a>;

type Evaluator<'a, T, V> =
    Rc<dyn Fn(&InternalTuple<T>) -> Result<Option<V>, QueryEvaluationError> + 'a>;

/// The state of SUM, MIN... for one group
pub trait Accumulator {
    fn accumulate(&mut self, element: ExpressionTerm) -> Result<(), QueryEvaluationError>;

    fn finish(&mut self) -> Option<ExpressionTerm>;

    /// The number of bytes used outside of the accumulator itself
    fn text_size(&self) -> usize {
        0
    }
}

pub fn count_solutions<'a, T: Clone + Eq + Hash + 'a>(distinct: bool) -> AggregateBuilder<'a, T> {
    if distinct {
        Box::new(|limits| {
            Box::new(CountDistinctSolutions {
                seen: RowSet::new(limits),
                counts: States::new(limits),
            })
        })
    } else {
        count(Rc::new(|_| Ok(Some(()))), |()| 0, false)
    }
}

pub fn count<'a, T: 'a, V: Clone + Eq + Hash + 'a>(
    evaluator: Evaluator<'a, T, V>,
    text_size: fn(&V) -> usize,
    distinct: bool,
) -> AggregateBuilder<'a, T> {
    Box::new(move |limits| {
        Box::new(Count {
            evaluator: Rc::clone(&evaluator),
            text_size,
            seen: distinct.then(|| RowSet::new(limits)),
            counts: States::new(limits),
        })
    })
}

pub fn sample<'a, T: 'a>(evaluator: Evaluator<'a, T, ExpressionTerm>) -> AggregateBuilder<'a, T> {
    Box::new(move |limits| {
        Box::new(Sample {
            evaluator: Rc::clone(&evaluator),
            samples: States::new(limits),
        })
    })
}

pub fn accumulate<'a, T: 'a, A: Accumulator + 'a>(
    evaluator: Evaluator<'a, T, ExpressionTerm>,
    distinct: bool,
    new_accumulator: impl Fn() -> A + 'a,
) -> AggregateBuilder<'a, T> {
    let new_accumulator = Rc::new(new_accumulator);
    Box::new(move |limits| {
        let new_accumulator = Rc::clone(&new_accumulator);
        Box::new(Accumulate {
            evaluator: Rc::clone(&evaluator),
            seen: distinct.then(|| RowSet::new(limits)),
            accumulators: States::new(limits),
            new_accumulator: move || new_accumulator(),
        })
    })
}

struct CountDistinctSolutions<T> {
    seen: RowSet<T>,
    counts: States<u64>,
}

impl<T: Clone + Eq + Hash> Aggregate<T> for CountDistinctSolutions<T> {
    fn add_group(&mut self) -> Result<(), QueryEvaluationError> {
        self.counts.push(0)
    }

    fn accumulate(
        &mut self,
        group: usize,
        solution: &InternalTuple<T>,
    ) -> Result<(), QueryEvaluationError> {
        let (_, is_new) = self.seen.insert(group, solution.values())?;
        *self.counts.get(group) += u64::from(is_new);
        Ok(())
    }

    fn finish(&mut self, group: usize) -> Option<ExpressionTerm> {
        to_integer(*self.counts.get(group))
    }
}

struct Count<'a, T, V> {
    evaluator: Evaluator<'a, T, V>,
    text_size: fn(&V) -> usize,
    /// Only for DISTINCT
    seen: Option<RowSet<V>>,
    counts: States<u64>,
}

impl<T, V: Clone + Eq + Hash> Aggregate<T> for Count<'_, T, V> {
    fn add_group(&mut self) -> Result<(), QueryEvaluationError> {
        self.counts.push(0)
    }

    fn accumulate(
        &mut self,
        group: usize,
        solution: &InternalTuple<T>,
    ) -> Result<(), QueryEvaluationError> {
        let Some(value) = (self.evaluator)(solution)? else {
            return Ok(());
        };
        if let Some(seen) = &mut self.seen
            && !is_new(seen, group, &[Some(value)], self.text_size)?
        {
            return Ok(());
        }
        *self.counts.get(group) += 1;
        Ok(())
    }

    fn finish(&mut self, group: usize) -> Option<ExpressionTerm> {
        to_integer(*self.counts.get(group))
    }
}

struct Sample<'a, T> {
    // TODO: add internal variant
    evaluator: Evaluator<'a, T, ExpressionTerm>,
    samples: States<Option<ExpressionTerm>>,
}

impl<T> Aggregate<T> for Sample<'_, T> {
    fn add_group(&mut self) -> Result<(), QueryEvaluationError> {
        self.samples.push(None)
    }

    fn accumulate(
        &mut self,
        group: usize,
        solution: &InternalTuple<T>,
    ) -> Result<(), QueryEvaluationError> {
        let sample = self.samples.get(group);
        if sample.is_none() {
            *sample = (self.evaluator)(solution)?;
            let text_size = sample.as_ref().map_or(0, text_size);
            self.samples.memory.add(text_size)?;
        }
        Ok(())
    }

    fn finish(&mut self, group: usize) -> Option<ExpressionTerm> {
        self.samples.get(group).take()
    }
}

struct Accumulate<'a, T, A, N> {
    evaluator: Evaluator<'a, T, ExpressionTerm>,
    /// Only for DISTINCT
    seen: Option<RowSet<ExpressionTerm>>,
    /// `None` after an error
    accumulators: States<Option<A>>,
    new_accumulator: N,
}

impl<T, A: Accumulator, N: Fn() -> A> Aggregate<T> for Accumulate<'_, T, A, N> {
    fn add_group(&mut self) -> Result<(), QueryEvaluationError> {
        self.accumulators.push(Some((self.new_accumulator)()))
    }

    fn accumulate(
        &mut self,
        group: usize,
        solution: &InternalTuple<T>,
    ) -> Result<(), QueryEvaluationError> {
        let state = self.accumulators.get(group);
        let Some(accumulator) = state else {
            return Ok(());
        };
        let Some(value) = (self.evaluator)(solution)? else {
            let old_text_size = accumulator.text_size();
            *state = None;
            self.accumulators.memory.change(old_text_size, 0)?;
            return Ok(());
        };
        let value = [Some(value)];
        if let Some(seen) = &mut self.seen
            && !is_new(seen, group, &value, text_size)?
        {
            return Ok(());
        }
        let [Some(value)] = value else {
            return Ok(());
        };
        let old_text_size = accumulator.text_size();
        accumulator.accumulate(value)?;
        let new_text_size = accumulator.text_size();
        self.accumulators
            .memory
            .change(old_text_size, new_text_size)
    }

    fn finish(&mut self, group: usize) -> Option<ExpressionTerm> {
        self.accumulators.get(group).as_mut()?.finish()
    }
}

fn is_new<V: Clone + Eq + Hash>(
    seen: &mut RowSet<V>,
    group: usize,
    value: &[Option<V>; 1],
    text_size: fn(&V) -> usize,
) -> Result<bool, QueryEvaluationError> {
    let (_, is_new) = seen.insert(group, value)?;
    if is_new {
        seen.add_memory(value.iter().flatten().map(text_size).sum())?;
    }
    Ok(is_new)
}

/// The number of bytes that a term uses outside of itself
pub fn text_size(term: &ExpressionTerm) -> usize {
    match term {
        ExpressionTerm::NamedNode(node) => node.as_str().len(),
        ExpressionTerm::BlankNode(node) => node.as_str().len(),
        ExpressionTerm::StringLiteral(value) => value.len(),
        ExpressionTerm::LangStringLiteral { value, language } => value.len() + language.len(),
        #[cfg(feature = "sparql-12")]
        ExpressionTerm::DirLangStringLiteral {
            value, language, ..
        } => value.len() + language.len(),
        ExpressionTerm::OtherTypedLiteral { value, datatype } => {
            value.len() + datatype.as_str().len()
        }
        #[cfg(feature = "sparql-12")]
        ExpressionTerm::Triple(triple) => {
            size_of_val(&**triple)
                + match &triple.subject {
                    NamedOrBlankNode::NamedNode(node) => node.as_str().len(),
                    NamedOrBlankNode::BlankNode(node) => node.as_str().len(),
                }
                + triple.predicate.as_str().len()
                + text_size(&triple.object)
        }
        _ => 0,
    }
}

pub fn to_integer(count: u64) -> Option<ExpressionTerm> {
    Some(ExpressionTerm::IntegerLiteral(
        i64::try_from(count).ok()?.into(),
    ))
}

/// One state for each group, in a few big pieces of memory
struct States<S> {
    pieces: Vec<Vec<S>>,
    memory: UsedMemory,
}

impl<S> States<S> {
    fn new(limits: &Limits) -> Self {
        Self {
            pieces: Vec::new(),
            memory: UsedMemory::new(limits),
        }
    }

    fn push(&mut self, state: S) -> Result<(), QueryEvaluationError> {
        if self
            .pieces
            .last()
            .is_none_or(|piece| piece.len() == STATES_PER_PIECE)
        {
            // There is often only one group, so the first piece starts small
            let capacity = if self.pieces.is_empty() {
                1
            } else {
                STATES_PER_PIECE
            };
            self.memory.add(capacity * size_of::<S>())?;
            self.pieces.push(Vec::with_capacity(capacity));
        }
        let piece = self.pieces.last_mut().unwrap();
        let capacity = piece.capacity();
        piece.push(state);
        self.memory.add_growth(piece, capacity)
    }

    fn get(&mut self, group: usize) -> &mut S {
        &mut self.pieces[group / STATES_PER_PIECE][group % STATES_PER_PIECE]
    }
}
