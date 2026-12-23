#![cfg(test)]

use oxjsonld::{JsonLdErrorCode, JsonLdParser, JsonLdRemoteDocument, JsonLdSyntaxError};
use oxrdf::Quad;

const DEPTHS: [usize; 5] = [1, 20, 60, 2_000, 100_000];

fn nested(start: &str, middle: &str, end: &str, count: usize) -> String {
    format!("{}{middle}{}", start.repeat(count), end.repeat(count))
}

fn parse(document: &str) -> Vec<Result<Quad, JsonLdSyntaxError>> {
    JsonLdParser::new().for_slice(document).collect()
}

/// Checks a document that has `levels` nested arrays and objects and should be read as `quads` quads
fn check(document: &str, levels: usize, quads: usize) {
    let results = parse(document);
    if levels > 128 {
        let error = results.into_iter().find_map(Result::err).unwrap();
        assert!(
            matches!(error.code(), Some(JsonLdErrorCode::LoadingDocumentFailed)),
            "{error}"
        );
    } else {
        let results = results.into_iter().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(results.len(), quads);
    }
}

#[test]
fn objects_without_id() {
    for depth in DEPTHS {
        let document = nested(r#"{"http://example.com/p":"#, "1", "}", depth);
        check(&document, depth, depth);
    }
}

#[test]
fn objects_with_id() {
    for depth in DEPTHS {
        let start = r#"{"http://example.com/p":"#;
        let document = nested(start, "1", r#","@id":"http://example.com/s"}"#, depth);
        check(&document, depth, depth);
    }
}

#[test]
fn arrays() {
    for depth in DEPTHS {
        let array = nested("[", "1", "]", depth);
        let document = format!(r#"{{"http://example.com/p":{array}}}"#);
        check(&document, depth + 1, 1);
    }
}

#[test]
fn lists() {
    for depth in DEPTHS {
        let list = nested(r#"{"@list":["#, "1", "]}", depth);
        let document = format!(r#"{{"http://example.com/p":{list}}}"#);
        check(&document, 2 * depth + 1, 2 * depth + 1);
    }
}

#[test]
fn json_literals() {
    for depth in DEPTHS {
        let value = nested(r#"[{"a":"#, "1", "}]", depth);
        let document = format!(
            r#"{{"@context":{{"p":{{"@id":"http://example.com/p","@type":"@json"}}}},"p":{value}}}"#
        );
        check(&document, 2 * depth + 1, 1);
    }
}

#[test]
fn scoped_contexts() {
    for depth in DEPTHS {
        let start = r#"{"p":{"@id":"http://example.com/p","@context":"#;
        let context = nested(start, "{}", "}}", depth);
        let document = format!(r#"{{"@context":{context},"p":1}}"#);
        check(&document, 2 * depth + 2, 1);
    }
}

#[test]
fn remote_contexts() {
    for depth in DEPTHS {
        let start = r#"{"p":{"@id":"http://example.com/p","@context":"#;
        let context = format!(r#"{{"@context":{}}}"#, nested(start, "{}", "}}", depth));
        let results = JsonLdParser::new()
            .for_slice(r#"{"@context":"http://example.com/context","p":1}"#)
            .with_load_document_callback(move |url, _| {
                Ok(JsonLdRemoteDocument {
                    document: context.clone().into_bytes(),
                    document_url: url.into(),
                })
            })
            .collect::<Result<Vec<_>, _>>();
        if 2 * depth + 2 > 128 {
            let error = results.unwrap_err();
            assert!(
                matches!(
                    error.code(),
                    Some(JsonLdErrorCode::LoadingRemoteContextFailed)
                ),
                "{error}"
            );
        } else {
            assert_eq!(results.unwrap().len(), 1);
        }
    }
}

#[test]
fn terms_that_depend_on_the_next_one() {
    for count in [1, 20, 63, 64, 2_000, 20_000] {
        let terms = (0..count)
            .map(|i| format!(r#""t{i:05}":"t{:05}:x/","#, i + 1))
            .collect::<Vec<_>>()
            .concat();
        let document =
            format!(r#"{{"@context":{{{terms}"t{count:05}":"http://example.com/"}},"t00000":1}}"#);
        let results = parse(&document).into_iter().collect::<Result<Vec<_>, _>>();
        if count >= 64 {
            let error = results.unwrap_err();
            assert!(
                matches!(error.code(), Some(JsonLdErrorCode::ContextOverflow)),
                "{error}"
            );
        } else {
            let quads = results.unwrap();
            let expected = format!("http://example.com/{}", "x/".repeat(count));
            assert_eq!(quads[0].predicate.as_str(), expected);
        }
    }
}

#[test]
fn terms_that_depend_on_each_other() {
    for count in [2, 100, 2_000, 20_000] {
        let terms = (0..count)
            .map(|i| format!(r#""t{i:05}":"t{:05}:x""#, (i + 1) % count))
            .collect::<Vec<_>>()
            .join(",");
        let document = format!(r#"{{"@context":{{{terms}}},"t00000":1}}"#);
        assert!(parse(&document).iter().any(Result::is_err));
    }
}

#[test]
fn nullified_contexts() {
    for count in [1, 1_000, 200_000] {
        let nulls = vec!["null"; count].join(",");
        let document = format!(
            r#"{{"@context":{{"T":{{"@id":"http://example.com/T","@context":[{nulls}]}}}},"@type":"T","http://example.com/p":1}}"#
        );
        let quads = parse(&document)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(quads.len(), 2);
    }
}

#[test]
fn quads_are_returned_before_the_end_of_the_document() {
    let node = r#"{"@id":"http://example.com/s","http://example.com/p":1}"#;
    let document = format!("[{node},{node},[}}");
    let results = parse(&document);
    let are_quads = results.iter().map(Result::is_ok).collect::<Vec<_>>();
    assert_eq!(are_quads, [true, true, false]);
}
