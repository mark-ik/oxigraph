use super::{check_errors, check_same, read};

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
    for container in [
        r#""@graph""#,
        r#"["@graph","@set"]"#,
        r#""@list""#,
        r#""@set""#,
    ] {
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
