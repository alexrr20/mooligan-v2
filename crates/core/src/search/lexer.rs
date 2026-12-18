//! Splits a query into tokens with byte spans.

use super::ast::{Op, Unique};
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
        /// For a `/regex/` value: the pattern between the slashes, with `\/`
        /// unescaped to `/` (other escapes kept as written).
        value: String,
        /// Includes the quotes or slashes.
        value_span: Span,
        /// The value was written as `/regex/`.
        regex: bool,
    },
    /// `++` (`unique:prints`) or `@@` (`unique:art`).
    Unique(Unique),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Token {
    pub tok: Tok,
    pub span: Span,
}

pub(crate) fn tokenize(src: &str) -> Result<Vec<Token>, ParseError> {
    let (toks, error) = tokenize_prefix(src);
    match error {
        Some(e) => Err(e),
        None => Ok(toks),
    }
}

/// The tokens up to the first error, if any. The broken token starts at the
/// first non-space after the last good one.
pub(crate) fn tokenize_prefix(src: &str) -> (Vec<Token>, Option<ParseError>) {
    let mut out = Vec::new();
    let error = tokenize_into(src, &mut out).err();
    (out, error)
}

fn tokenize_into(src: &str, out: &mut Vec<Token>) -> Result<(), ParseError> {
    let mut lx = Lexer { src, pos: 0 };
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
            '+' | '@' if lx.peek_at(1) == Some(c) && lx.delimiter_at(2) => {
                lx.bump();
                lx.bump();
                Tok::Unique(if c == '+' {
                    Unique::Prints
                } else {
                    Unique::Art
                })
            }
            _ => lx.word_or_term()?,
        };
        out.push(Token {
            tok,
            span: Span::new(start, lx.pos),
        });
    }
    Ok(())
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

    /// Whether the char `n` chars ahead is a delimiter (or the end).
    fn delimiter_at(&self, n: usize) -> bool {
        self.peek_at(n)
            .is_none_or(|c| c.is_whitespace() || c == '(' || c == ')')
    }

    /// A `/regex/` starting at the current `/`. `\/` becomes `/`; other
    /// backslash escapes are kept as written (so `\\/` is an escaped
    /// backslash followed by the closing slash).
    fn regex(&mut self) -> Result<(String, Span), ParseError> {
        let start = self.pos;
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                None => {
                    return Err(ParseError::new(
                        "unterminated regular expression: add a closing '/' (write '\\/' for a literal slash)",
                        start,
                        self.src.len() - start,
                    ));
                }
                Some('/') => break,
                Some('\\') => match self.bump() {
                    Some('/') => text.push('/'),
                    Some(c) => {
                        text.push('\\');
                        text.push(c);
                    }
                    None => text.push('\\'),
                },
                Some(c) => text.push(c),
            }
        }
        let span = Span::new(start, self.pos);
        if !self.at_delimiter() {
            let flags_start = self.pos;
            self.bare();
            return Err(ParseError::new(
                "regular expressions can't have flags or trailing text after the closing '/' (they're always case-insensitive)",
                flags_start,
                self.pos - flags_start,
            ));
        }
        Ok((text, span))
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
                let regex = self.peek() == Some('/');
                let (value, value_span) = if regex { self.regex()? } else { self.value()? };
                return Ok(Tok::Term {
                    key: key.to_string(),
                    key_span: Span::new(start, key_end),
                    op,
                    op_span,
                    value,
                    value_span,
                    regex,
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
                    regex: false,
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

    #[test]
    fn regex_values() {
        let one = |q: &str| match tokenize(q).unwrap().remove(0).tok {
            Tok::Term {
                value,
                value_span,
                regex,
                ..
            } => (value, value_span, regex),
            t => panic!("{q}: {t:?}"),
        };
        assert_eq!(
            one(r"o:/^{T}:/"),
            (r"^{T}:".to_string(), Span::new(2, 9), true)
        );
        // Spaces and parentheses are part of the pattern.
        assert_eq!(
            one(r"o:/artifact (\w* )?token/").0,
            r"artifact (\w* )?token"
        );
        // `\/` is unescaped, other escapes kept, `\\` before the closing slash.
        assert_eq!(one(r"o:/1\/1 \b\\/").0, r"1/1 \b\\");
        assert!(!one(r#"o:"/a/""#).2);
        assert_eq!(
            toks(r"(name:/a b/)"),
            vec![
                Tok::LParen,
                Tok::Term {
                    key: "name".into(),
                    key_span: Span::new(1, 5),
                    op: Op::Colon,
                    op_span: Span::new(5, 6),
                    value: "a b".into(),
                    value_span: Span::new(6, 11),
                    regex: true,
                },
                Tok::RParen,
            ]
        );
    }

    #[test]
    fn regex_errors() {
        let e = tokenize(r"t:elf o:/abc\/").unwrap_err();
        assert_eq!((e.offset, e.len), (8, 6), "{e}");
        let e = tokenize(r"o:/tap/gi").unwrap_err();
        assert_eq!((e.offset, e.len), (7, 2), "{e}");
    }

    #[test]
    fn unique_shortcuts() {
        assert_eq!(
            toks("bolt ++ @@"),
            vec![
                Tok::Word("bolt".into()),
                Tok::Unique(Unique::Prints),
                Tok::Unique(Unique::Art)
            ]
        );
        assert_eq!(toks("(++)")[1], Tok::Unique(Unique::Prints));
        // Only standalone.
        assert_eq!(toks("a++"), vec![Tok::Word("a++".into())]);
        assert_eq!(toks("+++"), vec![Tok::Word("+++".into())]);
    }
}
