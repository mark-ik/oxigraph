//! For loops whose right side is a [`LookUp`]

use crate::error::QueryEvaluationError;
use crate::eval::{HashJoinIterator, InternalTuple, InternalTuplesIterator, error_before_drop};
use crate::lookup::{KnownValue, LookUp, LookUpSubject, ToRead};
use crate::rows::JoinTable;
use std::hash::Hash;
use std::iter::empty;
use std::mem::replace;
use std::rc::Rc;

/// How many solutions of the left side are at first kept to look for their values together
const FIRST_BATCH: usize = 1_000;
/// How many times more the next time
const BATCH_GROWTH: usize = 100;

/// Several terms might be equal to the value of a solution of the left side. These solutions are kept,
/// to read the pattern only once for a lot of them.
pub struct LookUpJoinIterator<'a, T> {
    left: InternalTuplesIterator<'a, T>,
    is_left_done: bool,
    look_up: Rc<LookUp<'a, T>>,
    /// What all the solutions of the pattern start with
    common_start: InternalTuple<T>,
    kept: JoinTable<T>,
    /// The known variable whose values are the ones of `kept`
    known: Option<usize>,
    batch: usize,
    current: InternalTuplesIterator<'a, T>,
}

impl<'a, T: Clone + Eq + Hash + 'a> LookUpJoinIterator<'a, T> {
    /// `left` are the solutions that start with `from`
    pub fn new(
        left: InternalTuplesIterator<'a, T>,
        from: InternalTuple<T>,
        look_up: Rc<LookUp<'a, T>>,
    ) -> Self {
        let mut common_start = from;
        for known in &look_up.known {
            if let KnownValue::Constants(terms) = &known.value {
                if let ([term], false) = (&**terms, common_start.contains(known.variable)) {
                    common_start.set(known.variable, term.clone());
                }
            }
        }
        Self {
            left,
            is_left_done: false,
            common_start,
            kept: JoinTable::new(&[], &look_up.limits),
            known: None,
            batch: FIRST_BATCH,
            current: Box::new(empty()),
            look_up,
        }
    }

    /// Reads the pattern for a solution of the left side, or keeps it for later
    fn add(&mut self, solution: InternalTuple<T>) -> Result<(), QueryEvaluationError> {
        // It might be that nothing is read
        self.look_up.limits.ensure_alive()?;
        let to_read = self.look_up.to_read(&solution);
        if let ToRead::Comparable {
            start,
            known,
            value,
        } = &to_read
        {
            // A subject has only a few quads, it is not worth reading the ones of all the others
            let has_own_subject = match self.look_up.pattern.subject {
                LookUpSubject::Variable(subject) => {
                    start.contains(subject) && !self.common_start.contains(subject)
                }
                LookUpSubject::Constant | LookUpSubject::Other => false,
            };
            if !has_own_subject && *self.known.get_or_insert(*known) == *known {
                return self.kept.push_with_value(start.values(), *value);
            }
        }
        self.current = self.look_up.read(solution, to_read);
        Ok(())
    }

    /// Reads the pattern for all the solutions that have been kept
    fn read_for_kept(&mut self, known: usize) -> InternalTuplesIterator<'a, T> {
        let look_up = &self.look_up;
        let mut kept = replace(&mut self.kept, JoinTable::new(&[], &look_up.limits));
        self.known = None;
        self.batch = self.batch.saturating_mul(BATCH_GROWTH);
        if let Err(error) = kept.index() {
            return error_before_drop(error, kept);
        }
        let solutions = HashJoinIterator::new(
            (look_up.pattern.read)(self.common_start.clone()),
            look_up.known[known].variable_hash().cloned(),
            kept,
            &look_up.limits,
        );
        look_up.filter(Box::new(solutions), false)
    }
}

impl<'a, T: Clone + Eq + Hash + 'a> Iterator for LookUpJoinIterator<'a, T> {
    type Item = Result<InternalTuple<T>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(solution) = self.current.next() {
                return Some(solution);
            }
            if self.is_left_done || self.kept.len() >= self.batch {
                if let Some(known) = self.known {
                    self.current = self.read_for_kept(known);
                    continue;
                }
            }
            if self.is_left_done {
                return None;
            }
            match self.left.next() {
                Some(Ok(solution)) => {
                    if let Err(error) = self.add(solution) {
                        return Some(Err(error));
                    }
                }
                Some(Err(error)) => return Some(Err(error)),
                None => self.is_left_done = true,
            }
        }
    }
}
