//! Documents that W3C's test suite doesn't have, and what W3C's expansion algorithm makes of them

#![cfg(test)]

use oxjsonld::{JsonLdParser, JsonLdRemoteDocument};
use std::collections::HashMap;

/// The quads, with blank nodes named in the order in which they come, or the code of the first error.
fn read(document: &str) -> Result<Vec<String>, String> {
    let mut names = HashMap::new();
    JsonLdParser::new()
        .for_slice(document)
        .map(|quad| {
            let quad = quad
                .map_err(|e| {
                    e.code()
                        .map_or_else(|| e.to_string(), |code| code.to_string())
                })?
                .to_string();
            Ok(quad
                .split(' ')
                .map(|term| {
                    if term.starts_with("_:") {
                        let next = names.len();
                        format!("_:{}", names.entry(term.to_owned()).or_insert(next))
                    } else {
                        term.into()
                    }
                })
                .collect::<Vec<_>>()
                .join(" "))
        })
        .collect()
}

fn check_same(documents: &[(&str, &str)]) {
    for (document, simple) in documents {
        let quads = read(simple).unwrap_or_else(|code| panic!("{code} in {simple}"));
        assert_eq!(read(document), Ok(quads), "{document}");
    }
}

fn check_errors(documents: &[(&str, &str)]) {
    for (document, code) in documents {
        assert_eq!(read(document), Err((*code).to_owned()), "{document}");
    }
}

#[test]
fn contexts_need_an_iri_to_begin_with() {
    check_errors(&[
        (
            r#"{"@context": {"@vocab": "rel/"}}"#,
            "invalid vocab mapping",
        ),
        (r#"{"@context": {"@base": "rel/"}}"#, "invalid base IRI"),
    ]);
    check_same(&[
        (
            r#"{"@context": [{"@base": "http://e/"}, {"@base": "x/", "@vocab": "v#"}], "@id": "s", "a": 1}"#,
            r#"{"@id": "http://e/x/s", "http://e/x/v#a": 1}"#,
        ),
        // With a wrong character it is no base
        (
            r#"{"@context": {"@base": "http://e/<>/"}, "@id": "http://e/s", "http://v/a": [{"@id": "o"}, 1]}"#,
            r#"{"@id": "http://e/s", "http://v/a": 1}"#,
        ),
    ]);
}

#[test]
fn terms_that_another_one_names_first() {
    check_errors(&[(
        r#"{"@context": [{"@protected": true, "a": "b:a", "b": "http://v/"}, {"b": "http://w/"}]}"#,
        "protected term redefinition",
    )]);
    check_same(&[
        (
            r#"{"@context": [
                {"@protected": true, "a": "b:a", "b": "http://v/"},
                {"b": "http://v/", "a": "b:a"}
            ], "a": 1}"#,
            r#"{"http://v/a": 1}"#,
        ),
        // The context of a property can define protected terms again
        (
            r#"{
                "@context": {
                    "b": {"@id": "http://v/b", "@protected": true},
                    "p": {"@id": "http://v/p", "@context": {"a": "b", "b": "http://w/b"}}
                },
                "p": {"a": 1}
            }"#,
            r#"{"http://v/p": {"http://w/b": 1}}"#,
        ),
    ]);
}

/// The context of `T` is relative to the one that has `T`, and `A` needs `T` before its turn.
#[test]
fn a_term_that_is_named_first_knows_its_context() {
    let quads = JsonLdParser::new()
        .for_slice(r#"{"@context": "http://d/x/main", "@type": "T", "b": 1}"#)
        .with_load_document_callback(|url, _| {
            let context = match url {
                "http://d/x/main" => {
                    r#"{"@context": {
                        "A": {"@id": "http://v/A", "@type": "T"},
                        "T": {"@id": "http://v/T", "@context": "scoped"}
                    }}"#
                }
                "http://d/x/scoped" => r#"{"@context": {"b": "http://v/b"}}"#,
                _ => return Err(format!("no {url}").into()),
            };
            Ok(JsonLdRemoteDocument {
                document: context.into(),
                document_url: url.into(),
            })
        })
        .map(|quad| quad.unwrap().predicate.into_string())
        .collect::<Vec<_>>();
    assert_eq!(
        quads,
        [
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
            "http://v/b"
        ]
    );
}
