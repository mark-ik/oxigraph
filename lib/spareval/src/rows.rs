//! The solutions that joins, DISTINCT, ORDER BY and GROUP BY have to keep in memory

use crate::error::QueryEvaluationError;
use crate::eval::InternalTuple;
use crate::limits::{Limits, UsedMemory};
use crate::values::{ValueEvaluator, ValueHash};
use rustc_hash::FxHasher;
use std::hash::{Hash, Hasher};
use std::mem::{replace, take};

const ROWS_PER_PIECE: usize = 1024;
/// A hash table of this size is not made larger but split, because that never takes long
const PLACES_PER_TABLE: usize = if cfg!(test) { 64 } else { 1 << 16 };
/// Enough for as many rows as can be numbered. After that the tables are made larger.
const MAX_COMMON_BITS: u32 = if cfg!(test) { 6 } else { 16 };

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
    /// The group or the hash of each row, 0 if there are not enough elements
    numbers: Vec<u32>,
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
                numbers: Vec::new(),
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

    fn push_with_number(
        &mut self,
        number: u32,
        row: &[Option<T>],
    ) -> Result<(), QueryEvaluationError> {
        self.push(row)?;
        if number > 0 {
            let numbers = &mut self.pieces.last_mut().unwrap().numbers;
            let capacity = numbers.capacity();
            numbers.resize((self.len - 1) % ROWS_PER_PIECE, 0);
            numbers.push(number);
            self.memory.add_growth(numbers, capacity)?;
        }
        Ok(())
    }

    pub fn get(&self, row: usize) -> &[Option<T>] {
        let piece = &self.pieces[row / ROWS_PER_PIECE];
        let start = row % ROWS_PER_PIECE * piece.width;
        without_unbound_end(&piece.cells[start..start + piece.width])
    }

    fn number(&self, row: usize) -> u32 {
        let numbers = &self.pieces[row / ROWS_PER_PIECE].numbers;
        numbers.get(row % ROWS_PER_PIECE).copied().unwrap_or(0)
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
/// and by the value of an expression that has to be equal to one on the other side
pub struct JoinTable<T> {
    rows: Rows<T>,
    keys: Vec<usize>,
    /// If the numbers of the rows are their hashes, with the value of the expression
    has_values: bool,
    /// The rows that are also found by a second hash, with it (c.f. [`ValueHash::as_float`])
    second_hashes: Vec<(u32, u32)>,
    /// The last entry for each hash, plus one. The rows are the first entries, the ones of `second_hashes` follow.
    last: Vec<u32>,
    /// The entry with the same hash before each entry, plus one
    previous: Vec<u32>,
}

/// The rows of a [`JoinTable`] that are still to be compared with a solution
#[derive(Clone, Copy, Default)]
pub struct JoinCandidates {
    /// The next entry, plus one
    next: u32,
    /// The first entry for another hash, plus one
    others: u32,
    with_second_hashes: bool,
}

impl<T: Clone + Hash> JoinTable<T> {
    /// Without `keys` all the rows are candidates
    pub fn new(keys: &[usize], limits: &Limits) -> Self {
        Self {
            rows: Rows::new(limits),
            keys: keys.into(),
            has_values: false,
            second_hashes: Vec::new(),
            last: Vec::new(),
            previous: Vec::new(),
        }
    }

    pub fn fill(
        &mut self,
        solutions: impl IntoIterator<Item = Result<InternalTuple<T>, QueryEvaluationError>>,
        value: Option<&ValueEvaluator<'_, T>>,
    ) -> Result<(), QueryEvaluationError> {
        for solution in solutions {
            self.check()?;
            let solution = solution?;
            if let Some(value) = value {
                if let Some(value) = value(&solution)? {
                    self.push_with_value(solution.values(), value)?;
                }
            } else {
                self.rows.push(solution.values())?;
            }
        }
        self.index()
    }

    pub fn check(&self) -> Result<(), QueryEvaluationError> {
        self.rows.memory.ensure_alive()
    }

    pub fn push_with_value(
        &mut self,
        row: &[Option<T>],
        value: ValueHash,
    ) -> Result<(), QueryEvaluationError> {
        self.has_values = true;
        if let Some(second) = value.as_float {
            let second = (row_number(self.rows.len())?, self.hash(second, row));
            let capacity = self.second_hashes.capacity();
            self.second_hashes.push(second);
            self.rows.memory.add_growth(&self.second_hashes, capacity)?;
        }
        self.rows.push_with_number(self.hash(value.hash, row), row)
    }

    /// To be called once, when all the rows are there
    pub fn index(&mut self) -> Result<(), QueryEvaluationError> {
        if self.keys.is_empty() && !self.has_values || self.is_empty() {
            return Ok(());
        }
        let rows = self.rows.len();
        let entries = rows
            .checked_add(self.second_hashes.len())
            .ok_or(QueryEvaluationError::MemoryLimit)?;
        let places = entries
            .checked_add(entries / 2)
            .and_then(usize::checked_next_power_of_two)
            .ok_or(QueryEvaluationError::MemoryLimit)?;
        self.last = self.rows.memory.zeros(places)?;
        self.previous = self.rows.memory.zeros(entries)?;
        for entry in 0..entries {
            if entry % ROWS_PER_PIECE == 0 {
                self.rows.memory.ensure_alive()?;
            }
            let place = if entry < rows {
                self.place(if self.has_values {
                    self.rows.number(entry)
                } else {
                    self.hash(0, self.rows.get(entry))
                })
            } else {
                let (row, hash) = self.second_hashes[entry - rows];
                let place = self.place(hash);
                if place == self.place(self.rows.number(row as usize)) {
                    continue; // The row is already there, and it must be found only once
                }
                place
            };
            self.previous[entry] = replace(&mut self.last[place], row_number(entry + 1)?);
        }
        Ok(())
    }

    fn hash(&self, value: u32, row: &[Option<T>]) -> u32 {
        let keys = self.keys.iter().map(|key| row.get(*key).unwrap_or(&None));
        hash_values(value, keys)
    }

    /// Where the entries for a hash are in `last`
    fn place(&self, hash: u32) -> usize {
        hash as usize & (self.last.len() - 1)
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
        Ok(JoinCandidates {
            next: if self.last.is_empty() {
                row_number(self.rows.len())?
            } else {
                self.last[self.place(self.hash(0, solution.values()))]
            },
            ..JoinCandidates::default()
        })
    }

    /// The rows that might be compatible with the solution and have an equal value
    pub fn candidates_with_value(
        &self,
        solution: &InternalTuple<T>,
        value: ValueHash,
    ) -> JoinCandidates {
        if self.is_empty() {
            return JoinCandidates::default();
        }
        let place = |hash| self.place(self.hash(hash, solution.values()));
        let first = place(value.hash);
        JoinCandidates {
            next: self.last[first],
            // The floats that are equal to a number that is not a float
            others: (value.as_float.map(place))
                .filter(|other| *other != first)
                .map_or(0, |other| self.last[other]),
            with_second_hashes: value.is_float,
        }
    }

    pub fn get(&self, row: usize) -> &[Option<T>] {
        self.rows.get(row)
    }

    pub fn next(&self, candidates: &mut JoinCandidates) -> Option<&[Option<T>]> {
        self.next_index(candidates).map(|row| self.get(row))
    }

    pub fn next_index(&self, candidates: &mut JoinCandidates) -> Option<usize> {
        if self.has_values {
            return self.next_with_value(candidates);
        }
        let row = candidates.next.checked_sub(1)?;
        // Without keys every row is one
        candidates.next = self.previous.get(row as usize).copied().unwrap_or(row);
        Some(row as usize)
    }

    fn next_with_value(&self, candidates: &mut JoinCandidates) -> Option<usize> {
        loop {
            if candidates.next == 0 {
                candidates.next = take(&mut candidates.others);
            }
            let entry = candidates.next.checked_sub(1)? as usize;
            candidates.next = self.previous[entry];
            if entry < self.rows.len() {
                return Some(entry);
            }
            if candidates.with_second_hashes {
                let (row, _) = self.second_hashes[entry - self.rows.len()];
                return Some(row as usize);
            }
        }
    }
}

/// Different rows, or rows that are different in each group
pub struct RowSet<T> {
    rows: Rows<T>,
    tables: Vec<HashTable>,
    /// Which of the tables has the rows with a hash, for each value of `first_bits(hash, …)`
    table_numbers: Vec<u32>,
}

/// The rows whose hashes have some bits in common
struct HashTable {
    /// Each row is at the place given by its hash or at the first free place after it
    places: Vec<Place>,
    len: usize,
    common_bits: u32,
}

#[derive(Clone, Copy, Default)]
struct Place {
    hash: u32,
    /// The number of the row plus one, 0 if the place is free
    row: u32,
}

impl HashTable {
    fn new(places: usize, common_bits: u32) -> Self {
        Self {
            places: vec![Place::default(); places],
            len: 0,
            common_bits,
        }
    }

    /// Returns the number of the row, or the place for it if there is none
    fn find(&self, hash: u32, is_equal: impl Fn(usize) -> bool) -> Result<usize, usize> {
        let mut place = hash as usize & (self.places.len() - 1);
        while let Some(row) = self.places[place].row.checked_sub(1) {
            let row = row as usize;
            if self.places[place].hash == hash && is_equal(row) {
                return Ok(row);
            }
            place = (place + 1) & (self.places.len() - 1);
        }
        Err(place)
    }

    fn insert(&mut self, new: Place) {
        if let Err(place) = self.find(new.hash, |_| false) {
            self.places[place] = new;
            self.len += 1;
        }
    }
}

impl<T: Clone + Eq + Hash> RowSet<T> {
    pub fn new(limits: &Limits) -> Self {
        Self {
            rows: Rows::new(limits),
            tables: vec![HashTable::new(0, 0)],
            table_numbers: vec![0],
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
        let group = row_number(group)?;
        let row = without_unbound_end(row);
        let hash = hash_values(group, row);
        let table = loop {
            let table = self.table_numbers[first_bits(hash, self.table_numbers.len().ilog2())];
            let HashTable { places, len, .. } = &self.tables[table as usize];
            // A quarter of the places is always free
            if *len < places.len() / 4 * 3 {
                break table as usize;
            }
            self.grow(table as usize, hash)?;
        };
        let rows = &self.rows;
        let is_equal = |number| rows.number(number) == group && rows.get(number) == row;
        match self.tables[table].find(hash, is_equal) {
            Ok(number) => Ok((number, false)),
            Err(place) => {
                let number = self.rows.len();
                self.tables[table].places[place] = Place {
                    hash,
                    row: row_number(number + 1)?,
                };
                self.tables[table].len += 1;
                self.rows.push_with_number(group, row)?;
                Ok((number, true))
            }
        }
    }

    /// `hash` is one of those that belong to the table
    fn grow(&mut self, number: usize, hash: u32) -> Result<(), QueryEvaluationError> {
        self.rows.memory.ensure_alive()?;
        let table = &self.tables[number];
        let places = table.places.len();
        let common_bits = table.common_bits;
        let rows = table.places.iter().filter(|place| place.row > 0);
        if places < PLACES_PER_TABLE || common_bits == MAX_COMMON_BITS {
            let mut larger = HashTable::new((places * 2).max(16), common_bits);
            let added = larger.places.len() - places;
            self.rows.memory.add(added * size_of::<Place>())?;
            rows.for_each(|row| larger.insert(*row));
            self.tables[number] = larger;
            return Ok(());
        }
        self.rows.memory.add(places * size_of::<Place>())?;
        let common_bits = common_bits + 1;
        let mut halves = [(); 2].map(|()| HashTable::new(places, common_bits));
        for row in rows {
            halves[first_bits(row.hash, common_bits) % 2].insert(*row);
        }
        if self.table_numbers.len() < 1 << common_bits {
            self.table_numbers = (self.table_numbers.iter())
                .flat_map(|number| [*number; 2])
                .collect();
        }
        let second = first_bits(hash, common_bits) | 1;
        let numbers_per_table = self.table_numbers.len() >> common_bits;
        self.table_numbers[second * numbers_per_table..][..numbers_per_table]
            .fill(row_number(self.tables.len())?);
        let [first, second] = halves;
        self.tables[number] = first;
        self.tables.push(second);
        Ok(())
    }
}

/// These bits do not depend on the last ones, that give the place in a table
fn first_bits(hash: u32, bits: u32) -> usize {
    (u64::from(hash.wrapping_mul(0x9E37_79B9)) << bits >> 32) as usize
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
mod tests;
