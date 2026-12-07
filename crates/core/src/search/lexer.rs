//! Splits a query into tokens with byte spans.

use super::ast::Op;
use super::parser::ParseError;

/// Byte range in the query string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    LParen,
    RParen,
    /// `-` directly before a term or group.
    Neg,
    Or,
    And,
    /// Bare word or quoted phrase.
    Word(String),
    /// `!word` or `!"phrase"`.
    Exact(String),
    /// `key<op>value`.
    Term {
        key: String,
        key_span: Span,
        op: Op,
        op_span: Span,
        value: String,
        value_span: Span,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub(crate) fn tokenize(src: &str) -> Result<Vec<Token>, ParseError> {
    let mut lx = Lexer { src, pos: 0 };
    let mut out = Vec::new();
    loop {
        lx.skip_ws();
        let start = lx.pos;
        let Some(c) = lx.peek() else { break };
        let tok = match c {
            '(' => {
                lx.bump();
                Tok::LParen
            }
            ')' => {
                lx.bump();
                Tok::RParen
            }
            '-' => {
                lx.bump();
                if lx.at_delimiter() && lx.peek() != Some('(') {
                    return Err(ParseError::new("expected a term after '-'", start, 1));
                }
                Tok::Neg
            }
            '!' if lx.peek_at(1) != Some('=') => {
                lx.bump();
                if lx.at_delimiter() {
                    return Err(ParseError::new("expected a card name after '!'", start, 1));
                }
                let (value, _) = lx.value()?;
                Tok::Exact(value)
            }
            '"' => Tok::Word(lx.quoted()?.0),
            _ => lx.word_or_term()?,
        };
        out.push(Token {
            tok,
            span: Span::new(start, lx.pos),
        });
    }
    Ok(out)
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
}

impl Lexer<'_> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.bump();
        }
    }

    /// End of input, whitespace or a parenthesis: where a bare word stops.
    fn at_delimiter(&self) -> bool {
        self.peek()
            .is_none_or(|c| c.is_whitespace() || c == '(' || c == ')')
    }

    /// A quoted string starting at the current `"`. Supports `\"` and `\\`.
    fn quoted(&mut self) -> Result<(String, Span), ParseError> {
        let start = self.pos;
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(ParseError::new(
                        "unclosed quote",
                        start,
                        self.src.len() - start,
                    ));
                }
                Some('"') => return Ok((text, Span::new(start, self.pos))),
                Some('\\') if matches!(self.peek(), Some('"' | '\\')) => {
                    text.push(self.bump().unwrap());
                }
                Some(c) => text.push(c),
            }
        }
    }

    fn bare(&mut self) -> (String, Span) {
        let start = self.pos;
        while !self.at_delimiter() {
            self.bump();
        }
        (
            self.src[start..self.pos].to_string(),
            Span::new(start, self.pos),
        )
    }

    /// A quoted string or a bare word.
    fn value(&mut self) -> Result<(String, Span), ParseError> {
        if self.peek() == Some('"') {
            self.quoted()
        } else {
            Ok(self.bare())
        }
    }

    fn op(&mut self) -> Option<Op> {
        let rest = &self.src[self.pos..];
        let (op, len) = if rest.starts_with("!=") {
            (Op::Ne, 2)
        } else if rest.starts_with("<=") {
            (Op::Le, 2)
        } else if rest.starts_with(">=") {
            (Op::Ge, 2)
        } else if rest.starts_with(':') {
            (Op::Colon, 1)
        } else if rest.starts_with('=') {
            (Op::Eq, 1)
        } else if rest.starts_with('<') {
            (Op::Lt, 1)
        } else if rest.starts_with('>') {
            (Op::Gt, 1)
        } else {
            return None;
        };
        self.pos += len;
        Some(op)
    }

    fn word_or_term(&mut self) -> Result<Tok, ParseError> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.bump();
        }
        let key_end = self.pos;
        if key_end > start {
            let op_start = self.pos;
            if let Some(op) = self.op() {
                let op_span = Span::new(op_start, self.pos);
                let key = &self.src[start..key_end];
                if self.at_delimiter() {
                    return Err(ParseError::new(
                        format!("expected a value after '{key}{}'", op.as_str()),
                        self.pos,
                        0,
                    ));
                }
                let (value, value_span) = self.value()?;
                return Ok(Tok::Term {
                    key: key.to_string(),
                    key_span: Span::new(start, key_end),
                    op,
                    op_span,
                    value,
                    value_span,
                });
            }
        }
        self.pos = start;
        let (word, _) = self.bare();
        Ok(if word.eq_ignore_ascii_case("or") {
            Tok::Or
        } else if word.eq_ignore_ascii_case("and") {
            Tok::And
        } else {
            Tok::Word(word)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        tokenize(s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn words_and_terms() {
        assert_eq!(
            toks(r#"bolt -t:"legendary creature" (a OR b)"#),
            vec![
                Tok::Word("bolt".into()),
                Tok::Neg,
                Tok::Term {
                    key: "t".into(),
                    key_span: Span::new(6, 7),
                    op: Op::Colon,
                    op_span: Span::new(7, 8),
                    value: "legendary creature".into(),
                    value_span: Span::new(8, 28),
                },
                Tok::LParen,
                Tok::Word("a".into()),
                Tok::Or,
                Tok::Word("b".into()),
                Tok::RParen,
            ]
        );
    }

    #[test]
    fn operators() {
        for (q, op) in [
            ("cmc:1", Op::Colon),
            ("cmc=1", Op::Eq),
            ("cmc!=1", Op::Ne),
            ("cmc<1", Op::Lt),
            ("cmc<=1", Op::Le),
            ("cmc>1", Op::Gt),
            ("cmc>=1", Op::Ge),
        ] {
            match &toks(q)[0] {
                Tok::Term { op: got, value, .. } => {
                    assert_eq!(*got, op, "{q}");
                    assert_eq!(value, "1", "{q}");
                }
                t => panic!("{q}: {t:?}"),
            }
        }
    }

    #[test]
    fn exact_and_escapes() {
        assert_eq!(
            toks(r#"!"Fire // Ice""#),
            vec![Tok::Exact("Fire // Ice".into())]
        );
        assert_eq!(toks("!fire"), vec![Tok::Exact("fire".into())]);
        assert_eq!(
            toks(r#""a \"b\" \\c""#),
            vec![Tok::Word(r#"a "b" \c"#.into())]
        );
    }

    #[test]
    fn non_ascii_and_punctuation_words() {
        assert_eq!(
            toks("Æther ach! hans,"),
            vec![
                Tok::Word("Æther".into()),
                Tok::Word("ach!".into()),
                Tok::Word("hans,".into())
            ]
        );
    }
}
