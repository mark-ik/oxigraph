#![cfg(test)]

use oxjsonld::{JsonLdParser, JsonLdProfile, JsonLdRdfDirection, JsonLdRemoteDocument};

fn parse(parser: JsonLdParser, document: &str) -> Vec<String> {
    let mut quads = parser
        .for_slice(document)
        .map(|quad| quad.unwrap().to_string())
        .collect::<Vec<_>>();
    quads.sort();
    quads
}

fn objects(direction: JsonLdRdfDirection, value: &str) -> Vec<String> {
    let document = format!(r#"{{"@id": "http://e/s", "http://e/p": {value}}}"#);
    let parser = JsonLdParser::new().with_rdf_direction(direction);
    let streaming = parser.clone().with_profile(JsonLdProfile::Streaming);
    let quads = parser
        .for_slice(&document)
        .map(|quad| quad.unwrap().object.to_string())
        .collect::<Vec<_>>();
    if direction != JsonLdRdfDirection::CompoundLiteral {
        assert_eq!(
            streaming
                .for_slice(&document)
                .map(|quad| quad.unwrap().object.to_string())
                .collect::<Vec<_>>(),
            quads
        );
    }
    quads
}

#[test]
fn directions() {
    let with_language = r#"{"@value": "v", "@language": "en-US", "@direction": "rtl"}"#;
    let without_language = r#"{"@value": "v", "@direction": "rtl"}"#;
    let number = r#"{"@value": 1, "@direction": "rtl"}"#;

    #[cfg(feature = "rdf-12")]
    {
        assert_eq!(
            JsonLdRdfDirection::default(),
            JsonLdRdfDirection::DirLangString
        );
        let direction = JsonLdRdfDirection::DirLangString;
        assert_eq!(objects(direction, with_language), ["\"v\"@en-us--rtl"]);
        assert_eq!(objects(direction, without_language), ["\"v\""]);
    }
    #[cfg(not(feature = "rdf-12"))]
    assert_eq!(JsonLdRdfDirection::default(), JsonLdRdfDirection::Drop);

    let direction = JsonLdRdfDirection::Drop;
    assert_eq!(objects(direction, with_language), ["\"v\"@en-us"]);
    assert_eq!(objects(direction, without_language), ["\"v\""]);

    let direction = JsonLdRdfDirection::I18nDatatype;
    assert_eq!(
        objects(direction, with_language),
        ["\"v\"^^<https://www.w3.org/ns/i18n#en-us_rtl>"]
    );
    assert_eq!(
        objects(direction, without_language),
        ["\"v\"^^<https://www.w3.org/ns/i18n#_rtl>"]
    );
    assert_eq!(
        objects(direction, number),
        ["\"1\"^^<https://www.w3.org/ns/i18n#_rtl>"]
    );

    let direction = JsonLdRdfDirection::CompoundLiteral;
    let quads = objects(direction, with_language);
    assert_eq!(quads.len(), 4);
    assert!(quads[0].starts_with("_:"));
    assert_eq!(quads[1..], ["\"v\"", "\"en-us\"", "\"rtl\""]);
    assert_eq!(objects(direction, without_language).len(), 3);
}

#[test]
fn compound_literals_in_lists_and_reverse_properties() {
    let parser = JsonLdParser::new().with_rdf_direction(JsonLdRdfDirection::CompoundLiteral);
    let value = r#"{"@value": "v", "@direction": "rtl"}"#;
    // List cell with rdf:first and rdf:rest, compound literal with rdf:value and rdf:direction
    let document = format!(r#"{{"@id": "http://e/s", "http://e/p": {{"@list": [{value}]}}}}"#);
    assert_eq!(parse(parser.clone(), &document).len(), 5);
    // The compound literal must not be emitted alone
    let document = format!(r#"{{"@id": "http://e/s", "p": {value}}}"#);
    assert_eq!(parse(parser, &document).len(), 0);
}

#[test]
fn expand_context() {
    let document = r#"{"@id": "s", "p": "o", "q": "r"}"#;
    let expected = [r#"<http://e/s> <http://e/p> "o""#];
    for context in [
        r#"{"@base": "http://e/", "p": "http://e/p"}"#,
        r#"{"@context": {"@base": "http://e/", "p": "http://e/p"}}"#,
        r#"[{"@base": "http://e/"}, {"p": "http://e/p"}]"#,
        r#"{"@context": [{"@base": "http://e/"}, {"p": "http://e/p"}]}"#,
    ] {
        let parser = JsonLdParser::new().with_expand_context(context);
        assert_eq!(parse(parser.clone(), document), expected, "{context}");
        let parser = parser.with_profile(JsonLdProfile::Streaming);
        assert_eq!(parse(parser, document), expected, "{context}");
    }
    // The contexts of the document apply after it
    let parser = JsonLdParser::new().with_expand_context(r#"{"@vocab": "http://e/a/"}"#);
    let document = r#"{"@context": {"q": "http://e/q"}, "@id": "http://e/s", "p": "o", "q": "r"}"#;
    assert_eq!(
        parse(parser, document),
        [
            r#"<http://e/s> <http://e/a/p> "o""#,
            r#"<http://e/s> <http://e/q> "r""#
        ]
    );
    for invalid in ["{", "1", r#"{"@context": {"p": 1}}"#] {
        assert!(
            JsonLdParser::new()
                .with_expand_context(invalid)
                .for_slice("{}")
                .any(|quad| quad.is_err()),
            "{invalid}"
        );
    }
}

#[test]
fn a_remote_context_can_name_a_missing_one() {
    let document = r#"{"@context": "http://c/", "@id": "http://e/s", "name": "a"}"#;
    let results = JsonLdParser::new()
        .for_slice(document)
        .with_load_document_callback(|url, _| match url {
            "http://c/" => Ok(JsonLdRemoteDocument {
                document: br#"{"@context": ["missing", {"name": "http://v/n"}]}"#.to_vec(),
                document_url: url.into(),
            }),
            _ => Err("not there".into()),
        })
        .map(|quad| match quad {
            Ok(quad) => quad.to_string(),
            Err(error) => error.to_string(),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        results,
        [
            "Failed to load remote context http://c/missing: not there",
            "<http://e/s> <http://v/n> \"a\""
        ]
    );
}
