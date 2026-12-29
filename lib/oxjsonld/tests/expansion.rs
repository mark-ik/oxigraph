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
fn the_values_of_unknown_keys_are_not_read() {
    check_same(&[
        (
            r#"{"x": {"@type": "http://v/T"}, "http://v/a": 1}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"x": [{"@id": 1}, {"@context": {"T": 1}}, {"@list": [1]}], "http://v/a": 1}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"@none": {"@type": "http://v/T"}, "@foo": {"@id": 1}, "http://v/a": 1}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"@reverse": {"x": 1, "http://v/a": {"@id": "http://e/o"}}, "@id": "http://e/s"}"#,
            r#"{"@id": "http://e/o", "http://v/a": {"@id": "http://e/s"}}"#,
        ),
        (
            r#"{"http://v/a": {"@value": 1, "x": {"@id": 1}}}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"http://v/a": {"@set": [1], "x": 1, "@none": 1}}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@type"}}, "a": {"x": 1}}"#,
            r#"{}"#,
        ),
    ]);
}

#[test]
fn what_says_nothing_is_no_mistake() {
    check_same(&[
        (
            r#"{"http://v/a": [{"@value": null, "@type": "x"}, 1]}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"http://v/a": {"@id": "http://e/o", "@direction": "ltr", "@language": "en"}}"#,
            r#"{"http://v/a": {"@id": "http://e/o"}}"#,
        ),
        (
            r#"{"http://v/a": {"@set": [1], "@nest": {}, "@reverse": {}}}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"{"@included": [null, 1, {"@id": "http://e/s", "http://v/a": 1}]}"#,
            r#"{"@id": "http://e/s", "http://v/a": 1}"#,
        ),
        (
            r#"{"@nest": {"@context": 1, "http://v/a": 1}}"#,
            r#"{"http://v/a": 1}"#,
        ),
        (
            r#"[1, {"@value": 1}, {"@list": [{"http://v/a": 1}]}]"#,
            r#"[]"#,
        ),
    ]);
}

#[test]
fn root_graph_inside_a_set_stays_in_the_default_graph() {
    let graph = r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}}"#;
    let array = format!("[{graph}]");
    check_same(&[
        (graph, r#"{"@id": "http://e/s", "http://v/d": 1}"#),
        (&format!(r#"{{"@set": {graph}}}"#), graph),
        (&format!(r#"{{"@set": {{"@set": {graph}}}}}"#), graph),
        (&format!(r#"{{"@set": {array}}}"#), &array),
        (&format!(r#"[{{"@set": {graph}}}]"#), &array),
        (
            r#"{"@set":{"@context":{"graph":"@graph"},"graph":{"@id":"http://e/s","http://v/d":1}},"unknown":null}"#,
            graph,
        ),
    ]);
    assert_ne!(read(graph), read(&array));
}

#[test]
fn root_graph_placement_uses_the_expanded_object() {
    let default = r#"{"@id": "http://e/s", "http://v/d": 1}"#;
    check_same(&[
        (
            r#"{"@nest": {"@graph": {"@id": "http://e/s", "http://v/d": 1}}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "@nest": {"unknown": 1}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "@reverse": {"unknown": {"@id": 1}}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "http://v/p": {"@language": "de"}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "http://v/p": {"value": null, "@language": "de"}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "http://v/p": {"unknown": {"@graph": 1}, "@language": "de", "http://v/q": null}}"#,
            default,
        ),
        (
            r#"{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "http://v/p": {"@language": "de", "http://v/q": 2}}"#,
            r#"[{"@graph": {"@id": "http://e/s", "http://v/d": 1}, "http://v/p": {"http://v/q": 2}}]"#,
        ),
        (
            r#"{"@context":{"nest":{"@id":"@nest","@context":{"g":"@graph"}}},"nest":{"g":{"@id":"http://e/s","http://v/d":1}}}"#,
            default,
        ),
        (
            r#"{"@nest": {"@graph": {"@id": "http://e/s", "http://v/d": 1}}, "@id": "http://e/g"}"#,
            r#"{"@id": "http://e/g", "@graph": {"@id": "http://e/s", "http://v/d": 1}}"#,
        ),
        (
            r#"{"@nest": {"@graph": {"@id": "http://e/s", "http://v/d": 1}, "@index": "named"}}"#,
            r#"[{"@graph": {"@id": "http://e/s", "http://v/d": 1}}]"#,
        ),
        (
            r#"{"@nest": {"@graph": {"@id": "http://e/s", "http://v/d": 1}}, "http://v/p": []}"#,
            r#"[{"@graph": {"@id": "http://e/s", "http://v/d": 1}}]"#,
        ),
    ]);
    check_errors(&[(
        r#"{"@graph": {"http://v/d": 1}, "http://v/p": {"@language": 1}}"#,
        "invalid language-tagged string",
    )]);
}

#[test]
fn language_only_values_are_dropped_before_container_wrapping() {
    for container in [r#""@graph""#, r#"["@graph","@set"]"#, r#""@list""#, r#""@set""#] {
        let document = format!(
            r#"{{"@context":{{"c":{{"@id":"http://v/c","@container":{container}}}}},"c":{{"@language":"en"}},"@graph":{{"@id":"http://e/s","http://v/p":1}}}}"#
        );
        check_same(&[(&document, r#"{"@id":"http://e/s","http://v/p":1}"#)]);
    }
    check_same(&[
        (
            r#"{"@context":{"c":{"@id":"http://v/c","@container":"@graph"}},"c":{"@language":"en"},"@graph":{"c":{}}}"#,
            r#"{"http://v/c":{"@graph":[{}]}}"#,
        ),
        (
            r#"{"@context":{"c":{"@id":"http://v/c","@container":"@language"}},"c":{"@language":"en"},"@graph":{"@id":"http://e/s","http://v/p":1}}"#,
            r#"[{"http://v/c":{"@value":"en","@language":"@language"},"@graph":{"@id":"http://e/s","http://v/p":1}}]"#,
        ),
    ]);
}

#[test]
fn reverse_maps_use_the_context_before_the_type_scope() {
    check_same(&[
        (
            r#"{"@context":{"b":"http://v/b","T":{"@id":"http://v/T","@context":{"b":null}}},"@type":"T","@reverse":{"b":{"@id":"http://e/o"}}}"#,
            r#"{"@type":"http://v/T","@reverse":{"http://v/b":{"@id":"http://e/o"}}}"#,
        ),
        (
            r#"{"@context":{"a":{"@reverse":"http://v/a"},"T":{"@id":"http://v/T","@context":null}},"@type":["http://v/U","T"],"@reverse":{"a":[{"@id":"http://e/o"}]}}"#,
            r#"{"@type":["http://v/U","http://v/T"],"http://v/a":{"@id":"http://e/o"}}"#,
        ),
    ]);
}

#[test]
fn graph_containers_take_everything() {
    let around = |value: &str| {
        format!(
            r#"{{"@context": {{"g": {{"@id": "http://v/g", "@container": "@graph"}}}}, "g": {value}}}"#
        )
    };
    let list = around(r#"{"@list": [{"http://v/a": 1}]}"#);
    let node = around(r#"{"@set": [{"http://v/a": 1}]}"#);
    check_same(&[
        (&around(r#"{"@set": []}"#), "{}"),
        (&around("[null]"), "{}"),
        (&around("1"), r#"{"http://v/g": {"@graph": []}}"#),
        (&list, r#"{"http://v/g": {"@graph": [{"http://v/a": 1}]}}"#),
        (&node, r#"{"http://v/g": {"@graph": [{"http://v/a": 1}]}}"#),
    ]);
}

#[test]
fn types_change_what_the_other_keys_mean() {
    check_same(&[
        (
            r#"{
                "@context": {"T": {"@id": "http://v/T", "@context": {"ref": "@id", "a": "http://v/a"}}},
                "a": 1,
                "ref": "http://e/s",
                "@type": "T"
            }"#,
            r#"{"@id": "http://e/s", "@type": "http://v/T", "http://v/a": 1}"#,
        ),
        // Without the context `type` is no keyword
        (
            r#"{
                "@context": {"type": "@type", "T": {"@id": "http://v/T", "@context": null}},
                "type": "T",
                "@id": "http://e/s",
                "http://v/a": 1
            }"#,
            r#"{"@id": "http://e/s", "http://v/a": 1}"#,
        ),
        (
            r#"{
                "@context": {"type": "@type", "T": {"@id": "http://v/T", "@context": null}},
                "http://v/a": {"@value": "x", "type": "T"}
            }"#,
            r#"{"http://v/a": "x"}"#,
        ),
        // Only as JSON, `null` is a value
        (
            r#"{
                "@context": {
                    "a": "http://v/a",
                    "T": {"@id": "http://v/T", "@context": {"a": {"@id": "http://v/a", "@type": "@json"}}},
                    "U": {"@id": "http://v/U", "@context": {"b": "http://v/b"}}
                },
                "a": null,
                "@type": ["U", "T"]
            }"#,
            r#"{
                "@type": ["http://v/T", "http://v/U"],
                "http://v/a": {"@type": "@json", "@value": null}
            }"#,
        ),
        // The context of a type ends with the node, and that of a property doesn't
        (
            r#"{
                "@context": {
                    "@vocab": "http://v/",
                    "T": {"@context": {"@vocab": "http://w/"}},
                    "p": {"@id": "http://v/p", "@context": {"@vocab": "http://x/"}}
                },
                "@type": "T",
                "a": {"b": 1},
                "p": {"b": {"c": 1}}
            }"#,
            r#"{
                "@type": "http://v/T",
                "http://w/a": {"http://v/b": 1},
                "http://v/p": {"http://x/b": {"http://x/c": 1}}
            }"#,
        ),
    ]);
}

#[test]
fn maps() {
    check_same(&[
        // The key is the datatype of a literal
        (
            r#"{
                "@context": {"a": {"@id": "http://v/a", "@container": "@type"}},
                "a": {"http://v/T": [{"@value": "1"}, {"@id": "http://e/o"}]}
            }"#,
            r#"{"http://v/a": [
                {"@value": "1", "@type": "http://v/T"},
                {"@id": "http://e/o", "@type": "http://v/T"}
            ]}"#,
        ),
        (
            r#"{
                "@context": {
                    "none": "@none",
                    "a": {"@id": "http://v/a", "@container": ["@type", "@set"]}
                },
                "a": {"none": {"@id": "http://e/o", "http://v/b": 1}, "http://v/T": {"http://v/b": 2}}
            }"#,
            r#"{"http://v/a": [
                {"@id": "http://e/o", "http://v/b": 1},
                {"@type": "http://v/T", "http://v/b": 2}
            ]}"#,
        ),
        (
            r#"{
                "@context": {"a": {"@id": "http://v/a", "@container": ["@graph", "@id"]}},
                "a": {"http://e/g": {"@id": "http://e/s", "http://v/b": 1}}
            }"#,
            r#"{"http://v/a": {
                "@id": "http://e/g",
                "@graph": {"@id": "http://e/s", "http://v/b": 1}
            }}"#,
        ),
        (
            r#"{
                "@context": {"a": {"@id": "http://v/a", "@container": "@index", "@index": "http://v/i"}},
                "a": {"x": {"@id": "http://e/o", "http://v/i": "y"}}
            }"#,
            r#"{"http://v/a": {"@id": "http://e/o", "http://v/i": ["x", "y"]}}"#,
        ),
    ]);
}

#[test]
fn reverse_properties() {
    check_same(&[
        (
            r#"{
                "@id": "http://e/s",
                "@reverse": {"@context": {"a": "http://v/a"}, "a": {"@id": "http://e/o"}}
            }"#,
            r#"{"@id": "http://e/o", "http://v/a": {"@id": "http://e/s"}}"#,
        ),
        // The reverse of a reverse property
        (
            r#"{
                "@context": {"a": {"@reverse": "http://v/a"}},
                "@id": "http://e/s",
                "@reverse": {"a": {"@id": "http://e/o"}}
            }"#,
            r#"{"@id": "http://e/s", "http://v/a": {"@id": "http://e/o"}}"#,
        ),
        // A graph around a literal is a node
        (
            r#"{
                "@context": {"g": {"@id": "http://v/g", "@container": "@graph"}},
                "@id": "http://e/s",
                "@reverse": {"g": 1}
            }"#,
            r#"{"@graph": {"http://v/g": {"@id": "http://e/s"}}}"#,
        ),
    ]);
    let list = r#""@context": {"l": {"@id": "http://v/l", "@container": "@list"}}"#;
    check_errors(&[
        (
            &format!(r#"{{{list}, "@reverse": {{"l": {{"@id": "http://e/o"}}}}}}"#),
            "invalid reverse property value",
        ),
        (
            r#"{
                "@context": {"j": {"@id": "http://v/j", "@context": {"j": {"@id": "http://v/j", "@type": "@json"}}}},
                "@reverse": {"j": 1}
            }"#,
            "invalid reverse property value",
        ),
        (
            r#"{"@reverse": {"@none": 1}}"#,
            "invalid reverse property map",
        ),
    ]);
}

#[test]
fn value_objects() {
    check_errors(&[
        (
            r#"{"http://v/a": {"@value": 1, "@type": []}}"#,
            "invalid typed value",
        ),
        (
            r#"{"http://v/a": {"@value": "1", "@type": ["http://v/T", "http://v/U"]}}"#,
            "invalid typed value",
        ),
        (r#"{"@value": {}, "x": 1}"#, "invalid value object value"),
        (
            r#"{"@value": 1, "@direction": 1}"#,
            "invalid base direction",
        ),
    ]);
}

#[test]
fn a_string_does_not_open_protected_terms() {
    let around = |value: &str| {
        format!(
            r#"{{
                "@context": {{
                    "b": {{"@id": "http://v/b", "@protected": true}},
                    "p": {{"@id": "http://v/p", "@context": {{"@language": "en", "b": "http://w/b"}}}}
                }},
                "p": {value}
            }}"#
        )
    };
    check_same(&[(
        &around(r#"{"b": "x"}"#),
        r#"{"http://v/p": {"http://w/b": {"@value": "x", "@language": "en"}}}"#,
    )]);
    check_errors(&[(&around(r#""x""#), "protected term redefinition")]);
}

#[test]
fn containers_name_their_parts_in_any_order() {
    let around = |container: &str| {
        format!(
            r#"{{
                "@context": {{"a": {{"@id": "http://v/a", "@container": {container}}}}},
                "a": {{"http://v/T": [{{"@id": "http://e/o"}}]}}
            }}"#
        )
    };
    let simple = r#"{"http://v/a": {"@id": "http://e/o", "@type": "http://v/T"}}"#;
    check_same(&[
        (&around(r#"["@type", "@set"]"#), simple),
        (&around(r#"["@set", "@type"]"#), simple),
        (&around(r#""@type""#), simple),
    ]);
}

#[test]
fn arrays_in_arrays() {
    let in_lists = r#"{"http://v/a": {"@list": [{"@list": ["x"]}, {"@list": []}]}}"#;
    let in_list = r#"{"http://v/a": {"@list": ["x", "y"]}}"#;
    check_same(&[
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@list"}}, "a": [["x"], []]}"#,
            in_lists,
        ),
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@list"}}, "a": {"@set": [["x"], {"@set": []}]}}"#,
            in_lists,
        ),
        (
            r#"{"http://v/a": {"@list": [["x"], [], "y"]}}"#,
            in_list,
        ),
        // A context inside says what they are from there on
        (
            r#"{"http://v/a": {"@context": {"http://v/a": {"@container": "@list"}}, "@list": [["x"], []]}}"#,
            in_lists,
        ),
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@context": {"a": {"@id": "http://v/a", "@container": "@list"}}}}, "a": {"@set": [["x", "y"]]}}"#,
            in_list,
        ),
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@list"}}, "a": {"@context": null, "@list": [["x"], ["y"]]}}"#,
            in_list,
        ),
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@list", "@context": {"a": null}}}, "a": {"@set": [["x"], ["y"]]}}"#,
            in_list,
        ),
        // Each list gets a graph
        (
            r#"{"@context": {"a": {"@id": "http://v/a", "@container": "@graph", "@context": {"a": {"@id": "http://v/a", "@container": "@list"}}}}, "a": {"@set": [[{"@id": "http://e/s", "http://v/b": 1}], {"@set": ["x"]}, "x"]}}"#,
            r#"{"http://v/a": [{"@graph": {"@id": "http://e/s", "http://v/b": 1}}, {}, {}]}"#,
        ),
    ]);
}

#[test]
fn identifiers_that_mean_nothing() {
    check_same(&[
        // There is nothing to say about the node, only about others in it
        (
            r#"{"http://v/a": {"@id": "@foo", "http://v/b": {"@id": "http://e/o", "http://v/c": 1}}}"#,
            r#"{"@id": "http://e/o", "http://v/c": 1}"#,
        ),
        (
            r#"{
                "@context": {"a": {"@id": "http://v/a", "@container": "@id"}},
                "a": {"@foo": {"http://v/b": 1}, "http://e/o": {"http://v/b": 2}}
            }"#,
            r#"{"http://v/a": {"@id": "http://e/o", "http://v/b": 2}}"#,
        ),
        // It has its place in a list, and its graph
        (
            r#"{"http://v/a": {"@list": [{"@id": "@foo"}, 1]}}"#,
            r#"{"http://v/a": {"http://www.w3.org/1999/02/22-rdf-syntax-ns#rest": {"@list": [1]}}}"#,
        ),
        (
            r#"{
                "@context": {"a": {"@id": "http://v/a", "@type": "@id", "@container": "@graph"}},
                "a": "@foo"
            }"#,
            r#"{"http://v/a": {}}"#,
        ),
    ]);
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
