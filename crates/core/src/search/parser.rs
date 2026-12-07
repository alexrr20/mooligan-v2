//! Recursive-descent parser: tokens → [`Expr`].
//!
//! Grammar (implicit AND binds tighter than OR, like Scryfall):
//! ```text
//! query   := or EOF
//! or      := and ( "or" and )*
//! and     := unary ( ["and"] unary )*
//! unary   := "-" unary | primary
//! primary := "(" or ")" | word | "!"name | key op value
//! ```

use super::ast::*;
use super::lexer::{Span, Tok, Token, tokenize};
use crate::model::{color, format, text};

/// A query that couldn't be parsed. `offset..offset + len` is the byte range
/// in the query to underline; `len` may be 0 to mark an insertion point
/// (e.g. a missing value at the end of `cmc>=`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message} (at offset {offset})")]
pub struct ParseError {
    pub message: String,
    pub offset: usize,
    pub len: usize,
}

impl ParseError {
    pub(crate) fn new(message: impl Into<String>, offset: usize, len: usize) -> Self {
        Self {
            message: message.into(),
            offset,
            len,
        }
    }

    fn at(message: impl Into<String>, span: Span) -> Self {
        Self::new(message, span.start, span.end - span.start)
    }
}

/// Parse a query into an expression tree.
pub fn parse(query: &str) -> Result<Expr, ParseError> {
    let toks = tokenize(query)?;
    let mut p = Parser {
        toks,
        i: 0,
        end: query.len(),
    };
    if p.toks.is_empty() {
        return Err(ParseError::new("empty query", 0, 0));
    }
    let expr = p.or()?;
    if let Some(t) = p.peek() {
        // `or` only returns early at `)` or EOF.
        return Err(ParseError::at("unmatched ')'", t.span));
    }
    Ok(expr)
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.i)
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.toks.get(self.i).cloned();
        self.i += 1;
        t
    }

    /// Span of the next token, or an empty span at end of input.
    fn here(&self) -> Span {
        self.peek()
            .map_or(Span::new(self.end, self.end), |t| t.span)
    }

    fn or(&mut self) -> Result<Expr, ParseError> {
        let mut items = vec![self.and()?];
        while let Some(Token { tok: Tok::Or, .. }) = self.peek() {
            self.i += 1;
            items.push(self.and()?);
        }
        Ok(if items.len() == 1 {
            items.pop().unwrap()
        } else {
            Expr::Or(items)
        })
    }

    fn and(&mut self) -> Result<Expr, ParseError> {
        let mut items = Vec::new();
        loop {
            match self.peek().map(|t| &t.tok) {
                None | Some(Tok::RParen | Tok::Or) => break,
                Some(Tok::And) => {
                    if items.is_empty() {
                        return Err(ParseError::at(
                            "expected a search term before 'and'",
                            self.here(),
                        ));
                    }
                    self.i += 1;
                    if matches!(
                        self.peek().map(|t| &t.tok),
                        None | Some(Tok::RParen | Tok::Or | Tok::And)
                    ) {
                        return Err(ParseError::at(
                            "expected a search term after 'and'",
                            self.here(),
                        ));
                    }
                }
                Some(_) => items.push(self.unary()?),
            }
        }
        match items.len() {
            0 => {
                let what = match self.peek().map(|t| &t.tok) {
                    Some(Tok::Or) => "expected a search term before 'or'",
                    Some(Tok::RParen) => "expected a search term before ')'",
                    _ => "expected a search term",
                };
                Err(ParseError::at(what, self.here()))
            }
            1 => Ok(items.pop().unwrap()),
            _ => Ok(Expr::And(items)),
        }
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        if let Some(Token { tok: Tok::Neg, .. }) = self.peek() {
            self.i += 1;
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        let here = self.here();
        let Some(tok) = self.next() else {
            return Err(ParseError::at("expected a search term", here));
        };
        match tok.tok {
            Tok::LParen => {
                if let Some(Token {
                    tok: Tok::RParen,
                    span,
                }) = self.peek()
                {
                    return Err(ParseError::at(
                        "empty parentheses",
                        Span::new(tok.span.start, span.end),
                    ));
                }
                let inner = self.or()?;
                match self.next() {
                    Some(Token {
                        tok: Tok::RParen, ..
                    }) => Ok(inner),
                    _ => Err(ParseError::at("unclosed parenthesis", tok.span)),
                }
            }
            Tok::RParen => Err(ParseError::at("unmatched ')'", tok.span)),
            Tok::Or | Tok::And => Err(ParseError::at("expected a search term", tok.span)),
            Tok::Neg => unreachable!("handled in unary"),
            // Folding may empty a value made only of combining marks.
            Tok::Word(w) => match text::fold(&w) {
                w if w.is_empty() => Err(ParseError::at("empty phrase", tok.span)),
                w => Ok(Expr::Filter(Filter::Name(w))),
            },
            Tok::Exact(w) => match text::fold(&w) {
                w if w.is_empty() => Err(ParseError::at("empty card name", tok.span)),
                w => Ok(Expr::Filter(Filter::ExactName(w))),
            },
            Tok::Term {
                key,
                key_span,
                op,
                op_span,
                value,
                value_span,
            } => {
                let term = Term {
                    key: &key,
                    key_span,
                    op,
                    op_span,
                    value: &value,
                    value_span,
                };
                term.expr()
            }
        }
    }
}

struct Term<'a> {
    key: &'a str,
    key_span: Span,
    op: Op,
    op_span: Span,
    value: &'a str,
    value_span: Span,
}

impl Term<'_> {
    fn expr(&self) -> Result<Expr, ParseError> {
        if self.value.is_empty() {
            return Err(ParseError::at("empty value", self.value_span));
        }
        let key = self.key.to_ascii_lowercase();
        let f = match key.as_str() {
            "name" => {
                self.equality_only()?;
                match text::fold(self.value) {
                    v if v.is_empty() => {
                        return Err(ParseError::at("empty value", self.value_span));
                    }
                    v => Filter::Name(v),
                }
            }
            "t" | "type" => self.text(TextField::Type)?,
            "o" | "oracle" => self.text(TextField::Oracle)?,
            "a" | "artist" => self.text(TextField::Artist)?,
            "kw" | "keyword" => {
                self.equality_only()?;
                Filter::Keyword(self.value.to_string())
            }
            "c" | "color" => self.color(ColorField::Colors)?,
            "id" | "identity" | "ci" => self.color(ColorField::Identity)?,
            "cmc" | "mv" | "manavalue" => self.number(NumField::Cmc)?,
            "pow" | "power" => self.number(NumField::Power)?,
            "tou" | "toughness" => self.number(NumField::Toughness)?,
            "loy" | "loyalty" => self.number(NumField::Loyalty)?,
            "def" | "defense" => self.number(NumField::Defense)?,
            "usd" => self.number(NumField::Usd)?,
            "eur" => self.number(NumField::Eur)?,
            "tix" => self.number(NumField::Tix)?,
            "year" => {
                let value = self
                    .value
                    .parse::<i32>()
                    .ok()
                    .filter(|y| (0..=9998).contains(y))
                    .ok_or_else(|| ParseError::at("expected a year like 2020", self.value_span))?;
                Filter::Year { op: self.op, value }
            }
            "r" | "rarity" => self.rarity()?,
            "s" | "set" | "e" | "edition" => {
                self.equality_only()?;
                Filter::Set(self.value.to_lowercase())
            }
            "cn" | "number" => {
                if !matches!(self.op, Op::Colon | Op::Eq | Op::Ne)
                    && self.value.parse::<i64>().is_err()
                {
                    return Err(ParseError::at(
                        "collector number comparisons need a whole number",
                        self.value_span,
                    ));
                }
                Filter::CollectorNumber {
                    op: self.op,
                    value: self.value.to_string(),
                }
            }
            "lang" | "language" => {
                self.equality_only()?;
                Filter::Lang(self.value.to_lowercase())
            }
            "f" | "format" | "legal" => self.format(Legality::Legal)?,
            "banned" => self.format(Legality::Banned)?,
            "restricted" => self.format(Legality::Restricted)?,
            "is" => Filter::Is(self.is_flag()?),
            "not" => {
                let flag = Expr::Filter(Filter::Is(self.is_flag()?));
                return Ok(Expr::Not(Box::new(flag)));
            }
            "include" => {
                self.equality_only()?;
                if !self.value.eq_ignore_ascii_case("extras") {
                    return Err(ParseError::at("expected include:extras", self.value_span));
                }
                Filter::IncludeExtras
            }
            _ => {
                return Err(ParseError::at(
                    format!("unknown keyword '{}'", self.key),
                    self.key_span,
                ));
            }
        };
        Ok(Expr::Filter(f))
    }

    fn equality_only(&self) -> Result<(), ParseError> {
        if matches!(self.op, Op::Colon | Op::Eq) {
            Ok(())
        } else {
            Err(ParseError::at(
                format!(
                    "'{}' doesn't support '{}', use ':'",
                    self.key,
                    self.op.as_str()
                ),
                self.op_span,
            ))
        }
    }

    fn text(&self, field: TextField) -> Result<Filter, ParseError> {
        self.equality_only()?;
        Ok(Filter::Text {
            field,
            value: self.value.to_string(),
        })
    }

    fn number(&self, field: NumField) -> Result<Filter, ParseError> {
        let value = self
            .value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| ParseError::at("expected a number", self.value_span))?;
        Ok(Filter::Number {
            field,
            op: self.op,
            value,
        })
    }

    fn color(&self, field: ColorField) -> Result<Filter, ParseError> {
        let value = parse_color(self.value).ok_or_else(|| {
            ParseError::at(format!("unknown color '{}'", self.value), self.value_span)
        })?;
        if value == ColorValue::Multicolor
            && !matches!(self.op, Op::Colon | Op::Eq | Op::Ne | Op::Ge)
        {
            return Err(ParseError::at(
                format!("'multicolor' doesn't support '{}'", self.op.as_str()),
                self.op_span,
            ));
        }
        Ok(Filter::Color {
            field,
            op: self.op,
            value,
        })
    }

    fn rarity(&self) -> Result<Filter, ParseError> {
        let value = match self.value.to_ascii_lowercase().as_str() {
            "c" | "common" => Rarity::Common,
            "u" | "uncommon" => Rarity::Uncommon,
            "r" | "rare" => Rarity::Rare,
            "m" | "mythic" => Rarity::Mythic,
            "s" | "special" => Rarity::Special,
            "b" | "bonus" => Rarity::Bonus,
            _ => {
                return Err(ParseError::at(
                    format!("unknown rarity '{}'", self.value),
                    self.value_span,
                ));
            }
        };
        if value.rank().is_none() && !matches!(self.op, Op::Colon | Op::Eq | Op::Ne) {
            return Err(ParseError::at(
                format!("'{}' can only be compared with ':' or '!='", value.as_str()),
                self.op_span,
            ));
        }
        Ok(Filter::Rarity { op: self.op, value })
    }

    fn format(&self, legality: Legality) -> Result<Filter, ParseError> {
        self.equality_only()?;
        let key = match self.value.to_ascii_lowercase().as_str() {
            "edh" => "commander",
            "pdh" => "paupercommander",
            _ => self.value,
        };
        let format = format::bit(key).ok_or_else(|| {
            ParseError::at(format!("unknown format '{}'", self.value), self.value_span)
        })?;
        Ok(Filter::Format { legality, format })
    }

    fn is_flag(&self) -> Result<IsFlag, ParseError> {
        self.equality_only()?;
        Ok(match self.value.to_ascii_lowercase().as_str() {
            "dfc" | "doublefaced" => IsFlag::Dfc,
            "mdfc" => IsFlag::Mdfc,
            "tdfc" | "transform" => IsFlag::Transform,
            "meld" => IsFlag::Meld,
            "split" => IsFlag::Split,
            "flip" => IsFlag::Flip,
            "adventure" => IsFlag::Adventure,
            "commander" => IsFlag::Commander,
            "digital" => IsFlag::Digital,
            "permanent" => IsFlag::Permanent,
            "vanilla" => IsFlag::Vanilla,
            _ => {
                return Err(ParseError::at(
                    format!("unsupported '{}:' value '{}'", self.key, self.value),
                    self.value_span,
                ));
            }
        })
    }
}

fn parse_color(value: &str) -> Option<ColorValue> {
    use color::{B, G, R, U, W};
    let lower = value.to_ascii_lowercase();
    let mask = match lower.as_str() {
        "c" | "colorless" => 0,
        "m" | "multicolor" | "multicolored" => return Some(ColorValue::Multicolor),
        "white" => W,
        "blue" => U,
        "black" => B,
        "red" => R,
        "green" => G,
        // Guilds.
        "azorius" => W | U,
        "dimir" => U | B,
        "rakdos" => B | R,
        "gruul" => R | G,
        "selesnya" => G | W,
        "orzhov" => W | B,
        "izzet" => U | R,
        "golgari" => B | G,
        "boros" => R | W,
        "simic" => G | U,
        // Shards.
        "bant" => G | W | U,
        "esper" => W | U | B,
        "grixis" => U | B | R,
        "jund" => B | R | G,
        "naya" => R | G | W,
        // Wedges.
        "abzan" => W | B | G,
        "jeskai" => U | R | W,
        "sultai" => B | G | U,
        "mardu" => R | W | B,
        "temur" => G | U | R,
        // Strixhaven colleges.
        "silverquill" => W | B,
        "prismari" => U | R,
        "witherbloom" => B | G,
        "lorehold" => R | W,
        "quandrix" => G | U,
        letters => {
            let mut mask = 0;
            for ch in letters.chars() {
                mask |= match ch {
                    'w' => W,
                    'u' => U,
                    'b' => B,
                    'r' => R,
                    'g' => G,
                    _ => return None,
                };
            }
            mask
        }
    };
    Some(ColorValue::Mask(mask))
}
