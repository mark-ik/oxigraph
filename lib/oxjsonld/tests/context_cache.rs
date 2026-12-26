#![cfg(test)]

use oxjsonld::{JsonLdContextCache, JsonLdParser, JsonLdProcessingMode, JsonLdRemoteDocument};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn context(url: &str) -> Option<String> {
    if let Some(length) = url.strip_prefix("http://c/chain/") {
        let length = length.parse::<usize>().ok()?;
        return Some(match length.checked_sub(1) {
            Some(rest) => format!(r#"{{"@context": [null, "{rest}"]}}"#),
            None => r#"{"@context": "../names"}"#.into(),
        });
    }
    let context = match url.strip_prefix("http://c/")? {
        "names" => r#"{"@vocab": "http://v/", "name": "http://v/n", "@language": "en"}"#,
        "types" => r#"{"T": {"@id": "http://v/T", "@context": "names"}, "name": "http://w/n"}"#,
        "relative" => r##"{"@vocab": "#", "name": "#n"}"##,
        "relative_scoped" => {
            r##"{"name": {"@id": "http://v/n", "@context": {"@vocab": "#", "q": {"@id": "http://v/q", "@type": "t"}}}}"##
        }
        "local" => r#"{"@propagate": false, "name": "http://v/local"}"#,
        "protected" => r#"{"@protected": true, "name": "http://v/protected"}"#,
        "wrong" => r#"{"name": "http://v/n", "p": 1}"#,
        "wrong_iri" => r#"{"name": {"@id": "http://v/n", "@type": "http://v/a b"}}"#,
        "nested" => r#"{"name": {"@id": "http://v/n", "@context": {"q": {"@id": "http://v/q"}}}}"#,
        "cycle" => r#"["names", "cycle"]"#,
        "missing" => r#"["none", {"name": "http://v/n"}]"#,
        _ => return None,
    };
    Some(format!(r#"{{"@context": {context}}}"#))
}

fn read(parser: JsonLdParser, document: &str, loads: &Arc<AtomicUsize>) -> Vec<String> {
    let loads = Arc::clone(loads);
    parser
        .for_slice(document)
        .with_load_document_callback(move |url, _| {
            let document = context(url).ok_or("not there")?.into_bytes();
            loads.fetch_add(1, Ordering::Relaxed);
            Ok(JsonLdRemoteDocument {
                document,
                document_url: url.into(),
            })
        })
        .map(|quad| match quad {
            Ok(quad) => quad.to_string(),
            Err(error) => format!("Error: {error}"),
        })
        .collect()
}

fn document(context: &str) -> String {
    format!(
        r#"{{"@context": {context}, "@id": "s", "@type": "T", "name": "a", "other": 1,
            "http://v/c": {{"@id": "o", "name": "b", "other": 2}}}}"#
    )
}

/// Reads each of the documents with a cache in which the ones before are and compares with a parser alone.
fn compare(documents: &[(JsonLdParser, &str)]) -> Vec<Vec<String>> {
    let (loads, loads_alone) = (Arc::default(), Arc::default());
    let cache = JsonLdContextCache::default();
    let mut results = Vec::new();
    for _ in 0..2 {
        results.clear();
        for (parser, context) in documents {
            let document = document(context);
            let result = read(
                parser.clone().with_context_cache(cache.clone()),
                &document,
                &loads,
            );
            assert_eq!(
                result,
                read(parser.clone(), &document, &loads_alone),
                "{context}"
            );
            results.push(result);
        }
    }
    assert!(loads.load(Ordering::Relaxed) * 2 <= loads_alone.load(Ordering::Relaxed));
    results
}

fn at(base: &str) -> JsonLdParser {
    JsonLdParser::new().with_base_iri(base).unwrap()
}

fn errors(result: &[String]) -> usize {
    result
        .iter()
        .filter(|line| line.starts_with("Error: "))
        .count()
}

#[test]
fn each_context_is_loaded_and_processed_once() {
    let loads = Arc::default();
    let cache = JsonLdContextCache::default();
    let document = document(r#""http://c/types""#);
    for base in ["http://a/", "http://b/"] {
        let parser = at(base).with_context_cache(cache.clone());
        assert_eq!(
            read(parser, &document, &loads),
            [
                format!("<{base}s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://v/T>"),
                format!("<{base}s> <http://v/n> \"a\"@en"),
                format!(
                    "<{base}s> <http://v/other> \"1\"^^<http://www.w3.org/2001/XMLSchema#integer>"
                ),
                format!("<{base}s> <http://v/c> <{base}o>"),
                format!("<{base}o> <http://w/n> \"b\""),
            ]
        );
    }
    assert_eq!(loads.load(Ordering::Relaxed), 2);
}

#[test]
fn the_contexts_before_count() {
    let results = compare(&[
        (at("http://a/"), r#""http://c/names""#),
        (at("http://a/"), r#"["http://c/types", "http://c/names"]"#),
        (at("http://a/"), r#"["http://c/names", "http://c/types"]"#),
        (at("http://a/"), r#""http://c/types""#),
        (
            at("http://a/"),
            r#"[{"other": "http://w/o"}, "http://c/names"]"#,
        ),
        (
            at("http://a/"),
            r#"["http://c/names", {"other": "http://w/o"}, "http://c/types"]"#,
        ),
        (
            at("http://a/"),
            r#"[{"other": "http://w/o"}, null, "http://c/names"]"#,
        ),
        (
            at("http://a/"),
            r#"[{"@base": "http://b/"}, "http://c/names"]"#,
        ),
        (
            at("http://a/"),
            r#"["http://c/names", {"@base": "http://b/"}]"#,
        ),
        (
            at("http://a/"),
            r#"["http://c/protected", "http://c/names"]"#,
        ),
        (at("http://a/"), r#""http://c/protected""#),
    ]);
    assert_eq!(
        results.iter().filter(|result| errors(result) > 0).count(),
        1
    );
    assert_ne!(results[1], results[2]);
}

#[test]
fn the_base_iri_is_the_one_of_the_document() {
    let loads = Arc::default();
    let cache = JsonLdContextCache::default();
    let document = r#"{"@context": "http://c/names", "@id": "s",
        "http://v/c": {"@context": null, "@id": "o", "http://v/n": "a"}}"#;
    for base in ["http://a/", "http://b/"] {
        assert_eq!(
            read(at(base).with_context_cache(cache.clone()), document, &loads),
            [
                format!("<{base}s> <http://v/c> <{base}o>"),
                format!("<{base}o> <http://v/n> \"a\""),
            ]
        );
    }
}

#[test]
fn what_depends_on_the_base_iri_is_not_kept() {
    let results = compare(&[
        (at("http://a/"), r#""http://c/relative""#),
        (at("http://b/"), r#""http://c/relative""#),
        (JsonLdParser::new(), r#""http://c/relative""#),
        (at("http://a/"), r#""http://c/relative_scoped""#),
        (JsonLdParser::new(), r#""http://c/relative_scoped""#),
        (at("http://a/"), r#""http://c/local""#),
        (at("http://b/"), r#""http://c/local""#),
    ]);
    assert_ne!(results[0], results[1]);
    assert!(errors(&results[3]) < errors(&results[4]));
}

#[test]
fn errors_are_reported_each_time() {
    let relaxed = at("http://a/").lenient();
    let old = at("http://a/").with_processing_mode(JsonLdProcessingMode::JsonLd1_0);
    let results = compare(&[
        (relaxed.clone(), r#""http://c/wrong_iri""#),
        (at("http://a/"), r#""http://c/wrong_iri""#),
        (at("http://a/"), r#""http://c/protected""#),
        (old, r#""http://c/protected""#),
        (at("http://a/"), r#""http://c/nested""#),
        (at("http://a/").with_max_nesting(3), r#""http://c/nested""#),
        (at("http://a/"), r#""http://c/wrong""#),
        (at("http://a/"), r#"["http://c/wrong", "http://c/names"]"#),
        (at("http://a/"), r#""http://c/missing""#),
        (at("http://a/"), r#""http://c/none""#),
        (
            at("http://a/"),
            r#"{"p": {"@id": "http://v/p", "@context": [null, "http://c/cycle"]}}"#,
        ),
        (at("http://a/"), r#""http://c/cycle""#),
        (at("http://a/"), r#""http://c/chain/4""#),
        (at("http://a/"), r#""http://c/chain/9""#),
    ]);
    assert_eq!(
        results
            .iter()
            .map(|result| errors(result) > 0)
            .collect::<Vec<_>>(),
        [
            false, true, false, true, false, true, true, true, true, true, false, true, false, true
        ]
    );
}
