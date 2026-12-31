#![cfg(test)]

use oxttl::{NTriplesParser, TextPosition, TurtleParser, TurtleSyntaxError};
use std::io::{self, Read};

struct Split<'a>(&'a [u8], usize);
impl Read for Split<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.1);
        self.1 = usize::MAX;
        self.0.read(&mut buf[..n])
    }
}

fn check_position(text: &str, p: TextPosition) {
    let prefix = &text[..usize::try_from(p.offset).unwrap()];
    let normalized = prefix.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines = normalized.split('\n');
    let tail = lines.next_back().unwrap();
    assert_eq!(p.line, u64::try_from(lines.count()).unwrap());
    assert_eq!(p.column, u64::try_from(tail.len()).unwrap());
    assert_eq!(
        p.character_column,
        u64::try_from(tail.chars().count()).unwrap()
    );
}

fn check(text: &str, err: &TurtleSyntaxError, token: &str) {
    let at = err.location();
    check_position(text, at.start);
    check_position(text, at.end);
    let start = usize::try_from(at.start.offset).unwrap();
    let end = usize::try_from(at.end.offset).unwrap();
    assert_eq!(&text[start..end], token);
}

#[test]
fn quoted_escapes_across_read_boundaries() {
    for sep in ["\r", "\n", "\r\n"] {
        let text = format!("# \u{e9}\u{1f600}{sep}<urn:\u{e9}> <urn:p> \"\u{e9}\u{1f600} \\z\" .");
        let err = NTriplesParser::new()
            .for_slice(&text)
            .find_map(Result::err)
            .unwrap();
        check(&text, &err, "\\z");
        for split in 1..text.len() {
            let error = NTriplesParser::new()
                .for_reader(Split(text.as_bytes(), split))
                .find_map(Result::err)
                .unwrap();
            assert_eq!(error.to_string(), err.to_string());
            let oxttl::TurtleParseError::Syntax(error) = error else {
                unreachable!()
            };
            check(&text, &error, "\\z");
        }
        let text = format!("<\u{e9}{sep}\\z>");
        let err = TurtleParser::new()
            .for_slice(&text)
            .find_map(Result::err)
            .unwrap();
        check(&text, &err, "\\z");
    }
}

#[test]
fn token_and_eof_after_non_ascii() {
    for (text, token) in [
        ("<urn:\u{e9}\u{1f600}> \"p\" <urn:o> .", "\"p\""),
        (
            "<urn:s> <urn:p> <http://example.com/o\r\nb\u{e9}",
            "<http://example.com/o\r\nb\u{e9}",
        ),
        ("<urn:s> <urn:p> \"\u{e9}\u{1f600}\" ! .", "!"),
    ] {
        let error = NTriplesParser::new()
            .for_slice(text)
            .find_map(Result::err)
            .unwrap();
        check(text, &error, token);
    }
}
