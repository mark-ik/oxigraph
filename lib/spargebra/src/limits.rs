//! Check before the recursive grammar. Use lexer tokens so that punctuation
//! inside IRIs, strings, escaped local names and comments is inert.
use crate::SparqlSyntaxError;
use crate::lexer::Token;
use chumsky::span::Spanned;

#[derive(Clone)]
pub(super) struct Limits {
    pub nesting: usize,
    pub operators: usize,
    pub flat_sequence: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            nesting: 128,
            operators: 256,
            flat_sequence: 4096,
        }
    }
}

impl Limits {
    pub fn check(
        &self,
        tokens: &[Spanned<Token<'_>>],
        text: &str,
    ) -> Result<(), SparqlSyntaxError> {
        let mut levels = Vec::new();
        let mut operators = 0_usize;
        let mut prefix = 0_usize;
        let mut values = false;
        for token in tokens {
            let item = token.inner;
            // Signed numerics in a VALUES table denote distinct terms.
            if let Token::Keyword(name) = item
                && name.eq_ignore_ascii_case("VALUES")
            {
                values = true;
            }
            let op = if let Token::Operator(op) = item {
                op
            } else {
                ""
            };
            // The outer graph pattern isn't nested. Consecutive prefix
            // operators can also recurse, without opening any delimiters.
            if matches!(op, "!" | "^" | "+" | "-") {
                prefix += 1;
            } else {
                prefix = 0;
            }
            match op {
                "{" | "(" | "[" | "<<" | "<<(" | "{|" => {
                    levels.push(operators);
                    operators = 0;
                }
                "}" | ")" | "]" | ">>" | ")>>" | "|}" => {
                    operators = levels.pop().unwrap_or_default();
                    if op == "}" {
                        values = false;
                    }
                }
                "." | ";" | "," => operators = 0,
                "&&" | "||" | "+" | "-" | "*" | "/" | "|" | "^" | "!" => operators += 1,
                _ if !values
                    && matches!(
                        item,
                        Token::IntegerPositive(_)
                            | Token::IntegerNegative(_)
                            | Token::DecimalPositive(_)
                            | Token::DecimalNegative(_)
                            | Token::DoublePositive(_)
                            | Token::DoubleNegative(_)
                    ) =>
                {
                    operators += 1
                }
                _ => (),
            }
            if levels.len().saturating_sub(1) > self.nesting || prefix > self.nesting {
                return Err(SparqlSyntaxError::limit(
                    text,
                    token.span,
                    format!(
                        "More than {} nested groups or prefix operators",
                        self.nesting
                    ),
                ));
            }
            if operators > self.operators {
                return Err(SparqlSyntaxError::limit(
                    text,
                    token.span,
                    format!("More than {} chained operators", self.operators),
                ));
            }
        }
        Ok(())
    }
}
