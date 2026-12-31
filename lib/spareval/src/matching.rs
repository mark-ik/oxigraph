//! Cache a disjoint inner pattern for an equality in EXISTS. A read
//! error beyond the first match must not become a failure of that match.
use crate::error::QueryEvaluationError;
use crate::eval::{InternalTuple, InternalTuplesIterator, LeftCondition};
use crate::limits::Limits;
use crate::rows::JoinTable;
use crate::values::ValueEvaluator;
use std::hash::Hash;

/// Reuse the held lookup threshold. A single EXISTS must not pay for a
/// table or scan beyond its first match.
const READS_BEFORE_TABLE: usize = 4;

pub(crate) struct Matches<'a, T> {
    left: ValueEvaluator<'a, T>,
    right: ValueEvaluator<'a, T>,
    condition: LeftCondition<'a, T>,
    table: JoinTable<T>,
    reads: usize,
    source: Option<InternalTuplesIterator<'a, T>>,
    indexed: bool,
}

impl<'a, T: Clone + Eq + Hash> Matches<'a, T> {
    pub fn new(
        left: ValueEvaluator<'a, T>,
        right: ValueEvaluator<'a, T>,
        condition: LeftCondition<'a, T>,
        limits: &Limits,
    ) -> Self {
        Self {
            left,
            right,
            condition,
            table: JoinTable::new(&[], limits),
            reads: 0,
            source: None,
            indexed: false,
        }
    }

    pub fn has_match(
        &mut self,
        tuple: &InternalTuple<T>,
        read: impl FnOnce() -> InternalTuplesIterator<'a, T>,
    ) -> Result<bool, QueryEvaluationError> {
        self.table.check()?;
        let matches = |row: &[Option<T>]| -> Result<bool, QueryEvaluationError> {
            let Some(combined) = tuple.combine_values(row) else {
                return Ok(false);
            };
            Ok((self.condition)(&combined)? == Some(true))
        };
        if self.indexed {
            let Some(key) = (self.left)(tuple)? else {
                return Ok(false);
            };
            let mut candidates = self.table.candidates_with_value(tuple, key);
            while let Some(row) = self.table.next(&mut candidates) {
                self.table.check()?;
                if matches(row)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        self.reads += 1;
        if self.reads < READS_BEFORE_TABLE {
            for right in read() {
                self.table.check()?;
                if matches(right?.values())? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        for i in 0..self.table.len() {
            self.table.check()?;
            if matches(self.table.get(i))? {
                return Ok(true);
            }
        }
        for right in self.source.get_or_insert_with(read) {
            self.table.check()?;
            let right = right?;
            if let Some(key) = (self.right)(&right)? {
                self.table.push_with_value(right.values(), key)?;
                if matches(right.values())? {
                    return Ok(true);
                }
            }
        }
        self.source = None;
        self.table.index()?;
        self.indexed = true;
        Ok(false)
    }
}
