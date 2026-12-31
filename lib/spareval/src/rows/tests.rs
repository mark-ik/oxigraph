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
        table.fill(rows.iter().map(|row| Ok(tuple(row))), None)?;
        for row in random_rows(50) {
            let with_same_keys = |other: &&[Option<u32>]| {
                keys.iter()
                    .all(|key| row.get(*key).unwrap_or(&None) == other.get(*key).unwrap_or(&None))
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
fn tables_are_split_and_made_larger() -> Result<(), QueryEvaluationError> {
    let mut set = RowSet::new(&limits(None));
    let row = |i| [Some(i), None, Some(i / 3)];
    let count = 10_000_usize;
    for i in 0..count {
        assert_eq!(set.insert(0, &row(i))?, (i, true));
        let rows = set.tables.iter().map(|table| table.len);
        assert_eq!(rows.sum::<usize>(), i + 1);
    }
    assert_eq!(set.tables.len(), 1 << MAX_COMMON_BITS);
    assert_eq!(set.table_numbers.len(), 1 << MAX_COMMON_BITS);
    let places = |table: &HashTable| table.places.len();
    assert!(set.tables.iter().all(|table| table.len <= places(table)));
    assert!(set.tables.iter().map(places).max() <= Some(8 * PLACES_PER_TABLE));
    for i in 0..count {
        assert_eq!(set.insert(0, &row(i))?, (i, false));
    }
    Ok(())
}

#[test]
fn rows_with_the_same_hash_are_found() -> Result<(), QueryEvaluationError> {
    #[derive(Clone, PartialEq, Eq)]
    struct SameHash(usize);

    impl Hash for SameHash {
        fn hash<H: Hasher>(&self, _: &mut H) {}
    }

    let mut set = RowSet::new(&limits(None));
    for is_new in [true, false] {
        for i in 0..1000 {
            assert_eq!(set.insert(0, &[Some(SameHash(i))])?, (i, is_new));
        }
    }
    assert!(set.tables.len() <= 1 << MAX_COMMON_BITS);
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
    let filled = table.fill(random_rows(2000).iter().map(|row| Ok(tuple(row))), None);
    assert!(matches!(filled, Err(QueryEvaluationError::Cancelled)));
}
