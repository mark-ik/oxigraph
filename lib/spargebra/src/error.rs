use chumsky::error::Rich;
use chumsky::span::{SimpleSpan, Span};
use std::fmt;
use std::range::Range;

/// Error returned during SPARQL parsing.
#[derive(Debug, thiserror::Error)]
pub struct SparqlSyntaxError {
    message: String,
    location: Range<TextPosition>,
}

impl SparqlSyntaxError {
    pub(crate) fn limit(text: &str, span: SimpleSpan, message: String) -> Self {
        Self {
            message,
            location: TextPosition::from_text_span(text, span),
        }
    }

    pub(crate) fn from_chumsky<T: fmt::Display>(errors: Vec<Rich<'_, T>>, text: &str) -> Self {
        errors.into_iter().next().map_or_else(
            || SparqlSyntaxError {
                message: "Unknown parser error".into(),
                location: TextPosition::from_text_span(text, SimpleSpan::new((), 0..text.len())),
            },
            |e| SparqlSyntaxError {
                message: e.reason().to_string(),
                location: TextPosition::from_text_span(text, *e.span()),
            },
        )
    }

    pub(crate) fn from_algebra_builder(error: AlgebraBuilderError, text: &str) -> Self {
        Self {
            message: error.message,
            location: TextPosition::from_text_span(text, error.location),
        }
    }

    /// The location of the error in the input.
    #[inline]
    pub fn location(&self) -> Range<TextPosition> {
        self.location
    }

    /// The error message.
    #[inline]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for SparqlSyntaxError {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.location.start.offset + 1 >= self.location.end.offset {
            write!(
                f,
                "Syntax error at line {} column {}: {}",
                self.location.start.line + 1,
                self.location.start.column + 1,
                self.message
            )
        } else if self.location.start.line == self.location.end.line {
            write!(
                f,
                "Syntax error at line {} between columns {} and {}: {}",
                self.location.start.line + 1,
                self.location.start.column + 1,
                self.location.end.column + 1,
                self.message
            )
        } else {
            write!(
                f,
                "Syntax error between line {} column {} and line {} column {}: {}",
                self.location.start.line + 1,
                self.location.start.column + 1,
                self.location.end.line + 1,
                self.location.end.column + 1,
                self.message
            )
        }
    }
}

/// A zero-based position in the input.
#[derive(Eq, PartialEq, Debug, Copy, Clone)]
pub struct TextPosition {
    /// The line number.
    pub line: u64,
    /// The byte offset from the start of the line, measured in UTF-8 bytes.
    pub column: u64,
    /// Number of Unicode scalar values since the start of the line.
    /// This counts code points, not screen cells or UTF-16 code units.
    pub character_column: u64,
    /// The byte offset from the start of the input.
    pub offset: u64,
}

impl TextPosition {
    fn from_text_span(text: &str, span: SimpleSpan) -> Range<TextPosition> {
        Range {
            start: Self::from_text_position(text, span.start),
            end: Self::from_text_position(text, span.end),
        }
    }

    fn from_text_position(text: &str, position: usize) -> TextPosition {
        let prefix = &text.as_bytes()[..position];
        let mut line = 0;
        let mut start = 0;
        for (i, &byte) in prefix.iter().enumerate() {
            if matches!(byte, b'\r' | b'\n') {
                if byte == b'\r' || i == 0 || prefix[i - 1] != b'\r' {
                    line += 1;
                }
                start = i + 1;
            }
        }
        let tail = &prefix[start..];
        TextPosition {
            line,
            column: tail.len().try_into().unwrap(),
            character_column: tail
                .iter()
                .filter(|&&b| b & 0xc0 != 0x80)
                .count()
                .try_into()
                .unwrap(),
            offset: position.try_into().unwrap(),
        }
    }
}

pub(crate) struct AlgebraBuilderError {
    message: String,
    location: SimpleSpan,
}

impl AlgebraBuilderError {
    pub(crate) fn new(location: SimpleSpan, message: impl Into<String>) -> Self {
        Self {
            location,
            message: message.into(),
        }
    }
}
