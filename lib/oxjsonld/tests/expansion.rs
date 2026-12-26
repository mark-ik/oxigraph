//! Documents that W3C's test suite doesn't have, and what W3C's expansion algorithm makes of them

#![cfg(test)]

use oxjsonld::JsonLdParser;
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
