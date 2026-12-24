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
    let mut toks = tokenize(query)?;
    dangling_operators_as_words(&mut toks, query);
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

/// `and` / `or` with no term on one side (`rin and`, `or a`, `(a or)`)
/// is read as a name word instead of an operator. Lots of card names
/// contain "and" (Rin and Seri, Order and Chaos), and a query typed one
/// word at a time (as-you-type search) passes through `rin and` on the way
/// to `rin and seri`; an error there is just noise. Left to right, so in
/// `a or or b` the second `or` (whose left side is an operator) is the word.
pub(super) fn dangling_operators_as_words(toks: &mut [Token], query: &str) {
    for i in 0..toks.len() {
        if !matches!(toks[i].tok, Tok::And | Tok::Or) {
            continue;
        }
        let no_left =
            i == 0 || matches!(toks[i - 1].tok, Tok::LParen | Tok::Neg | Tok::And | Tok::Or);
        let no_right = toks.get(i + 1).is_none_or(|t| matches!(t.tok, Tok::RParen));
        if no_left || no_right {
            let span = toks[i].span;
            toks[i].tok = Tok::Word(query[span.start..span.end].to_string());
        }
    }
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
        // First bare word that had no letters or digits (e.g. the `//` in
        // `fire // ice`). Such words are skipped, since names are matched on
        // letters and digits only; they're an error only if nothing else is left.
        let mut skipped: Option<Span> = None;
        loop {
            match self.peek().map(|t| &t.tok) {
                Some(Tok::Word(w)) if text::fold(w).is_empty() => {
                    skipped.get_or_insert(self.here());
                    self.i += 1;
                }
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
            0 if skipped.is_some() => Err(ParseError::at("empty phrase", skipped.unwrap())),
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
            Tok::Unique(u) => Ok(Expr::Filter(Filter::Option(QueryOption::Unique(u)))),
            Tok::Term {
                key,
                key_span,
                op,
                op_span,
                value,
                value_span,
                regex,
            } => {
                let term = Term {
                    key: &key,
                    key_span,
                    op,
                    op_span,
                    value: &value,
                    value_span,
                    regex,
                };
                term.expr()
            }
        }
    }
}

/// A search keyword, with its aliases resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    Name,
    Text(TextField),
    Keyword,
    Watermark,
    Has,
    Color(ColorField),
    Produces,
    Mana,
    Devotion,
    Num(NumField),
    Year,
    Date,
    Rarity,
    Set,
    Block,
    Group,
    SetType,
    In,
    New,
    CollectorNumber,
    Format(Legality),
    Lang,
    Border,
    Frame,
    Stamp,
    Game,
    Is,
    Not,
    Include,
    Unique,
    Display,
    Order,
    Prefer,
    Direction,
    Cheapest,
    /// Scryfall Tagger tags (`art:`, `otag:`, …): not in the bulk data.
    Tagger,
    /// `cube:`: cube lists aren't in the bulk data.
    Cube,
}

/// Keyword (lowercase) → [`Key`].
fn key(name: &str) -> Option<Key> {
    use NumField as N;
    Some(match name {
        "name" => Key::Name,
        "t" | "type" => Key::Text(TextField::Type),
        "o" | "oracle" => Key::Text(TextField::Oracle),
        "fo" | "fulloracle" => Key::Text(TextField::FullOracle),
        "ft" | "flavor" => Key::Text(TextField::Flavor),
        "a" | "artist" => Key::Text(TextField::Artist),
        "kw" | "keyword" => Key::Keyword,
        "wm" | "watermark" => Key::Watermark,
        "has" => Key::Has,
        "c" | "color" => Key::Color(ColorField::Colors),
        "id" | "identity" | "ci" => Key::Color(ColorField::Identity),
        "produces" => Key::Produces,
        "m" | "mana" => Key::Mana,
        "devotion" => Key::Devotion,
        "cmc" | "mv" | "manavalue" => Key::Num(N::Cmc),
        "pow" | "power" => Key::Num(N::Power),
        "tou" | "toughness" => Key::Num(N::Toughness),
        "pt" | "powtou" => Key::Num(N::PowTou),
        "loy" | "loyalty" => Key::Num(N::Loyalty),
        "def" | "defense" => Key::Num(N::Defense),
        "usd" => Key::Num(N::Usd),
        "eur" => Key::Num(N::Eur),
        "tix" => Key::Num(N::Tix),
        "edhrec" | "edhrecrank" => Key::Num(N::EdhrecRank),
        "artists" => Key::Num(N::Artists),
        "illustrations" => Key::Num(N::Illustrations),
        "prints" => Key::Num(N::Prints),
        "paperprints" => Key::Num(N::PaperPrints),
        "sets" => Key::Num(N::Sets),
        "papersets" => Key::Num(N::PaperSets),
        "year" => Key::Year,
        "date" => Key::Date,
        "r" | "rarity" => Key::Rarity,
        "s" | "e" | "set" | "edition" => Key::Set,
        "b" | "block" => Key::Block,
        "g" | "group" => Key::Group,
        "st" => Key::SetType,
        "in" => Key::In,
        "new" => Key::New,
        "cn" | "number" => Key::CollectorNumber,
        "f" | "format" | "legal" => Key::Format(Legality::Legal),
        "banned" => Key::Format(Legality::Banned),
        "restricted" => Key::Format(Legality::Restricted),
        "lang" | "language" => Key::Lang,
        "border" => Key::Border,
        "frame" => Key::Frame,
        "stamp" => Key::Stamp,
        "game" => Key::Game,
        "is" => Key::Is,
        "not" => Key::Not,
        "include" => Key::Include,
        "unique" => Key::Unique,
        "display" => Key::Display,
        "order" | "sort" => Key::Order,
        "prefer" => Key::Prefer,
        "direction" => Key::Direction,
        "cheapest" => Key::Cheapest,
        "art" | "atag" | "arttag" | "function" | "otag" | "oracletag" => Key::Tagger,
        "cube" => Key::Cube,
        _ => return None,
    })
}

/// Card stats that can be compared with each other (`pow>tou`).
fn stat_field(name: &str) -> Option<NumField> {
    match key(&name.to_ascii_lowercase())? {
        Key::Num(
            f @ (NumField::Cmc
            | NumField::Power
            | NumField::Toughness
            | NumField::PowTou
            | NumField::Loyalty
            | NumField::Defense),
        ) => Some(f),
        _ => None,
    }
}

/// Lowercase without spaces, underscores and hyphens: `"Judge_Gift"` →
/// `"judgegift"`, `"chinese simplified"` → `"chinesesimplified"`.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect()
}

struct Term<'a> {
    key: &'a str,
    key_span: Span,
    op: Op,
    op_span: Span,
    value: &'a str,
    value_span: Span,
    regex: bool,
}

impl Term<'_> {
    fn expr(&self) -> Result<Expr, ParseError> {
        let Some(key) = key(&self.key.to_ascii_lowercase()) else {
            return Err(ParseError::at(
                format!("unknown keyword '{}'", self.key),
                self.key_span,
            ));
        };
        match key {
            Key::Tagger => {
                return Err(ParseError::at(
                    format!(
                        "'{}:' searches Scryfall Tagger tags, which aren't part of Scryfall's \
                         bulk data, so they can't be searched offline",
                        self.key
                    ),
                    self.key_span,
                ));
            }
            Key::Cube => {
                return Err(ParseError::at(
                    "'cube:' searches Scryfall's cube lists, which aren't part of Scryfall's \
                     bulk data, so they can't be searched offline",
                    self.key_span,
                ));
            }
            _ => {}
        }
        if self.regex {
            return self.regex(key);
        }
        if self.value.is_empty() {
            return Err(ParseError::at("empty value", self.value_span));
        }
        let lower = self.value.to_lowercase();
        let f = match key {
            Key::Name => {
                self.equality_only()?;
                match text::fold(self.value) {
                    v if v.is_empty() => {
                        return Err(ParseError::at("empty value", self.value_span));
                    }
                    v => Filter::Name(v),
                }
            }
            Key::Text(field) => {
                self.equality_only()?;
                Filter::Text {
                    field,
                    value: self.value.to_string(),
                }
            }
            Key::Keyword => {
                self.equality_only()?;
                Filter::Keyword(self.value.to_string())
            }
            Key::Watermark => {
                self.equality_only()?;
                Filter::Watermark(lower)
            }
            Key::Has => {
                self.equality_only()?;
                Filter::Has(match squash(self.value).as_str() {
                    "indicator" | "colorindicator" => HasFlag::Indicator,
                    "watermark" | "wm" => HasFlag::Watermark,
                    _ => return Err(self.bad_value("expected has:indicator or has:watermark")),
                })
            }
            Key::Color(field) => self.color(field)?,
            Key::Produces => self.produces()?,
            Key::Mana => Filter::Mana {
                op: self.op,
                cost: self.mana_cost()?,
            },
            Key::Devotion => self.devotion()?,
            Key::Num(field) => return self.number(field),
            Key::Year => {
                let value = self
                    .value
                    .parse::<i32>()
                    .ok()
                    .filter(|y| (0..=9998).contains(y))
                    .ok_or_else(|| self.bad_value("expected a year like 2020"))?;
                Filter::Year { op: self.op, value }
            }
            Key::Date => Filter::Date {
                op: self.op,
                value: self.date()?,
            },
            Key::Rarity => Filter::Rarity {
                op: self.op,
                value: self.rarity()?,
            },
            Key::Set => Filter::Set(self.set_code()?),
            Key::Block => Filter::Block(self.set_code()?),
            Key::Group => Filter::Group(self.set_code()?),
            Key::SetType => {
                self.equality_only()?;
                Filter::SetType(set_type(self.value).ok_or_else(|| {
                    self.bad_value(format!(
                        "unknown set type '{}'; expected one of: {}",
                        self.value,
                        SET_TYPES.join(", ")
                    ))
                })?)
            }
            Key::In => Filter::In(self.in_value()?),
            Key::New => {
                self.equality_only()?;
                Filter::New(match lower.as_str() {
                    "rarity" => NewField::Rarity,
                    "art" => NewField::Art,
                    "artist" => NewField::Artist,
                    "flavor" => NewField::Flavor,
                    "frame" => NewField::Frame,
                    "language" | "lang" => NewField::Language,
                    _ => {
                        return Err(self.bad_value(
                            "expected new:rarity, new:art, new:artist, new:flavor, new:frame \
                             or new:language",
                        ));
                    }
                })
            }
            Key::CollectorNumber => {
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
            Key::Format(legality) => self.format(legality)?,
            Key::Lang => {
                self.equality_only()?;
                if lower == "any" {
                    Filter::Lang(LangValue::Any)
                } else {
                    Filter::Lang(LangValue::Code(
                        language(self.value)
                            .ok_or_else(|| {
                                self.bad_value(format!("unknown language '{}'", self.value))
                            })?
                            .to_string(),
                    ))
                }
            }
            Key::Border => {
                self.equality_only()?;
                match lower.as_str() {
                    "black" | "white" | "silver" | "borderless" | "gold" | "yellow" => {
                        Filter::Border(lower)
                    }
                    _ => {
                        return Err(self.bad_value(
                            "expected border:black, white, silver, borderless, gold or yellow",
                        ));
                    }
                }
            }
            Key::Frame => {
                self.equality_only()?;
                let squashed = squash(self.value);
                Filter::Frame(match squashed.as_str() {
                    "1993" | "1997" | "2003" | "2015" | "future" => FrameValue::Edition(squashed),
                    v if FRAME_EFFECTS.contains(&v) => FrameValue::Effect(squashed),
                    _ => {
                        return Err(self.bad_value(format!(
                            "unknown frame '{}'; expected 1993, 1997, 2003, 2015, future or a \
                             frame effect like legendary, showcase, extendedart",
                            self.value
                        )));
                    }
                })
            }
            Key::Stamp => {
                self.equality_only()?;
                match lower.as_str() {
                    "oval" | "acorn" | "triangle" | "arena" | "circle" | "heart" => {
                        Filter::Stamp(lower)
                    }
                    _ => {
                        return Err(self.bad_value(
                            "expected stamp:oval, acorn, triangle, arena, circle or heart",
                        ));
                    }
                }
            }
            Key::Game => {
                self.equality_only()?;
                Filter::Game(
                    game(&lower)
                        .ok_or_else(|| self.bad_value("expected game:paper, mtgo or arena"))?,
                )
            }
            Key::Is => Filter::Is(self.is_flag()?),
            Key::Not => {
                let flag = Expr::Filter(Filter::Is(self.is_flag()?));
                return Ok(Expr::Not(Box::new(flag)));
            }
            Key::Include => {
                self.equality_only()?;
                if lower != "extras" {
                    return Err(self.bad_value("expected include:extras"));
                }
                Filter::IncludeExtras
            }
            Key::Unique => Filter::Option(QueryOption::Unique(self.option(
                &lower,
                "unique:cards, unique:prints or unique:art",
                |v| match v {
                    "cards" => Some(Unique::Cards),
                    "prints" => Some(Unique::Prints),
                    "art" => Some(Unique::Art),
                    _ => None,
                },
            )?)),
            Key::Display => Filter::Option(QueryOption::Display(self.option(
                &lower,
                "display:grid, checklist, full or text",
                |v| match v {
                    "grid" => Some(DisplayMode::Grid),
                    "checklist" => Some(DisplayMode::Checklist),
                    "full" => Some(DisplayMode::Full),
                    "text" => Some(DisplayMode::Text),
                    _ => None,
                },
            )?)),
            Key::Order => Filter::Option(QueryOption::Order(self.option(
                &lower,
                "order:artist, cmc, power, toughness, set, name, usd, tix, eur, rarity, color, \
                 released, spoiled, edhrec, penny, review or imageupdated",
                order_key,
            )?)),
            Key::Prefer => Filter::Option(QueryOption::Prefer(self.option(
                &lower,
                "prefer:oldest, newest, usd-low, usd-high, eur-low, eur-high, tix-low, \
                 tix-high, promo, default, atypical, universesbeyond (ub) or \
                 notuniversesbeyond (notub)",
                prefer,
            )?)),
            Key::Direction => Filter::Option(QueryOption::Direction(self.option(
                &lower,
                "direction:asc or direction:desc",
                |v| match v {
                    "asc" | "ascending" => Some(Direction::Asc),
                    "desc" | "descending" => Some(Direction::Desc),
                    _ => None,
                },
            )?)),
            Key::Cheapest => Filter::Option(QueryOption::Cheapest(self.option(
                &lower,
                "cheapest:usd, cheapest:eur or cheapest:tix",
                currency,
            )?)),
            Key::Tagger | Key::Cube => unreachable!("handled above"),
        };
        Ok(Expr::Filter(f))
    }

    fn bad_value(&self, message: impl Into<String>) -> ParseError {
        ParseError::at(message, self.value_span)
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

    fn regex(&self, key: Key) -> Result<Expr, ParseError> {
        let field = match key {
            Key::Name => RegexField::Name,
            Key::Text(TextField::Type) => RegexField::Type,
            Key::Text(TextField::Oracle) => RegexField::Oracle,
            Key::Text(TextField::FullOracle) => RegexField::FullOracle,
            Key::Text(TextField::Flavor) => RegexField::Flavor,
            _ => {
                return Err(self.bad_value(format!(
                    "'{}:' doesn't support regular expressions; only name:, t:, o:, fo: and \
                     ft: do (use quotes for a phrase)",
                    self.key
                )));
            }
        };
        self.equality_only()?;
        super::regex::build(self.value, None).map_err(|e| self.bad_value(e))?;
        Ok(Expr::Filter(Filter::Regex {
            field,
            pattern: self.value.to_string(),
        }))
    }

    fn number(&self, field: NumField) -> Result<Expr, ParseError> {
        if field == NumField::Cmc {
            let even = match self.value.to_ascii_lowercase().as_str() {
                "even" => Some(true),
                "odd" => Some(false),
                _ => None,
            };
            if let Some(even) = even {
                let f = Expr::Filter(Filter::ManaValueEven(even));
                return match self.op {
                    Op::Colon | Op::Eq => Ok(f),
                    Op::Ne => Ok(Expr::Not(Box::new(f))),
                    op => Err(ParseError::at(
                        format!("'{}' can't be compared with '{}'", self.value, op.as_str()),
                        self.op_span,
                    )),
                };
            }
        }
        if let Ok(value) = self.value.parse::<f64>() {
            if !value.is_finite() {
                return Err(self.bad_value("expected a number"));
            }
            return Ok(Expr::Filter(Filter::Number {
                field,
                op: self.op,
                value,
            }));
        }
        let left_is_stat = stat_field(self.key).is_some();
        match stat_field(self.value) {
            Some(right) if left_is_stat => Ok(Expr::Filter(Filter::CompareFields {
                left: field,
                op: self.op,
                right,
            })),
            _ if left_is_stat => {
                Err(self
                    .bad_value("expected a number or another field (mv, pow, tou, pt, loy, def)"))
            }
            _ => Err(self.bad_value("expected a number")),
        }
    }

    fn color(&self, field: ColorField) -> Result<Filter, ParseError> {
        let value = parse_color(self.value).ok_or_else(|| {
            self.bad_value(format!(
                "unknown color '{}': use color letters (wubrg), names (blue, azorius, \
                 esper, …), c (colorless), m (multicolor) or a number",
                self.value
            ))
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

    /// `produces:` — like colors, but `c` is colorless mana (`{C}`).
    fn produces(&self) -> Result<Filter, ParseError> {
        let lower = self.value.to_lowercase();
        let mask = match lower.as_str() {
            "c" | "colorless" => Some(color::C),
            v if v.chars().all(|c| "wubrgc".contains(c)) => Some(v.chars().fold(0, |m, c| {
                m | if c == 'c' {
                    color::C
                } else {
                    color::from_letters([c.to_string().as_str()])
                }
            })),
            _ => match parse_color(&lower) {
                Some(ColorValue::Mask(m)) if !lower.chars().all(|c| c.is_ascii_digit()) => Some(m),
                _ => None,
            },
        };
        let mask = mask.ok_or_else(|| {
            self.bad_value(format!(
                "unknown mana '{}': use color letters, with c for colorless (produces:wuc)",
                self.value
            ))
        })?;
        Ok(Filter::Produces {
            op: self.op,
            value: ColorValue::Mask(mask),
        })
    }

    fn mana_cost(&self) -> Result<ManaQuery, ParseError> {
        crate::mana::ManaCost::parse_query(self.value).map_err(|e| self.bad_value(e))
    }

    fn devotion(&self) -> Result<Filter, ParseError> {
        let cost = self.mana_cost()?;
        let devotional = |s: &str| {
            let parts: Vec<&str> = s.split('/').collect();
            let color = |p: &str| matches!(p, "W" | "U" | "B" | "R" | "G");
            match parts.as_slice() {
                [c] => color(c),
                [a, b] => color(a) && color(b),
                _ => false,
            }
        };
        if cost.generic > 0 || !cost.symbols.keys().all(|s| devotional(s)) {
            return Err(self.bad_value(
                "devotion counts colored mana symbols: use one color ({R}{R}, rr) or a \
                 two-color hybrid ({u/b}{u/b})",
            ));
        }
        Ok(Filter::Devotion { op: self.op, cost })
    }

    fn date(&self) -> Result<DateValue, ParseError> {
        let v = self.value.to_ascii_lowercase();
        if v == "now" || v == "today" {
            return Ok(DateValue::Today);
        }
        let b = v.as_bytes();
        let is_date = b.len() == 10
            && b[4] == b'-'
            && b[7] == b'-'
            && b.iter()
                .enumerate()
                .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
        if is_date {
            let month: u32 = v[5..7].parse().unwrap_or(0);
            let day: u32 = v[8..10].parse().unwrap_or(0);
            if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                return Err(self.bad_value(format!("invalid date '{}'", self.value)));
            }
            return Ok(DateValue::Date(v));
        }
        if !v.is_empty()
            && v.len() <= 8
            && v.chars().all(|c| c.is_ascii_alphanumeric())
            && !v.chars().all(|c| c.is_ascii_digit())
        {
            return Ok(DateValue::Set(v));
        }
        Err(self.bad_value("expected a date like 2015-08-18, a set code (date>ori) or now/today"))
    }

    fn rarity(&self) -> Result<Rarity, ParseError> {
        let value = rarity(&self.value.to_ascii_lowercase(), true).ok_or_else(|| {
            self.bad_value(format!(
                "unknown rarity '{}': expected common, uncommon, rare, mythic, special or bonus",
                self.value
            ))
        })?;
        if value.rank().is_none() && !matches!(self.op, Op::Colon | Op::Eq | Op::Ne) {
            return Err(ParseError::at(
                format!("'{}' can only be compared with ':' or '!='", value.as_str()),
                self.op_span,
            ));
        }
        Ok(value)
    }

    fn set_code(&self) -> Result<String, ParseError> {
        self.equality_only()?;
        let v = self.value.to_lowercase();
        if v.chars().all(|c| c.is_ascii_alphanumeric()) {
            Ok(v)
        } else {
            Err(self.bad_value(format!("'{}' isn't a set code", self.value)))
        }
    }

    /// `in:` — rarity, game, language, set type, else a set code. See
    /// [`in_value`].
    fn in_value(&self) -> Result<InValue, ParseError> {
        self.equality_only()?;
        if squash(self.value) == "booster" {
            return Ok(InValue::Booster);
        }
        in_value(self.value).ok_or_else(|| {
            self.bad_value(format!(
                "'{}' isn't a set code, rarity, game, language or set type",
                self.value
            ))
        })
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

    fn option<T>(
        &self,
        lower: &str,
        expected: &str,
        lookup: impl Fn(&str) -> Option<T>,
    ) -> Result<T, ParseError> {
        self.equality_only()?;
        lookup(lower).ok_or_else(|| {
            self.bad_value(format!(
                "unknown '{}:' value '{}'; expected {expected}",
                self.key, self.value
            ))
        })
    }

    fn is_flag(&self) -> Result<IsFlag, ParseError> {
        self.equality_only()?;
        is_flag(self.value).ok_or_else(|| {
            self.bad_value(format!(
                "unknown '{}:' value '{}'",
                self.key.to_ascii_lowercase(),
                self.value
            ))
        })
    }
}

fn rarity(v: &str, letters: bool) -> Option<Rarity> {
    Some(match v {
        "common" => Rarity::Common,
        "uncommon" => Rarity::Uncommon,
        "rare" => Rarity::Rare,
        "mythic" | "mythicrare" => Rarity::Mythic,
        "special" => Rarity::Special,
        "bonus" => Rarity::Bonus,
        "c" if letters => Rarity::Common,
        "u" if letters => Rarity::Uncommon,
        "r" if letters => Rarity::Rare,
        "m" if letters => Rarity::Mythic,
        "s" if letters => Rarity::Special,
        "b" if letters => Rarity::Bonus,
        _ => return None,
    })
}

fn game(v: &str) -> Option<Game> {
    match v {
        "paper" => Some(Game::Paper),
        "mtgo" => Some(Game::Mtgo),
        "arena" => Some(Game::Arena),
        _ => None,
    }
}

fn currency(v: &str) -> Option<Currency> {
    match v {
        "usd" => Some(Currency::Usd),
        "eur" => Some(Currency::Eur),
        "tix" => Some(Currency::Tix),
        _ => None,
    }
}

fn order_key(v: &str) -> Option<OrderKey> {
    use OrderKey as O;
    Some(match v {
        "artist" => O::Artist,
        "cmc" | "mv" | "manavalue" => O::Cmc,
        "power" | "pow" => O::Power,
        "toughness" | "tou" => O::Toughness,
        "set" => O::Set,
        "name" => O::Name,
        "usd" => O::Usd,
        "tix" => O::Tix,
        "eur" => O::Eur,
        "rarity" => O::Rarity,
        "color" => O::Color,
        "released" => O::Released,
        "spoiled" => O::Spoiled,
        "edhrec" => O::Edhrec,
        "penny" => O::Penny,
        "review" => O::Review,
        "imageupdated" => O::ImageUpdated,
        _ => return None,
    })
}

fn prefer(v: &str) -> Option<Prefer> {
    Some(match v {
        "oldest" => Prefer::Oldest,
        "newest" => Prefer::Newest,
        "promo" => Prefer::Promo,
        "default" => Prefer::Default,
        "atypical" => Prefer::Atypical,
        "universesbeyond" | "ub" => Prefer::UniversesBeyond,
        "notuniversesbeyond" | "notub" => Prefer::NotUniversesBeyond,
        _ => {
            let (cur, dir) = v.split_once('-')?;
            let cur = currency(cur)?;
            match dir {
                "low" => Prefer::PriceLow(cur),
                "high" => Prefer::PriceHigh(cur),
                _ => return None,
            }
        }
    })
}

/// Scryfall set types, as stored in `set_type`.
const SET_TYPES: &[&str] = &[
    "core",
    "expansion",
    "masters",
    "alchemy",
    "masterpiece",
    "arsenal",
    "from_the_vault",
    "spellbook",
    "premium_deck",
    "duel_deck",
    "draft_innovation",
    "treasure_chest",
    "commander",
    "planechase",
    "archenemy",
    "vanguard",
    "funny",
    "starter",
    "box",
    "promo",
    "token",
    "memorabilia",
    "minigame",
    "eternal",
];

/// A set type, with or without underscores (`draftinnovation` →
/// `draft_innovation`).
fn set_type(v: &str) -> Option<String> {
    let squashed = squash(v);
    SET_TYPES
        .iter()
        .find(|t| squash(t) == squashed)
        .map(|t| t.to_string())
}

/// Scryfall language codes and the names (squashed, see [`squash`]) and
/// alternative codes that stand for them.
const LANGUAGES: &[(&str, &[&str])] = &[
    ("en", &["english"]),
    ("es", &["spanish", "espanol", "español"]),
    ("fr", &["french", "francais", "français"]),
    ("de", &["german", "deutsch"]),
    ("it", &["italian", "italiano"]),
    (
        "pt",
        &["portuguese", "brazilianportuguese", "portuguesebrazil"],
    ),
    ("ja", &["japanese", "jp"]),
    ("ko", &["korean", "kr"]),
    ("ru", &["russian"]),
    (
        "zhs",
        &[
            "chinesesimplified",
            "simplifiedchinese",
            "chinese",
            "cs",
            "zhhans",
        ],
    ),
    (
        "zht",
        &["chinesetraditional", "traditionalchinese", "ct", "zhhant"],
    ),
    ("he", &["hebrew"]),
    ("la", &["latin"]),
    ("grc", &["ancientgreek", "greek"]),
    ("ar", &["arabic"]),
    ("sa", &["sanskrit"]),
    ("ph", &["phyrexian"]),
    ("qya", &["quenya"]),
];

/// Language code for a code or name (`ja`, `Japanese`, `chinese simplified`).
pub(crate) fn language(v: &str) -> Option<&'static str> {
    let squashed = squash(v);
    LANGUAGES
        .iter()
        .find(|(code, names)| *code == squashed || names.contains(&squashed.as_str()))
        .map(|(code, _)| *code)
}

/// `in:` values are told apart in this order: rarity names (`in:rare`, full
/// words only), games (`paper`, `mtgo`, `arena`), language codes and names
/// (`in:ru`, `in:japanese`), set types (`in:core`, `in:draftinnovation`),
/// and anything else alphanumeric is a set code (`in:m15`, `in:lea`).
fn in_value(v: &str) -> Option<InValue> {
    let lower = v.to_lowercase();
    if let Some(r) = rarity(&lower, false) {
        return Some(InValue::Rarity(r));
    }
    if let Some(g) = game(&lower) {
        return Some(InValue::Game(g));
    }
    if let Some(code) = language(&lower) {
        return Some(InValue::Lang(code.to_string()));
    }
    if let Some(t) = set_type(&lower) {
        return Some(InValue::SetType(t));
    }
    (!lower.is_empty() && lower.chars().all(|c| c.is_ascii_alphanumeric()))
        .then_some(InValue::Set(lower))
}

/// Every `promo_types` value in the catalog (Scryfall's own spelling, which
/// has no underscores).
const PROMO_TYPES: &[&str] = &[
    "alchemy",
    "arenaleague",
    "beginnerbox",
    "boosterfun",
    "boxtopper",
    "brawldeck",
    "bringafriend",
    "bundle",
    "buyabox",
    "chocobotrackfoil",
    "commanderparty",
    "commanderpromo",
    "concept",
    "confettifoil",
    "convention",
    "cosmicfoil",
    "datestamped",
    "dazzlefoil",
    "dossier",
    "doubleexposure",
    "doublerainbow",
    "draculaseries",
    "draftweekend",
    "dragonscalefoil",
    "duels",
    "embossed",
    "event",
    "facetfoil",
    "ffi",
    "ffii",
    "ffiii",
    "ffiv",
    "ffix",
    "ffv",
    "ffvi",
    "ffvii",
    "ffviii",
    "ffx",
    "ffxi",
    "ffxii",
    "ffxiii",
    "ffxiv",
    "ffxv",
    "ffxvi",
    "firstplacefoil",
    "fnm",
    "fracturefoil",
    "galaxyfoil",
    "gameday",
    "giftbox",
    "gilded",
    "gleaminggold",
    "glossy",
    "godzillaseries",
    "halofoil",
    "headliner",
    "imagine",
    "instore",
    "intropack",
    "invisibleink",
    "japanshowcase",
    "jpwalker",
    "judgegift",
    "league",
    "magnified",
    "manafoil",
    "mediainsert",
    "metal",
    "moonlitland",
    "neonink",
    "oilslick",
    "openhouse",
    "planeswalkerdeck",
    "plastic",
    "playerrewards",
    "playpromo",
    "playtest",
    "portrait",
    "poster",
    "premiereshop",
    "prerelease",
    "promopack",
    "rainbowfoil",
    "raisedfoil",
    "ravnicacity",
    "release",
    "resale",
    "ripplefoil",
    "schinesealtart",
    "scroll",
    "serialized",
    "setextension",
    "setpromo",
    "silverfoil",
    "silverscroll",
    "singularityfoil",
    "sldbonus",
    "sourcematerial",
    "stamped",
    "standardshowdown",
    "startercollection",
    "starterdeck",
    "stepandcompleat",
    "storechampionship",
    "surgefoil",
    "textured",
    "themepack",
    "thick",
    "tourney",
    "universesbeyond",
    "upsidedown",
    "upsidedownback",
    "vault",
    "wizardsplaynetwork",
];

/// Every `frame_effects` value in the catalog.
const FRAME_EFFECTS: &[&str] = &[
    "colorshifted",
    "companion",
    "compasslanddfc",
    "convertdfc",
    "devoid",
    "draft",
    "enchantment",
    "etched",
    "extendedart",
    "fandfc",
    "fullart",
    "inverted",
    "legendary",
    "lesson",
    "miracle",
    "mooneldrazidfc",
    "originpwdfc",
    "shatteredglass",
    "showcase",
    "snow",
    "spree",
    "sunmoondfc",
    "surgefoil",
    "tombstone",
    "translucent",
    "upsidedowndfc",
    "waxingandwaningmoondfc",
];

/// `is:` / `not:` value → flag. Named flags win over promo types and frame
/// effects with the same name (`alchemy`, `glossy`, `universesbeyond`,
/// `etched`, `fullart`, `companion`); then promo types (so `surgefoil`, both a
/// promo type and a frame effect, is a promo type); then frame effects.
/// Underscores, hyphens and spaces are ignored (`is:judge_gift`).
fn is_flag(v: &str) -> Option<IsFlag> {
    use IsFlag as I;
    use LandCycle as L;
    let v = squash(v);
    Some(match v.as_str() {
        // Multi-faced.
        "dfc" | "doublefaced" => I::Dfc,
        "mdfc" => I::Mdfc,
        "tdfc" | "transform" => I::Transform,
        "meld" => I::Meld,
        "meldpart" => I::MeldPart,
        "meldresult" => I::MeldResult,
        "split" => I::Split,
        "flip" => I::Flip,
        "adventure" => I::Adventure,
        "leveler" => I::Leveler,
        // Spells, permanents, effects.
        "spell" => I::Spell,
        "permanent" => I::Permanent,
        "historic" => I::Historic,
        "party" => I::Party,
        "outlaw" => I::Outlaw,
        "modal" => I::Modal,
        "vanilla" => I::Vanilla,
        "frenchvanilla" => I::FrenchVanilla,
        "bear" => I::Bear,
        "manland" | "creatureland" => I::Manland,
        "hybrid" => I::Hybrid,
        "phyrexian" => I::Phyrexian,
        "funny" => I::Funny,
        // Formats and commanders.
        "commander" => I::Commander,
        "brawler" => I::Brawler,
        "companion" => I::Companion,
        "duelcommander" => I::DuelCommander,
        "oathbreaker" => I::Oathbreaker,
        "partner" => I::Partner,
        "gamechanger" => I::GameChanger,
        "reserved" => I::Reserved,
        // Printing.
        "full" | "fullart" => I::FullArt,
        "foil" => I::Foil,
        "nonfoil" => I::NonFoil,
        "etched" => I::Etched,
        "glossy" => I::Glossy,
        "hires" => I::Hires,
        "universesbeyond" | "ub" => I::UniversesBeyond,
        "default" => I::Default,
        "atypical" => I::Atypical,
        "new" => I::NewFrame,
        "old" => I::OldFrame,
        "masterpiece" => I::Masterpiece,
        // Games, promos.
        "digital" => I::Digital,
        "alchemy" => I::Alchemy,
        "promo" => I::Promo,
        "spotlight" => I::Spotlight,
        "scryfallpreview" => I::ScryfallPreview,
        "booster" => I::Booster,
        // Reprints.
        "reprint" => I::Reprint,
        "unique" => I::Unique,
        // Lands.
        "bikeland" | "cycleland" | "bicycleland" => I::Land(L::Bikeland),
        "bondland" | "crowdland" | "bbdland" | "battlebondland" => I::Land(L::Bondland),
        "bounceland" | "karoo" => I::Land(L::Bounceland),
        "canopyland" | "canland" => I::Land(L::Canopyland),
        "checkland" => I::Land(L::Checkland),
        "dual" => I::Land(L::Dual),
        "fastland" => I::Land(L::Fastland),
        "fetchland" => I::Land(L::Fetchland),
        "filterland" => I::Land(L::Filterland),
        "gainland" => I::Land(L::Gainland),
        "painland" => I::Land(L::Painland),
        "pathway" => I::Land(L::Pathway),
        "scryland" => I::Land(L::Scryland),
        "surveilland" => I::Land(L::Surveilland),
        "shadowland" | "snarl" => I::Land(L::Shadowland),
        "shockland" => I::Land(L::Shockland),
        "slowland" => I::Land(L::Slowland),
        "storageland" => I::Land(L::Storageland),
        "tangoland" | "battleland" => I::Land(L::Tangoland),
        "tricycleland" | "trikeland" | "triome" => I::Land(L::Triome),
        "triland" => I::Land(L::Triland),
        v if PROMO_TYPES.contains(&v) => I::PromoType(v.to_string()),
        v if FRAME_EFFECTS.contains(&v) => I::FrameEffect(v.to_string()),
        _ => return None,
    })
}

fn parse_color(value: &str) -> Option<ColorValue> {
    use color::{B, G, R, U, W};
    let lower = value.to_ascii_lowercase();
    if !lower.is_empty() && lower.chars().all(|c| c.is_ascii_digit()) {
        return lower.parse().ok().map(ColorValue::Count);
    }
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
        // Four-color nicknames (named for the missing color's opposite).
        "chaos" => U | B | R | G,
        "aggression" => B | R | G | W,
        "altruism" => R | G | W | U,
        "growth" => G | W | U | B,
        "artifice" => W | U | B | R,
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
