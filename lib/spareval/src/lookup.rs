//! Filters that tell the value of a variable, like `?s :p ?v FILTER(?v = ?w)`.
//!
//! Only what has this value is read, instead of comparing everything with it.

use crate::error::QueryEvaluationError;
use crate::eval::{
    InternalTuple, InternalTupleEvaluator, InternalTuplesIterator, error_before_drop,
};
use crate::expression::ExpressionEvaluator;
use crate::limits::Limits;
use crate::rows::JoinTable;
use crate::values::ValueHash;
use std::cell::RefCell;
use std::hash::Hash;
use std::iter::{empty, from_fn};
use std::rc::Rc;

/// After as many times that the same is read to find equal values, it is kept in memory
const READS_BEFORE_TABLE: usize = 4;

/// A quad pattern or a path with a filter that tells values of its variables
pub struct LookUp<'a, T> {
    pub pattern: LookUpPattern<'a, T>,
    /// What the filter tells
    pub known: Vec<KnownVariable<'a, T>>,
    /// The conditions that tell it
    pub known_conditions: Condition<'a, T>,
    pub other_conditions: Option<Condition<'a, T>>,
    pub limits: Limits,
    /// What has been read last to find equal values
    pub last_read: RefCell<Option<LastRead<T>>>,
}

pub struct LookUpPattern<'a, T> {
    pub read: InternalTupleEvaluator<'a, T>,
    pub variables: Vec<usize>,
    pub subject: LookUpSubject,
}

#[derive(Clone, Copy)]
pub enum LookUpSubject {
    Constant,
    Variable(usize),
    Other,
}

pub struct KnownVariable<'a, T> {
    pub variable: usize,
    pub value: KnownValue<'a, T>,
}

pub enum KnownValue<'a, T> {
    /// The value is one of them
    Constants(Rc<[T]>),
    Computed {
        /// `None` if it fails
        value: ExpressionEvaluator<'a, InternalTuple<T>, ComputedValue<T>>,
        /// The hash of the value of the variable itself
        variable_hash: ExpressionEvaluator<'a, InternalTuple<T>, ValueHash>,
    },
}

pub enum ComputedValue<T> {
    Term(T),
    /// Several terms might be equal to it
    Comparable(ValueHash),
}

pub struct LastRead<T> {
    start: InternalTuple<T>,
    times: usize,
    table: Option<Rc<JoinTable<T>>>,
}

/// The conditions of a filter
pub struct Condition<'a, T> {
    pub evaluator: ExpressionEvaluator<'a, InternalTuple<T>, bool>,
    /// c.f. `EvalDataset`
    pub error: Rc<RefCell<Option<QueryEvaluationError>>>,
}

impl<T> Clone for Condition<'_, T> {
    fn clone(&self) -> Self {
        Self {
            evaluator: Rc::clone(&self.evaluator),
            error: Rc::clone(&self.error),
        }
    }
}

impl<'a, T: 'a> Condition<'a, T> {
    pub fn filter(
        &self,
        solutions: impl Iterator<Item = Result<InternalTuple<T>, QueryEvaluationError>> + 'a,
    ) -> InternalTuplesIterator<'a, T> {
        let Self { evaluator, error } = self.clone();
        Box::new(solutions.filter_map(move |solution| {
            let solution = match solution {
                Ok(solution) => solution,
                Err(error) => return Some(Err(error)),
            };
            let is_kept = evaluator(&solution).unwrap_or(false);
            if let Some(error) = error.take() {
                return Some(Err(error));
            }
            is_kept.then_some(Ok(solution))
        }))
    }
}

/// What a look-up has to read
pub enum ToRead<T> {
    Nothing,
    Terms {
        start: InternalTuple<T>,
        /// The values of a variable, if there are several ones
        alternatives: Option<(usize, Rc<[T]>)>,
        /// If what is read has the known values
        is_exact: bool,
    },
    /// All of it, to compare the values of a variable
    Comparable {
        start: InternalTuple<T>,
        known: usize,
        value: ValueHash,
    },
}

impl<'a, T: Clone + Eq + Hash + 'a> LookUp<'a, T> {
    pub fn evaluate(&self, from: InternalTuple<T>) -> InternalTuplesIterator<'a, T> {
        let to_read = self.to_read(&from);
        self.read(from, to_read)
    }

    pub fn to_read(&self, from: &InternalTuple<T>) -> ToRead<T> {
        let mut start = from.clone();
        let mut alternatives = None;
        let mut is_exact = true;
        let mut comparable = None;
        for (i, KnownVariable { variable, value }) in self.known.iter().enumerate() {
            if from.contains(*variable) {
                is_exact = false;
                continue;
            }
            match value {
                KnownValue::Constants(terms) => {
                    if let [term] = &**terms {
                        start.set(*variable, term.clone());
                    } else if self.pattern.is_subject_known(from) {
                        is_exact = false;
                    } else {
                        alternatives = Some((*variable, Rc::clone(terms)));
                    }
                }
                KnownValue::Computed { value: compute, .. } => match compute(from) {
                    Some(ComputedValue::Term(term)) => start.set(*variable, term),
                    Some(ComputedValue::Comparable(value)) => {
                        comparable.get_or_insert((i, value));
                    }
                    None => return ToRead::Nothing,
                },
            }
        }
        match comparable {
            Some((known, value)) => ToRead::Comparable {
                start,
                known,
                value,
            },
            None => ToRead::Terms {
                start,
                alternatives,
                is_exact,
            },
        }
    }

    pub fn read(
        &self,
        from: InternalTuple<T>,
        to_read: ToRead<T>,
    ) -> InternalTuplesIterator<'a, T> {
        match to_read {
            ToRead::Nothing => Box::new(empty()),
            ToRead::Terms {
                start,
                alternatives,
                is_exact,
            } => {
                let solutions = if let Some((variable, terms)) = alternatives {
                    let read = Rc::clone(&self.pattern.read);
                    Box::new((0..terms.len()).flat_map(move |i| {
                        let mut start = start.clone();
                        start.set(variable, terms[i].clone());
                        read(start)
                    }))
                } else {
                    (self.pattern.read)(start)
                };
                self.filter(solutions, is_exact)
            }
            ToRead::Comparable {
                start,
                known,
                value,
            } => match self.table(known, &start) {
                Ok(None) => self.filter((self.pattern.read)(start), false),
                Ok(Some(table)) => {
                    let mut candidates = table.candidates_with_value(&from, value);
                    let limits = self.limits.clone();
                    let solutions = from_fn(move || {
                        loop {
                            let values = table.next(&mut candidates)?;
                            if let Err(error) = limits.ensure_alive() {
                                return Some(Err(error));
                            }
                            if let Some(solution) = from.combine_with_values(values) {
                                return Some(Ok(solution));
                            }
                        }
                    });
                    self.filter(Box::new(solutions), false)
                }
                Err(error) => error,
            },
        }
    }

    pub fn filter(
        &self,
        mut solutions: InternalTuplesIterator<'a, T>,
        is_exact: bool,
    ) -> InternalTuplesIterator<'a, T> {
        if !is_exact {
            solutions = self.known_conditions.filter(solutions);
        }
        match &self.other_conditions {
            Some(conditions) => conditions.filter(solutions),
            None => solutions,
        }
    }

    /// What starts like this, by the value of a known variable. `None` if it has not been read often enough.
    fn table(
        &self,
        known: usize,
        start: &InternalTuple<T>,
    ) -> Result<Option<Rc<JoinTable<T>>>, InternalTuplesIterator<'a, T>> {
        let start = start.restricted_to(&self.pattern.variables);
        let mut last_read = self.last_read.borrow_mut();
        let last_read = match &mut *last_read {
            // The known variable is the same then, it is the first one that the start has no value for
            Some(last) if last.start == start && last.start.graph_name() == start.graph_name() => {
                last
            }
            last => last.insert(LastRead {
                start,
                times: 0,
                table: None,
            }),
        };
        if last_read.table.is_none() {
            last_read.times += 1;
            if last_read.times > READS_BEFORE_TABLE {
                let mut solutions = (self.pattern.read)(last_read.start.clone());
                let mut table = JoinTable::new(&[], &self.limits);
                if let Err(error) = table.fill(&mut solutions, self.known[known].variable_hash()) {
                    return Err(error_before_drop(error, (table, solutions)));
                }
                last_read.table = Some(Rc::new(table));
            }
        }
        Ok(last_read.table.clone())
    }
}

impl<T> LookUpPattern<'_, T> {
    /// If it is, there is only a little to read
    fn is_subject_known(&self, from: &InternalTuple<T>) -> bool {
        match self.subject {
            LookUpSubject::Constant => true,
            LookUpSubject::Variable(variable) => from.contains(variable),
            LookUpSubject::Other => false,
        }
    }
}

impl<'a, T> KnownVariable<'a, T> {
    pub fn variable_hash(&self) -> Option<&ExpressionEvaluator<'a, InternalTuple<T>, ValueHash>> {
        match &self.value {
            KnownValue::Constants(_) => None,
            KnownValue::Computed { variable_hash, .. } => Some(variable_hash),
        }
    }
}
