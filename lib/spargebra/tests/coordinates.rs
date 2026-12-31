#![cfg(test)]
use spargebra::SparqlParser;

#[test]
fn query_and_update_retain_both_columns() {
    for sep in ["\r", "\n", "\r\n"] {
        for (update, prefix) in [(false, "SELECT * WHERE {"), (true, "INSERT DATA {")] {
            let text =
                format!("{prefix}{sep}<urn:\u{e9}\u{1f600}> <urn:p> \"\u{e9}\u{1f600}\" ! }}");
            let parser = SparqlParser::new();
            let error = if update {
                parser.parse_update(&text).unwrap_err()
            } else {
                parser.parse_query(&text).unwrap_err()
            };
            let range = error.location();
            for at in [range.start, range.end] {
                let offset = usize::try_from(at.offset).unwrap();
                let line = &text[prefix.len() + sep.len()..offset];
                assert_eq!(at.line, 1);
                assert_eq!(usize::try_from(at.column).unwrap(), line.len());
                assert_eq!(
                    usize::try_from(at.character_column).unwrap(),
                    line.chars().count()
                );
            }
            assert_eq!(
                usize::try_from(range.start.offset).unwrap(),
                text.find('!').unwrap()
            );
        }
    }
}

#[test]
fn template_variables_and_keywords_have_exact_byte_ranges() {
    let text = concat!(
        "ASK { ?\u{e4}",
        r#" ?PATH $value . # ?skip
        :SERVICE <urn:$PATH> "SERVICE" . SeRvIcE ?url { $this $PATH ?v } }"#
    );
    let tokens: Vec<_> = spargebra::variable_and_keyword_tokens(text)
        .map(|(range, token)| {
            assert_eq!(&text[range], token);
            token
        })
        .collect();
    assert_eq!(
        tokens,
        [
            "ASK", "?\u{e4}", "?PATH", "$value", "SeRvIcE", "?url", "$this", "$PATH", "?v"
        ]
    );
}
