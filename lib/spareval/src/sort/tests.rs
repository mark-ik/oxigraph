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
                literals.push(Term::from(Literal::new_typed_unchecked(
                    (*value).to_owned(),
                    NamedNode::new_unchecked(datatype.clone()),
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
        terms.push(Literal::from(text).into());
        terms.push(BlankNode::new_unchecked(text).into());
        terms.push(NamedNode::new_unchecked(text).into());
        for language in ["de", "en", "en-us"] {
            terms.push(Literal::new_language_tagged_unchecked(text, language).into());
            #[cfg(feature = "sparql-12")]
            for direction in [oxrdf::BaseDirection::Ltr, oxrdf::BaseDirection::Rtl] {
                terms.push(
                    Literal::new_directional_language_tagged_unchecked(text, language, direction)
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
            terms.push(Literal::new_typed_unchecked(text, datatype).into());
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
        sorter.push(&[Some(i)], BlankNodeScope::default(), |buffer| {
            buffer.extend_from_slice(key);
            Ok(())
        })?;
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
                .map(|row| Ok(row?.0[0].unwrap()))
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
    assert_eq!(rows.next().unwrap()?.0, [Some(0)]);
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
