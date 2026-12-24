//! The solutions that joins, DISTINCT, ORDER BY and GROUP BY have to keep in memory

use crate::error::QueryEvaluationError;
use crate::eval::InternalTuple;
use crate::limits::{Limits, UsedMemory};
use rustc_hash::FxHasher;
use std::hash::{Hash, Hasher};
use std::mem::replace;

const ROWS_PER_PIECE: usize = 1024;

/// Solutions, copied one after the other into a few big pieces of memory.
///
/// One allocation for each solution would need a few times this memory and,
/// if there are millions of them, a cancelled query would take long to free them.
pub struct Rows<T> {
    pieces: Vec<Piece<T>>,
    len: usize,
    memory: UsedMemory,
}

struct Piece<T> {
    cells: Vec<Option<T>>,
    /// Number of cells of each row. The end of the shorter rows is unbound.
    width: usize,
}

impl<T: Clone> Rows<T> {
    pub fn new(limits: &Limits) -> Self {
        Self {
            pieces: Vec::new(),
            len: 0,
            memory: UsedMemory::new(limits),
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn push(&mut self, row: &[Option<T>]) -> Result<(), QueryEvaluationError> {
        let rows = self.len % ROWS_PER_PIECE;
        if rows == 0 {
            // Most of the operators only get a few rows, so the first piece starts small
            let capacity = if self.len == 0 {
                0
            } else {
                ROWS_PER_PIECE * row.len()
            };
            self.memory.ensure_alive()?;
            self.memory.add(capacity * size_of::<Option<T>>())?;
            self.pieces.push(Piece {
                cells: Vec::with_capacity(capacity),
                width: row.len(),
            });
        }
        let piece = self.pieces.last_mut().unwrap();
        let capacity = piece.cells.capacity();
        if row.len() > piece.width {
            piece.widen(rows, row.len());
        }
        piece.cells.extend_from_slice(row);
        piece.cells.resize((rows + 1) * piece.width, None);
        self.len += 1;
        self.memory.add_growth(&piece.cells, capacity)
    }

    pub fn get(&self, row: usize) -> &[Option<T>] {
        let piece = &self.pieces[row / ROWS_PER_PIECE];
        let start = row % ROWS_PER_PIECE * piece.width;
        without_unbound_end(&piece.cells[start..start + piece.width])
    }
}

impl<T: Clone> Piece<T> {
    fn widen(&mut self, rows: usize, width: usize) {
        let mut cells = vec![None; rows * width];
        for row in 0..rows {
            cells[row * width..][..self.width]
                .clone_from_slice(&self.cells[row * self.width..][..self.width]);
        }
        self.cells = cells;
        self.width = width;
    }
}

fn without_unbound_end<T>(mut row: &[Option<T>]) -> &[Option<T>] {
    while let [start @ .., None] = row {
        row = start;
    }
    row
}

/// The solutions of one side of a join, to be found by their values of the join keys
pub struct JoinTable<T> {
    rows: Rows<T>,
    keys: Vec<usize>,
    /// The last row for each hash, plus one
    last: Vec<u32>,
    /// The row with the same hash before each row, plus one
    previous: Vec<u32>,
}

/// The rows of a [`JoinTable`] that are still to be compared with a solution
#[derive(Clone, Copy, Default)]
pub struct JoinCandidates(u32);

impl<T: Clone + Hash> JoinTable<T> {
    /// Without `keys` all the rows are candidates
    pub fn new(keys: &[usize], limits: &Limits) -> Self {
        Self {
            rows: Rows::new(limits),
            keys: keys.into(),
            last: Vec::new(),
            previous: Vec::new(),
        }
    }

    /// To be called once
    pub fn fill(
        &mut self,
        solutions: impl IntoIterator<Item = Result<InternalTuple<T>, QueryEvaluationError>>,
    ) -> Result<(), QueryEvaluationError> {
        for solution in solutions {
            self.rows.push(solution?.values())?;
        }
        if self.keys.is_empty() || self.is_empty() {
            return Ok(());
        }
        let rows = self.rows.len();
        let hashes = (rows + rows / 2).next_power_of_two();
        self.rows.memory.add((hashes + rows) * size_of::<u32>())?;
        self.last = vec![0; hashes];
        self.previous = vec![0; rows];
        for row in 0..rows {
            if row % ROWS_PER_PIECE == 0 {
                self.rows.memory.ensure_alive()?;
            }
            let hash = self.hash(self.rows.get(row));
            self.previous[row] = replace(&mut self.last[hash], row_number(row + 1)?);
        }
        Ok(())
    }

    fn hash(&self, row: &[Option<T>]) -> usize {
        let values = self.keys.iter().map(|key| row.get(*key).unwrap_or(&None));
        hash_values(0, values) as usize & (self.last.len() - 1)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.len() == 0
    }

    /// The rows that might be compatible with the solution. Some of them might not even have the same keys.
    pub fn candidates(
        &self,
        solution: &InternalTuple<T>,
    ) -> Result<JoinCandidates, QueryEvaluationError> {
        Ok(JoinCandidates(if self.keys.is_empty() || self.is_empty() {
            row_number(self.rows.len())?
        } else {
            self.last[self.hash(solution.values())]
        }))
    }

    pub fn next(&self, candidates: &mut JoinCandidates) -> Option<&[Option<T>]> {
        let row = candidates.0.checked_sub(1)?;
        candidates.0 = if self.keys.is_empty() {
            row
        } else {
            self.previous[row as usize]
        };
        Some(self.rows.get(row as usize))
    }
}

/// Different rows, or rows that are different in each group
pub struct RowSet<T> {
    rows: Rows<T>,
    /// The group of each row, 0 if there are not enough elements
    groups: Vec<u32>,
    hashes: Vec<u32>,
    /// The number of each row plus one, at the place given by its hash or at the first free place after it
    places: Vec<u32>,
}

impl<T: Clone + Eq + Hash> RowSet<T> {
    pub fn new(limits: &Limits) -> Self {
        Self {
            rows: Rows::new(limits),
            groups: Vec::new(),
            hashes: Vec::new(),
            places: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn get(&self, row: usize) -> &[Option<T>] {
        self.rows.get(row)
    }

    pub fn add_memory(&mut self, bytes: usize) -> Result<(), QueryEvaluationError> {
        self.rows.memory.add(bytes)
    }

    /// Returns the number of the row, and if it is a new one
    pub fn insert(
        &mut self,
        group: usize,
        row: &[Option<T>],
    ) -> Result<(usize, bool), QueryEvaluationError> {
        if self.hashes.len() == self.hashes.capacity() {
            self.grow()?;
        }
        let group = row_number(group)?;
        let row = without_unbound_end(row);
        let hash = hash_values(group, row);
        let mut place = hash as usize & (self.places.len() - 1);
        while let Some(number) = self.places[place].checked_sub(1) {
            let number = number as usize;
            if self.hashes[number] == hash
                && self.groups.get(number).copied().unwrap_or(0) == group
                && self.rows.get(number) == row
            {
                return Ok((number, false));
            }
            place = (place + 1) & (self.places.len() - 1);
        }
        let number = self.rows.len();
        self.places[place] = row_number(number + 1)?;
        self.rows.push(row)?;
        self.hashes.push(hash);
        if group > 0 {
            let capacity = self.groups.capacity();
            self.groups.resize(number, 0);
            self.groups.push(group);
            self.rows.memory.add_growth(&self.groups, capacity)?;
        }
        Ok((number, true))
    }

    fn grow(&mut self) -> Result<(), QueryEvaluationError> {
        // A quarter of the places is always free
        let places = (self.places.len() * 2).max(16);
        let hashes = places / 4 * 3;
        let added = places - self.places.len() + hashes - self.hashes.len();
        self.rows.memory.add(added * size_of::<u32>())?;
        self.hashes.reserve_exact(hashes - self.hashes.len());
        self.places = vec![0; places];
        for (number, hash) in self.hashes.iter().enumerate() {
            if number % ROWS_PER_PIECE == 0 {
                self.rows.memory.ensure_alive()?;
            }
            let mut place = *hash as usize & (places - 1);
            while self.places[place] != 0 {
                place = (place + 1) & (places - 1);
            }
            self.places[place] = row_number(number + 1)?;
        }
        Ok(())
    }
}

fn row_number(number: usize) -> Result<u32, QueryEvaluationError> {
    u32::try_from(number).map_err(|_| QueryEvaluationError::MemoryLimit)
}

#[expect(clippy::cast_possible_truncation)]
fn hash_values<'a, T: Hash + 'a>(
    group: u32,
    values: impl IntoIterator<Item = &'a Option<T>>,
) -> u32 {
    let mut hasher = FxHasher::default();
    group.hash(&mut hasher);
    for value in values {
        value.hash(&mut hasher);
    }
    hasher.finish() as u32
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::CancellationToken;
    use std::collections::{HashMap, HashSet};
    use std::iter::repeat_with;

    fn limits(memory: Option<usize>) -> Limits {
        Limits::new(CancellationToken::new(), memory)
    }

    /// Rows of 0 to 5 cells that get longer, the last one is always bound
    fn random_rows(count: usize) -> Vec<Vec<Option<u32>>> {
        let mut state = 12_345_u32;
        let mut random = |end: usize| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as usize % end
        };
        (0..count)
            .map(|i| {
                let width = random(3 + 3 * i / count);
                let mut row = repeat_with(|| u32::try_from(random(12)).ok().filter(|v| *v > 0))
                    .take(width)
                    .collect::<Vec<_>>();
                if let Some(last) = row.last_mut() {
                    *last = Some(1);
                }
                row
            })
            .collect()
    }

    fn tuple(row: &[Option<u32>]) -> InternalTuple<u32> {
        let mut tuple = InternalTuple::with_capacity(row.len());
        for (i, value) in row.iter().enumerate() {
            if let Some(value) = value {
                tuple.set(i, *value);
            }
        }
        tuple
    }

    #[test]
    fn rows_stay_as_they_are() -> Result<(), QueryEvaluationError> {
        for count in [0, 1, 100, 1024, 1025, 5000] {
            let expected = random_rows(count);
            let mut rows = Rows::new(&limits(None));
            for row in &expected {
                rows.push(row)?;
            }
            assert_eq!(rows.len(), count);
            for (i, row) in expected.iter().enumerate() {
                assert_eq!(rows.get(i), row, "{i} of {count}");
            }
        }
        Ok(())
    }

    #[test]
    fn all_the_rows_with_the_same_keys_are_candidates() -> Result<(), QueryEvaluationError> {
        for (count, keys) in [
            (0, vec![0]),
            (1, vec![1]),
            (3000, vec![0]),
            (3000, vec![2, 0]),
            (3000, Vec::new()),
        ] {
            let rows = random_rows(count);
            let mut table = JoinTable::new(&keys, &limits(None));
            table.fill(rows.iter().map(|row| Ok(tuple(row))))?;
            for row in random_rows(50) {
                let with_same_keys = |other: &&[Option<u32>]| {
                    keys.iter().all(|key| {
                        row.get(*key).unwrap_or(&None) == other.get(*key).unwrap_or(&None)
                    })
                };
                let mut candidates = table.candidates(&tuple(&row))?;
                let mut actual = Vec::new();
                while let Some(candidate) = table.next(&mut candidates) {
                    actual.push(candidate);
                }
                assert!(actual.len() <= count);
                actual.reverse();
                actual.retain(with_same_keys);
                let mut expected = rows.iter().map(Vec::as_slice).collect::<Vec<_>>();
                expected.retain(with_same_keys);
                assert_eq!(actual, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn different_rows_have_different_numbers() -> Result<(), QueryEvaluationError> {
        let mut set = RowSet::new(&limits(None));
        let mut expected = HashMap::new();
        for mut row in random_rows(20_000) {
            let next = expected.len();
            let number = *expected.entry(row.clone()).or_insert(next);
            if number % 2 == 0 {
                row.push(None);
            }
            assert_eq!(set.insert(0, &row)?, (number, number == next));
            assert_eq!(set.get(number), without_unbound_end(&row));
        }
        assert!(expected.len() > 1000);
        assert_eq!(set.len(), expected.len());
        Ok(())
    }

    #[test]
    fn each_group_has_its_rows() -> Result<(), QueryEvaluationError> {
        let mut set = RowSet::new(&limits(None));
        let mut expected = HashSet::new();
        for (i, row) in random_rows(20_000).into_iter().enumerate() {
            // The first rows are all in the first group
            let group = if i < 100 { 0 } else { i % 5 };
            let (number, is_new) = set.insert(group, &row)?;
            assert_eq!(set.get(number), row);
            assert_eq!(is_new, expected.insert((group, row)));
        }
        assert_eq!(set.len(), expected.len());
        Ok(())
    }

    #[test]
    fn memory_is_limited_and_given_back() {
        let limits = limits(Some(100_000));
        for _ in 0..3 {
            let mut set = RowSet::new(&limits);
            let mut rows = 0;
            let error = loop {
                match set.insert(0, &[Some(rows), Some(1)]) {
                    Ok(_) => rows += 1,
                    Err(error) => break error,
                }
            };
            assert!(matches!(error, QueryEvaluationError::MemoryLimit));
            assert!((1000..100_000 / 16).contains(&rows), "{rows} rows");
        }
    }

    #[test]
    fn a_cancelled_table_is_not_filled() {
        let token = CancellationToken::new();
        token.cancel();
        let mut table = JoinTable::new(&[0], &Limits::new(token, None));
        let filled = table.fill(random_rows(2000).iter().map(|row| Ok(tuple(row))));
        assert!(matches!(filled, Err(QueryEvaluationError::Cancelled)));
    }
}
