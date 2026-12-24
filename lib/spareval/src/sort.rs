//! ORDER BY

use crate::dataset::ExpressionTerm;
use crate::error::QueryEvaluationError;
use crate::eval::{LiteralSortKey, NumericSortKey, cmp_decimal_and_double};
use crate::limits::{Limits, UsedMemory};
use crate::rows::Rows;
#[cfg(feature = "sparql-12")]
use oxrdf::NamedOrBlankNode;
use oxrdf::vocab::{rdf, xsd};
use oxsdatatypes::Decimal;
use std::cmp::Ordering;

/// The keys are written one after the other into pieces of this size
const BYTES_PER_PIECE: usize = 1 << 20;
/// Up to this number of rows are sorted at once, without looking at the cancellation
const SORTED_AT_ONCE: usize = 1024;
const SAMPLES: usize = 64;
/// Number of bytes for the number of the row at the end of each key, so that no two keys are equal
const ROW_NUMBER: usize = 5;

/// Writes a term such that the order of the bytes is the one of `cmp_terms`.
///
/// What is written for a term is never the beginning of what is written for another one.
/// So the keys can be followed by others and all their bytes can be inverted to get the opposite order.
pub fn write_sort_key(term: Option<&ExpressionTerm>, key: &mut Vec<u8>) {
    match term {
        None => key.push(0),
        Some(ExpressionTerm::BlankNode(node)) => write_text(1, node.as_str(), key),
        Some(ExpressionTerm::NamedNode(node)) => write_text(2, node.as_str(), key),
        #[cfg(feature = "sparql-12")]
        Some(ExpressionTerm::Triple(triple)) => {
            key.push(7);
            match &triple.subject {
                NamedOrBlankNode::BlankNode(node) => write_text(1, node.as_str(), key),
                NamedOrBlankNode::NamedNode(node) => write_text(2, node.as_str(), key),
            }
            write_text(2, triple.predicate.as_str(), key);
            write_sort_key(Some(&triple.object), key);
        }
        Some(literal) => match LiteralSortKey::new(literal) {
            LiteralSortKey::Numeric(number) => {
                key.push(3);
                write_number(&number, key);
            }
            LiteralSortKey::Calendar(datatype, timestamp, has_timezone) => {
                write_text(4, datatype.as_str(), key);
                key.extend_from_slice(&ordered_integer(timestamp));
                key.push(has_timezone.into());
            }
            #[cfg(feature = "sep-0002")]
            LiteralSortKey::Duration(days, seconds) => {
                key.push(5);
                key.extend_from_slice(&ordered_integer(days));
                key.extend_from_slice(&ordered_decimal(seconds));
            }
            LiteralSortKey::Lexical(value, datatype, language, direction) => {
                write_text(6, value, key);
                // The most common datatypes only take a byte
                match datatype {
                    xsd::STRING => key.push(3),
                    rdf::LANG_STRING => key.push(1),
                    _ if datatype < rdf::LANG_STRING => write_text(0, datatype.as_str(), key),
                    _ if datatype < xsd::STRING => write_text(2, datatype.as_str(), key),
                    _ => write_text(4, datatype.as_str(), key),
                }
                for tag in [language, direction] {
                    match tag {
                        Some(tag) => write_text(1, tag, key),
                        None => key.push(0),
                    }
                }
            }
        },
    }
}

fn write_text(tag: u8, text: &str, key: &mut Vec<u8>) {
    key.push(tag);
    // There is no byte above 0xF4 in UTF-8
    key.extend(text.bytes().map(|byte| byte + 1));
    key.push(0);
}

/// The greatest double that is not above the number, and then the number itself if it is not this double
fn write_number(number: &NumericSortKey, key: &mut Vec<u8>) {
    match number {
        NumericSortKey::Double(number) => {
            key.extend_from_slice(&ordered_double((*number).into()));
            key.push(0);
        }
        NumericSortKey::Decimal(number) => {
            let (double, is_equal) = greatest_double_until(*number);
            key.extend_from_slice(&ordered_double(double));
            if is_equal {
                key.push(0);
            } else {
                key.push(1);
                key.extend_from_slice(&ordered_decimal(*number));
            }
        }
    }
}

fn greatest_double_until(number: Decimal) -> (f64, bool) {
    // At most a few doubles away
    #[expect(clippy::cast_precision_loss)]
    let mut double = i128::from_be_bytes(number.to_be_bytes()) as f64 / 1e18;
    loop {
        match cmp_decimal_and_double(number, double.into()) {
            Ordering::Less => double = double.next_down(),
            Ordering::Equal => return (double, true),
            Ordering::Greater => {
                let next = double.next_up();
                if cmp_decimal_and_double(number, next.into()).is_lt() {
                    return (double, false);
                }
                double = next;
            }
        }
    }
}

fn ordered_double(value: f64) -> [u8; 8] {
    if value.is_nan() {
        u64::MAX // NaN comes last
    } else if value == 0. {
        1 << 63 // The two zeros are equal
    } else if value < 0. {
        !value.to_bits()
    } else {
        value.to_bits() | (1 << 63)
    }
    .to_be_bytes()
}

fn ordered_integer(value: i128) -> [u8; 16] {
    (value ^ i128::MIN).to_be_bytes()
}

fn ordered_decimal(value: Decimal) -> [u8; 16] {
    ordered_integer(i128::from_be_bytes(value.to_be_bytes()))
}

/// Collects solutions with their sort keys
pub struct Sorter<T> {
    rows: Rows<T>,
    keys: Keys,
    row_count: u64,
    key: Vec<u8>,
    /// If only the first rows are needed, their number
    needed: Option<usize>,
    /// If there are already enough rows, the key that a row has to come before to be needed
    end: Option<Vec<u8>>,
    limits: Limits,
}

impl<T: Clone> Sorter<T> {
    pub fn new(needed: Option<usize>, limits: &Limits) -> Self {
        Self {
            rows: Rows::new(limits),
            keys: Keys::new(limits),
            row_count: 0,
            key: Vec::new(),
            needed: needed.map(|needed| needed.max(1)),
            end: None,
            limits: limits.clone(),
        }
    }

    pub fn push(
        &mut self,
        row: &[Option<T>],
        write_key: impl FnOnce(&mut Vec<u8>),
    ) -> Result<(), QueryEvaluationError> {
        self.key.clear();
        write_key(&mut self.key);
        // Rows with the same key stay in their order
        self.key
            .extend_from_slice(&self.row_count.to_be_bytes()[8 - ROW_NUMBER..]);
        self.row_count += 1;
        if self.end.as_ref().is_some_and(|end| self.key >= *end) {
            return Ok(());
        }
        self.keys.push(&self.key)?;
        self.rows.push(row)?;
        if let Some(needed) = self.needed {
            if self.rows.len() >= needed.saturating_mul(2).max(2 * SORTED_AT_ONCE) {
                self.only_keep(needed)?;
            }
        }
        Ok(())
    }

    fn only_keep(&mut self, needed: usize) -> Result<(), QueryEvaluationError> {
        let mut rows = Rows::new(&self.limits);
        let mut keys = Keys::new(&self.limits);
        let mut sorting = Sorting::new(&self.limits);
        while rows.len() < needed {
            let Some(item) = sorting.next(&self.keys)? else {
                break;
            };
            rows.push(self.rows.get(item.row as usize))?;
            keys.push(self.keys.get(item))?;
            if rows.len() == needed {
                self.end = Some(self.keys.get(item).to_vec());
            }
        }
        self.rows = rows;
        self.keys = keys;
        Ok(())
    }

    pub fn finish(self) -> SortedRows<T> {
        SortedRows {
            sorting: Sorting::new(&self.limits),
            rows: self.rows,
            keys: self.keys,
        }
    }
}

/// It only sorts as much as is needed to know the next row
pub struct SortedRows<T> {
    rows: Rows<T>,
    keys: Keys,
    sorting: Sorting,
}

impl<T: Clone> Iterator for SortedRows<T> {
    type Item = Result<Vec<Option<T>>, QueryEvaluationError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.sorting.next(&self.keys) {
            Ok(item) => Some(Ok(self.rows.get(item?.row as usize).to_vec())),
            Err(error) => {
                self.sorting.stop();
                Some(Err(error))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.rows.len() - self.sorting.next))
    }
}

/// Each key follows its length
struct Keys {
    pieces: Vec<Vec<u8>>,
    len: usize,
    /// The number of bytes that all the keys start with
    common: usize,
    memory: UsedMemory,
}

/// A key in one of the pieces
#[derive(Clone, Copy)]
struct Item {
    /// Some of its bytes, to compare most of the keys without reading them
    bytes: u64,
    piece: u32,
    start: u32,
    end: u32,
    row: u32,
}

impl Keys {
    fn new(limits: &Limits) -> Self {
        Self {
            pieces: Vec::new(),
            len: 0,
            common: 0,
            memory: UsedMemory::new(limits),
        }
    }

    fn push(&mut self, key: &[u8]) -> Result<(), QueryEvaluationError> {
        let len = u32::try_from(key.len())
            .map_err(|_| QueryEvaluationError::MemoryLimit)?
            .to_le_bytes();
        let size = len.len() + key.len();
        if self
            .pieces
            .last()
            .is_none_or(|piece| piece.len() + size > BYTES_PER_PIECE)
        {
            // Most of the sorts are small, so the first piece starts small
            let capacity = if self.pieces.is_empty() {
                size
            } else {
                size.max(BYTES_PER_PIECE)
            };
            self.memory.ensure_alive()?;
            self.memory.add(capacity)?;
            self.pieces.push(Vec::with_capacity(capacity));
        }
        self.common = if self.len == 0 {
            key.len()
        } else {
            let first = &self.pieces[0][len.len()..];
            common_start(&first[..self.common.min(first.len())], key)
        };
        let piece = self.pieces.last_mut().unwrap();
        let capacity = piece.capacity();
        piece.extend_from_slice(&len);
        piece.extend_from_slice(key);
        self.len += 1;
        self.memory.add_growth(piece, capacity)
    }

    fn get(&self, item: &Item) -> &[u8] {
        &self.pieces[item.piece as usize][item.start as usize..item.end as usize]
    }
}

/// The eight bytes from this place, with zeros after the end of the key
fn eight_bytes(key: &[u8], place: usize) -> u64 {
    let key = key.get(place..).unwrap_or_default();
    u64::from_be_bytes(if let Some(bytes) = key.first_chunk() {
        *bytes
    } else {
        let mut bytes = [0; 8];
        bytes[..key.len()].copy_from_slice(key);
        bytes
    })
}

fn common_start(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(a, b)| a == b).count()
}

/// A quicksort by eight bytes of the keys at a time
struct Sorting {
    is_started: bool,
    items: Vec<Item>,
    /// All the items before this one have been returned
    next: usize,
    /// The items before this one are sorted
    sorted: usize,
    /// What follows the sorted items, the last range first.
    /// All the keys of a range come before all the keys of the ranges after it.
    ranges: Vec<Range>,
    random: u64,
    memory: UsedMemory,
}

struct Range {
    end: usize,
    /// The number of bytes that all the keys of the range start with
    common: usize,
    /// If `Item::bytes` are the next bytes. If not, they are the last ones of the common bytes.
    has_next_bytes: bool,
}

impl Sorting {
    fn new(limits: &Limits) -> Self {
        Self {
            is_started: false,
            items: Vec::new(),
            next: 0,
            sorted: 0,
            ranges: Vec::new(),
            random: 1,
            memory: UsedMemory::new(limits),
        }
    }

    fn start(&mut self, keys: &Keys) -> Result<(), QueryEvaluationError> {
        self.is_started = true;
        self.memory.add(keys.len * size_of::<Item>())?;
        self.items.reserve_exact(keys.len);
        for (number, piece) in (0..).zip(&keys.pieces) {
            let mut start = 0;
            while let Some((len, _)) = piece[start..].split_first_chunk() {
                if self.items.len().is_multiple_of(SORTED_AT_ONCE) {
                    self.memory.ensure_alive()?;
                }
                start += len.len();
                let end = start + u32::from_le_bytes(*len) as usize;
                let to_u32 = |v| u32::try_from(v).map_err(|_| QueryEvaluationError::MemoryLimit);
                self.items.push(Item {
                    bytes: eight_bytes(&piece[start..end], keys.common),
                    piece: number,
                    start: to_u32(start)?,
                    end: to_u32(end)?,
                    row: to_u32(self.items.len())?,
                });
                start = end;
            }
        }
        self.ranges.push(Range {
            end: self.items.len(),
            common: keys.common,
            has_next_bytes: true,
        });
        Ok(())
    }

    fn next(&mut self, keys: &Keys) -> Result<Option<&Item>, QueryEvaluationError> {
        if !self.is_started {
            self.start(keys)?;
        }
        while self.next == self.sorted {
            let Some(range) = self.ranges.pop() else {
                return Ok(None);
            };
            self.sort_start(range, keys)?;
        }
        self.next += 1;
        Ok(Some(&self.items[self.next - 1]))
    }

    fn stop(&mut self) {
        self.ranges.clear();
        self.next = self.sorted;
    }

    /// Sorts the range or splits it
    fn sort_start(&mut self, mut range: Range, keys: &Keys) -> Result<(), QueryEvaluationError> {
        self.memory.ensure_alive()?;
        let start = self.sorted;
        let end = range.end;
        if !range.has_next_bytes {
            self.read_next_bytes(start, &mut range, keys)?;
        }
        let items = &mut self.items[start..end];
        if items.len() <= SORTED_AT_ONCE {
            let place = range.common + 8;
            items.sort_unstable_by(|a, b| {
                a.bytes.cmp(&b.bytes).then_with(|| {
                    let rest = |item| keys.get(item).get(place..).unwrap_or_default();
                    rest(a).cmp(rest(b))
                })
            });
            self.sorted = end;
            return Ok(());
        }
        let mut samples = [0; SAMPLES];
        for sample in &mut samples {
            // xorshift
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            #[expect(clippy::cast_possible_truncation)]
            let random = self.random as usize;
            *sample = items[random % items.len()].bytes;
        }
        samples.sort_unstable();
        let middle = samples[SAMPLES / 2];
        let before = partition(items, |item| item.bytes < middle, &self.memory)?;
        let is_frequent = samples[SAMPLES / 2 - 1] == middle || samples[SAMPLES / 2 + 1] == middle;
        let common = range.common;
        self.ranges.push(range);
        if before == 0 || is_frequent {
            let items = &mut items[before..];
            let equal = partition(items, |item| item.bytes == middle, &self.memory)?;
            self.ranges.push(Range {
                end: start + before + equal,
                common: common + 8,
                has_next_bytes: false,
            });
        }
        self.ranges.push(Range {
            end: start + before,
            common,
            has_next_bytes: true,
        });
        Ok(())
    }

    fn read_next_bytes(
        &mut self,
        start: usize,
        range: &mut Range,
        keys: &Keys,
    ) -> Result<(), QueryEvaluationError> {
        let items = &mut self.items[start..range.end];
        let rest = |item| keys.get(item).get(range.common..).unwrap_or_default();
        let mut common = rest(&items[0]);
        for items in items.chunks(SORTED_AT_ONCE) {
            self.memory.ensure_alive()?;
            for item in items {
                common = &common[..common_start(common, rest(item))];
            }
            if common.is_empty() {
                break;
            }
        }
        range.common += common.len();
        for items in items.chunks_mut(SORTED_AT_ONCE) {
            self.memory.ensure_alive()?;
            for item in items {
                item.bytes = eight_bytes(keys.get(item), range.common);
            }
        }
        range.has_next_bytes = true;
        Ok(())
    }
}

/// Moves some items before the others and returns their number
fn partition(
    items: &mut [Item],
    is_before: impl Fn(&Item) -> bool,
    memory: &UsedMemory,
) -> Result<usize, QueryEvaluationError> {
    let mut before = 0;
    for i in 0..items.len() {
        if i % SORTED_AT_ONCE == 0 {
            memory.ensure_alive()?;
        }
        // There is no branch here because it would often be mispredicted
        items.swap(i, before);
        before += usize::from(is_before(&items[before]));
    }
    Ok(before)
}

#[cfg(test)]
#[expect(clippy::panic_in_result_fn)]
mod tests {
    use super::*;
    use crate::CancellationToken;
    use crate::eval::cmp_terms;
    use oxrdf::{BlankNode, Literal, NamedNode, Term};
    use std::iter::repeat_with;

    struct Random(u64);

    impl Random {
        fn below(&mut self, end: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 8) % end
        }

        #[cfg(feature = "sparql-12")]
        fn choose<'a, T>(&mut self, values: &'a [T]) -> &'a T {
            &values[usize::try_from(self.below(values.len() as u64)).unwrap()]
        }
    }

    fn terms() -> Vec<Option<Term>> {
        let xsd = |values: &[&str], datatypes: &[&str]| {
            let mut literals = Vec::new();
            for datatype in datatypes {
                let datatype = format!("http://www.w3.org/2001/XMLSchema#{datatype}");
                for value in values {
                    literals.push(Term::from(Literal::new_typed_literal(
                        *value,
                        NamedNode::new_unchecked(&datatype),
                    )));
                }
            }
            literals
        };
        let mut terms = xsd(
            &[
                "0",
                "-0",
                "1",
                "-1",
                "3",
                "10",
                "9007199254740992",
                "-9007199254740993",
            ],
            &["integer", "decimal", "double", "float", "string", "boolean"],
        );
        terms.extend(xsd(
            &[
                "9007199254740993",
                "9223372036854775807",
                "-9223372036854775808",
            ],
            &["integer", "double"],
        ));
        terms.extend(xsd(
            &[
                "0.1",
                "0.100000000000000005",
                "0.100000000000000006",
                "-0.1",
                "0.000000000000000001",
                "-0.000000000000000001",
                "170141183460469231731.687303715884105727",
                "-170141183460469231731.687303715884105728",
            ],
            &["decimal", "double", "float"],
        ));
        terms.extend(xsd(
            &[
                "INF", "-INF", "NaN", "1e-18", "1e300", "-1e300", "5e-324", "1e-20", "0.1e0",
            ],
            &["double", "float"],
        ));
        let times = ["", "Z", "+01:00", "-14:00"];
        for zone in times {
            let with_zone = |value: &str| format!("{value}{zone}");
            for (value, datatype) in [
                ("2026-12-23T01:02:03", "dateTime"),
                ("2026-12-23T01:02:03.5", "dateTime"),
                ("-0004-12-23T01:02:03", "dateTime"),
                ("2026-12-23", "date"),
                ("1000-01-01", "date"),
                ("12:00:00", "time"),
                ("2026", "gYear"),
                ("2026-12", "gYearMonth"),
                ("--12", "gMonth"),
                ("--12-23", "gMonthDay"),
                ("---23", "gDay"),
            ] {
                terms.extend(xsd(&[&with_zone(value)], &[datatype]));
            }
        }
        terms.extend(xsd(
            &[
                "P1Y", "P12M", "P365D", "P1M", "P30D", "PT1S", "-PT0.1S", "P0D", "-P1M", "P1DT1H",
            ],
            &["duration", "yearMonthDuration", "dayTimeDuration"],
        ));
        let texts = [
            "",
            "a",
            "a\0",
            "a\u{1}",
            "ab",
            "b",
            "\u{e9}",
            "\u{10FFFF}",
            "http://a",
            "1",
        ];
        for text in texts {
            terms.push(Literal::new_simple_literal(text).into());
            terms.push(BlankNode::new_unchecked(text).into());
            terms.push(NamedNode::new_unchecked(text).into());
            for language in ["de", "en", "en-us"] {
                terms.push(Literal::new_language_tagged_literal_unchecked(text, language).into());
                #[cfg(feature = "sparql-12")]
                for direction in [oxrdf::BaseDirection::Ltr, oxrdf::BaseDirection::Rtl] {
                    terms.push(
                        Literal::new_directional_language_tagged_literal_unchecked(
                            text, language, direction,
                        )
                        .into(),
                    );
                }
            }
            for datatype in [
                "http://example.com/",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangStrinh",
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#langStrin",
                "http://www.w3.org/2001/XMLSchema#integer",
                "http://www.w3.org/2001/XMLSchema#strinh",
                "z",
            ] {
                let datatype = NamedNode::new_unchecked(datatype);
                terms.push(Literal::new_typed_literal(text, datatype).into());
            }
        }
        #[cfg(feature = "sparql-12")]
        {
            let mut random = Random(7);
            for _ in 0..100 {
                let mut term = || random.choose(&terms);
                let subject = match term() {
                    Term::NamedNode(node) => NamedOrBlankNode::from(node.clone()),
                    Term::BlankNode(node) => node.clone().into(),
                    _ => NamedNode::new_unchecked("a").into(),
                };
                let predicate = match term() {
                    Term::NamedNode(node) => node.clone(),
                    _ => NamedNode::new_unchecked("a"),
                };
                let object = term().clone();
                terms.push(oxrdf::Triple::new(subject, predicate, object).into());
            }
        }
        // Decimals around some doubles
        let mut random = Random(1);
        for _ in 0..100 {
            #[expect(clippy::cast_precision_loss)]
            let double = random.below(1 << 60) as f64 / (1_u64 << random.below(60)) as f64;
            terms.push(Literal::from(double).into());
            let decimal = format!("{double:.18}");
            let decimal = decimal.parse::<Decimal>().unwrap_or_default();
            let little = "0.000000000000000001".parse::<Decimal>().unwrap();
            for decimal in [
                Some(decimal),
                decimal.checked_add(little),
                decimal.checked_sub(little),
                decimal.checked_neg(),
            ] {
                terms.push(Literal::from(decimal.unwrap()).into());
            }
        }
        terms.into_iter().map(Some).chain([None]).collect()
    }

    #[test]
    fn keys_are_ordered_like_the_terms() {
        let terms = terms();
        let values = terms
            .iter()
            .map(|term| {
                let value = term.clone().map(ExpressionTerm::from);
                let mut key = Vec::new();
                write_sort_key(value.as_ref(), &mut key);
                let inverted = key.iter().map(|byte| !byte).collect::<Vec<_>>();
                (value, key, inverted)
            })
            .collect::<Vec<_>>();
        for (a, (a_value, a_key, a_inverted)) in terms.iter().zip(&values) {
            for (b, (b_value, b_key, b_inverted)) in terms.iter().zip(&values) {
                let expected = cmp_terms(a_value.as_ref(), b_value.as_ref());
                assert_eq!(a_key.cmp(b_key), expected, "{a:?} and {b:?}");
                assert_eq!(
                    a_inverted.cmp(b_inverted),
                    expected.reverse(),
                    "{a:?} and {b:?}"
                );
                assert!(
                    expected.is_eq() || !a_key.starts_with(b_key),
                    "{a:?} starts with {b:?}"
                );
            }
        }
    }

    fn sort(
        keys: &[Vec<u8>],
        needed: Option<usize>,
        token: &CancellationToken,
    ) -> Result<SortedRows<usize>, QueryEvaluationError> {
        let mut sorter = Sorter::new(needed, &Limits::new(token.clone(), None));
        for (i, key) in keys.iter().enumerate() {
            sorter.push(&[Some(i)], |buffer| buffer.extend_from_slice(key))?;
        }
        Ok(sorter.finish())
    }

    fn text_key(text: &str) -> Vec<u8> {
        let mut key = Vec::new();
        write_text(6, text, &mut key);
        key
    }

    #[test]
    fn rows_are_sorted() -> Result<(), QueryEvaluationError> {
        let mut random = Random(3);
        let mut numbers = |count, end| {
            repeat_with(|| random.below(end))
                .take(count)
                .collect::<Vec<_>>()
        };
        let long = "long ".repeat(BYTES_PER_PIECE / 4);
        let texts = |numbers: Vec<u64>, start: &str| {
            numbers
                .into_iter()
                .map(|number| text_key(&format!("{start}{number}")))
                .collect::<Vec<_>>()
        };
        for keys in [
            Vec::new(),
            texts(vec![1], ""),
            texts(vec![2, 1], ""),
            texts(numbers(20_000, 1), ""),
            texts(numbers(20_000, 7), "http://example.com/something/long/"),
            texts(numbers(20_000, 5000), "http://example.com/"),
            texts(numbers(20_000, u64::MAX), ""),
            texts((0..20_000).collect(), ""),
            texts((0..20_000).rev().collect(), ""),
            texts(numbers(5, 3), &long),
            (0..5000)
                .map(|i| [text_key("a"), text_key(&"b".repeat(i * 7919 % 300))].concat())
                .collect(),
        ] {
            let mut expected = (0..keys.len()).collect::<Vec<_>>();
            expected.sort_by(|a, b| keys[*a].cmp(&keys[*b]));
            for needed in [
                None,
                Some(0),
                Some(1),
                Some(100),
                Some(1024),
                Some(3000),
                Some(19_999),
                Some(usize::MAX),
            ] {
                let rows = sort(&keys, needed, &CancellationToken::new())?
                    .map(|row| Ok(row?[0].unwrap()))
                    .collect::<Result<Vec<_>, QueryEvaluationError>>()?;
                let needed = needed.unwrap_or(usize::MAX).min(keys.len());
                assert_eq!(rows[..needed], expected[..needed]);
                assert!(rows.len() <= needed.saturating_mul(2).max(keys.len().min(2048)));
            }
        }
        Ok(())
    }

    #[test]
    fn a_sort_can_be_cancelled() -> Result<(), QueryEvaluationError> {
        let token = CancellationToken::new();
        let keys = (0..20_000)
            .map(|i| text_key(&(i * 7919 % 20_000).to_string()))
            .collect::<Vec<_>>();
        let mut rows = sort(&keys, None, &token)?;
        assert_eq!(rows.next().unwrap()?, [Some(0)]);
        token.cancel();
        let rest = rows.collect::<Vec<_>>();
        assert!(rest.len() <= SORTED_AT_ONCE);
        assert!(matches!(
            rest.last(),
            Some(Err(QueryEvaluationError::Cancelled))
        ));
        assert!(matches!(
            sort(&keys, None, &token).err(),
            Some(QueryEvaluationError::Cancelled)
        ));
        Ok(())
    }
}
