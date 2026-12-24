//! Filter controls over a search query, for people who don't know the syntax.
//!
//! The query text is the only state: [`Filters::read`] finds the terms a
//! filter UI can show, and [`Filters::write`] edits just the terms that
//! changed. So the controls always match the query, whether it was typed,
//! clicked together or both, and everything else in it is left alone.
//!
//! Only terms that apply to the whole query are read: in `bolt (c:r or t:elf)`
//! neither `c:r` nor `t:elf` holds for every result. The exception is a group
//! of alternatives for one filter, `(t:instant or t:sorcery)`.

use super::ast::*;
use super::lexer::{Tok, tokenize, tokenize_prefix};
use super::parser::{dangling_operators_as_words, parse};
use crate::model::{Currency, Marketplace, color, format};

/// How a card's colors relate to the chosen ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorMode {
    /// All of these, and maybe others (`c:`).
    #[default]
    Including,
    /// These and no others (`c=`).
    Exactly,
    /// Any of these, but no others (`c<=`).
    AtMost,
    /// Playable in a commander deck of these colors (`id:`).
    Identity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Colors {
    /// [`color`] bits; `0` is colorless.
    pub mask: u8,
    pub mode: ColorMode,
}

/// The comparisons a number filter offers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Bound {
    #[default]
    Exactly,
    AtMost,
    AtLeast,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Amount {
    pub bound: Bound,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: OrderKey,
    /// `None`: the key's usual direction.
    pub direction: Option<Direction>,
}

/// Card types offered as a filter, as written in a query.
pub const CARD_TYPES: [&str; 8] = [
    "creature",
    "instant",
    "sorcery",
    "artifact",
    "enchantment",
    "planeswalker",
    "land",
    "battle",
];

const LEGENDARY: &str = "legendary";

/// What the filter controls show for a query. The default is no filters.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filters {
    pub colors: Option<Colors>,
    /// Any of these [`CARD_TYPES`].
    pub types: Vec<&'static str>,
    pub legendary: bool,
    /// Any other text in the type line, e.g. `elf`; blank for none.
    pub subtype: String,
    /// Rules text; blank for none.
    pub text: String,
    pub mana_value: Option<Amount>,
    /// Any of common, uncommon, rare and mythic.
    pub rarities: Vec<Rarity>,
    /// A [`format::ALL`] key the card is legal in.
    pub format: Option<&'static str>,
    /// Lowercase set code.
    pub set: Option<String>,
    pub usd: Option<Amount>,
    pub eur: Option<Amount>,
    pub sort: Option<Sort>,
}

/// Each facet is one term of the query. New terms are added in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Facet {
    Colors,
    Legendary,
    Types,
    Subtype,
    Text,
    ManaValue,
    Rarities,
    Format,
    Set,
    Usd,
    Eur,
    Order,
    Direction,
}

const FACETS: [Facet; 13] = [
    Facet::Colors,
    Facet::Legendary,
    Facet::Types,
    Facet::Subtype,
    Facet::Text,
    Facet::ManaValue,
    Facet::Rarities,
    Facet::Format,
    Facet::Set,
    Facet::Usd,
    Facet::Eur,
    Facet::Order,
    Facet::Direction,
];

impl Filters {
    /// The filters in `query`. If a filter is there twice (`usd>=1 usd<=5`),
    /// the first one is shown. Works on half-typed queries too.
    pub fn read(query: &str) -> Filters {
        read(&pieces(query)).0
    }

    /// `query` with its filters changed to these. Terms for filters that
    /// stay the same are kept as written.
    pub fn write(&self, query: &str) -> String {
        let mut pieces = pieces(query);
        let (old, found) = read(&pieces);
        // Removed pieces are blanked, so the indices in `found` stay valid.
        let mut added = Vec::new();
        for facet in FACETS {
            let term = self.term(facet);
            if term == old.term(facet) {
                continue;
            }
            let at = found.iter().find(|(f, _)| *f == facet).map(|(_, i)| *i);
            match (at, term) {
                (Some(i), Some(term)) => pieces[i] = Piece::Term(term),
                (Some(i), None) => remove(&mut pieces, i),
                (None, Some(term)) => added.push(Piece::Term(term)),
                (None, None) => {}
            }
        }
        if pieces.iter().all(|p| *p == Piece::Removed) {
            pieces.clear();
        }
        pieces
            .into_iter()
            .chain(added)
            .filter_map(|p| match p {
                Piece::Term(text) => Some(text),
                Piece::And => Some("and".into()),
                Piece::Removed => None,
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `query` without any filters. The sort order stays: it doesn't hide
    /// anything.
    pub fn clear(query: &str) -> String {
        let mut query = query.to_string();
        // A repeated filter shows up again once the first one is gone.
        loop {
            let filters = Filters::read(&query);
            if !filters.any() {
                return query;
            }
            let none = Filters {
                sort: filters.sort,
                ..Filters::default()
            };
            let rest = none.write(&query);
            if rest == query {
                return query;
            }
            query = rest;
        }
    }

    /// Whether there's any filter (the sort order isn't one).
    pub fn any(&self) -> bool {
        let sort = self.sort;
        *self
            != Filters {
                sort,
                ..Filters::default()
            }
    }

    /// The price filter and its currency: the marketplace's if there's one,
    /// or else what was asked for in the other currency.
    pub fn price(&self, market: Marketplace) -> Option<(Currency, Amount)> {
        let usd = self.usd.map(|a| (Currency::Usd, a));
        let eur = self.eur.map(|a| (Currency::Eur, a));
        match market {
            Marketplace::TcgPlayer => usd.or(eur),
            Marketplace::Cardmarket => eur.or(usd),
        }
    }

    /// Filter by a price on the marketplace, and no other.
    pub fn set_price(&mut self, market: Marketplace, amount: Option<Amount>) {
        (self.usd, self.eur) = match market {
            Marketplace::TcgPlayer => (amount, None),
            Marketplace::Cardmarket => (None, amount),
        };
    }

    /// The term for one facet, if it's set.
    fn term(&self, facet: Facet) -> Option<String> {
        match facet {
            Facet::Colors => self.colors.map(|c| {
                let key = match c.mode {
                    ColorMode::Including => "c:",
                    ColorMode::Exactly => "c=",
                    ColorMode::AtMost => "c<=",
                    ColorMode::Identity => "id:",
                };
                format!("{key}{}", color_letters(c.mask))
            }),
            Facet::Legendary => self.legendary.then(|| format!("t:{LEGENDARY}")),
            Facet::Types => any_of(
                CARD_TYPES
                    .iter()
                    .filter(|t| self.types.contains(t))
                    .map(|t| format!("t:{t}")),
            ),
            Facet::Subtype => text_term("t", &self.subtype),
            Facet::Text => text_term("o", &self.text),
            Facet::ManaValue => self.mana_value.map(|a| a.term("mv")),
            Facet::Rarities => any_of(
                [
                    Rarity::Common,
                    Rarity::Uncommon,
                    Rarity::Rare,
                    Rarity::Mythic,
                ]
                .iter()
                .filter(|r| self.rarities.contains(r))
                .map(|r| format!("r:{}", r.as_str())),
            ),
            Facet::Format => self.format.map(|f| format!("f:{f}")),
            Facet::Set => self.set.as_ref().map(|s| format!("set:{s}")),
            Facet::Usd => self.usd.map(|a| a.term("usd")),
            Facet::Eur => self.eur.map(|a| a.term("eur")),
            // A direction alone sorts by name.
            Facet::Order => self
                .sort
                .filter(|s| s.key != OrderKey::Name)
                .map(|s| format!("order:{}", s.key.as_str())),
            Facet::Direction => self.sort.and_then(|s| s.direction).map(|d| {
                match d {
                    Direction::Asc => "direction:asc",
                    Direction::Desc => "direction:desc",
                }
                .into()
            }),
        }
    }

    /// Take in `expr` if it's a term of a filter, and say which one.
    fn take(&mut self, expr: Expr) -> Option<Facet> {
        let terms = match expr {
            Expr::Filter(f) => vec![f],
            Expr::Or(items) => items
                .into_iter()
                .map(|e| match e {
                    Expr::Filter(f) => Some(f),
                    _ => None,
                })
                .collect::<Option<_>>()?,
            _ => return None,
        };
        if let Some(types) = terms.iter().map(card_type).collect::<Option<Vec<_>>>() {
            self.types = types;
            return Some(Facet::Types);
        }
        if let Some(rarities) = terms.iter().map(plain_rarity).collect::<Option<Vec<_>>>() {
            self.rarities = rarities;
            return Some(Facet::Rarities);
        }
        let [term] = <[Filter; 1]>::try_from(terms).ok()?;
        Some(match term {
            Filter::Color {
                field,
                op,
                value: ColorValue::Mask(mask),
            } => {
                let mode = match (field, op) {
                    (ColorField::Colors, Op::Colon) => ColorMode::Including,
                    // `c>=c` is every card, unlike `c:c`.
                    (ColorField::Colors, Op::Ge) if mask != 0 => ColorMode::Including,
                    (ColorField::Colors, Op::Eq) => ColorMode::Exactly,
                    (ColorField::Colors, Op::Le) => ColorMode::AtMost,
                    (ColorField::Identity, Op::Colon | Op::Le) => ColorMode::Identity,
                    _ => return None,
                };
                self.colors = Some(Colors { mask, mode });
                Facet::Colors
            }
            Filter::Text {
                field: TextField::Type,
                value,
            } if value.eq_ignore_ascii_case(LEGENDARY) => {
                self.legendary = true;
                Facet::Legendary
            }
            Filter::Text {
                field: TextField::Type,
                value,
            } if !value.trim().is_empty() => {
                self.subtype = value.trim().to_string();
                Facet::Subtype
            }
            Filter::Text {
                field: TextField::Oracle,
                value,
            } if !value.trim().is_empty() => {
                self.text = value.trim().to_string();
                Facet::Text
            }
            Filter::Number { field, op, value } => {
                let bound = match op {
                    Op::Colon | Op::Eq => Bound::Exactly,
                    Op::Le => Bound::AtMost,
                    Op::Ge => Bound::AtLeast,
                    Op::Ne | Op::Lt | Op::Gt => return None,
                };
                let amount = Some(Amount { bound, value });
                match field {
                    NumField::Cmc => {
                        self.mana_value = amount;
                        Facet::ManaValue
                    }
                    NumField::Usd => {
                        self.usd = amount;
                        Facet::Usd
                    }
                    NumField::Eur => {
                        self.eur = amount;
                        Facet::Eur
                    }
                    _ => return None,
                }
            }
            Filter::Format {
                legality: Legality::Legal,
                format: bit,
            } => {
                self.format = format::ALL
                    .iter()
                    .copied()
                    .find(|f| format::bit(f) == Some(bit));
                Facet::Format
            }
            Filter::Set(code) => {
                self.set = Some(code);
                Facet::Set
            }
            Filter::Option(QueryOption::Order(key)) => {
                let direction = self.sort.and_then(|s| s.direction);
                self.sort = Some(Sort { key, direction });
                Facet::Order
            }
            Filter::Option(QueryOption::Direction(d)) => {
                let key = self.sort.map_or(OrderKey::Name, |s| s.key);
                self.sort = Some(Sort {
                    key,
                    direction: Some(d),
                });
                Facet::Direction
            }
            _ => return None,
        })
    }
}

impl Amount {
    fn term(self, key: &str) -> String {
        let op = match self.bound {
            Bound::Exactly => "=",
            Bound::AtMost => "<=",
            Bound::AtLeast => ">=",
        };
        format!("{key}{op}{}", self.value)
    }
}

fn card_type(term: &Filter) -> Option<&'static str> {
    match term {
        Filter::Text {
            field: TextField::Type,
            value,
        } => CARD_TYPES
            .into_iter()
            .find(|t| value.eq_ignore_ascii_case(t)),
        _ => None,
    }
}

fn plain_rarity(term: &Filter) -> Option<Rarity> {
    match term {
        Filter::Rarity {
            op: Op::Colon | Op::Eq,
            value,
        } if value.rank().is_some() => Some(*value),
        _ => None,
    }
}

fn color_letters(mask: u8) -> String {
    let letters: String = [
        (color::W, 'w'),
        (color::U, 'u'),
        (color::B, 'b'),
        (color::R, 'r'),
        (color::G, 'g'),
    ]
    .into_iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, letter)| letter)
    .collect();
    if letters.is_empty() {
        "c".into()
    } else {
        letters
    }
}

fn any_of(terms: impl Iterator<Item = String>) -> Option<String> {
    let terms: Vec<String> = terms.collect();
    match terms.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        _ => Some(format!("({})", terms.join(" or "))),
    }
}

fn text_term(key: &str, value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        None
    } else if value.chars().all(char::is_alphanumeric) {
        Some(format!("{key}:{value}"))
    } else {
        Some(format!("{key}:{}", quote(value)))
    }
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A part of the query that applies to all of it.
#[derive(Debug, Clone, PartialEq)]
enum Piece {
    /// A term or a parenthesized group, with any `-` before it.
    Term(String),
    /// An `and` between two terms.
    And,
    Removed,
}

/// The filters among `pieces`, and which piece each one is.
fn read(pieces: &[Piece]) -> (Filters, Vec<(Facet, usize)>) {
    let mut filters = Filters::default();
    let mut found: Vec<(Facet, usize)> = Vec::new();
    for (i, piece) in pieces.iter().enumerate() {
        let Piece::Term(text) = piece else { continue };
        let Ok(expr) = parse(text) else { continue };
        let before = filters.clone();
        let Some(facet) = filters.take(expr) else {
            continue;
        };
        match found.iter_mut().find(|(f, _)| *f == facet) {
            None => found.push((facet, i)),
            // The last sort order counts; of the others show the first.
            Some(entry) if matches!(facet, Facet::Order | Facet::Direction) => entry.1 = i,
            Some(_) => filters = before,
        }
    }
    (filters, found)
}

/// Remove a term, along with an `and` that would be left without one of its
/// sides (and be taken for part of a card name).
fn remove(pieces: &mut [Piece], i: usize) {
    pieces[i] = Piece::Removed;
    let left = pieces[..i].iter().rposition(|p| *p != Piece::Removed);
    let right = pieces[i..]
        .iter()
        .position(|p| *p != Piece::Removed)
        .map(|n| i + n);
    for neighbor in [left, right].into_iter().flatten() {
        if pieces[neighbor] == Piece::And {
            pieces[neighbor] = Piece::Removed;
            return;
        }
    }
}

/// Split `query` into the parts that all have to match.
fn pieces(query: &str) -> Vec<Piece> {
    let query = complete(query);
    let Ok(mut toks) = tokenize(&query) else {
        return Vec::new();
    };
    dangling_operators_as_words(&mut toks, &query);

    let mut pieces = Vec::new();
    // The current term: its tokens' text, and how deep in parentheses it is.
    let mut current = String::new();
    let mut spaced = false;
    let mut depth = 0_usize;
    let mut alternatives = false;
    for t in &toks {
        let mut text = &query[t.span.start..t.span.end];
        match t.tok {
            Tok::And if depth == 0 => {
                pieces.push(Piece::And);
                continue;
            }
            Tok::Or if depth == 0 => alternatives = true,
            Tok::LParen => depth += 1,
            // A stray `)`.
            Tok::RParen if depth == 0 => continue,
            Tok::RParen => depth -= 1,
            // `and` and `or` as part of a name; quoted, they stay that when
            // a term is added next to them.
            Tok::Word(_) if text.eq_ignore_ascii_case("or") => text = "\"or\"",
            Tok::Word(_) if text.eq_ignore_ascii_case("and") => text = "\"and\"",
            _ => {}
        }
        if spaced && t.tok != Tok::RParen {
            current.push(' ');
        }
        current.push_str(text);
        spaced = !matches!(t.tok, Tok::Neg | Tok::LParen);
        if depth == 0 && t.tok != Tok::Neg {
            pieces.push(Piece::Term(std::mem::take(&mut current)));
            spaced = false;
        }
    }
    if depth > 0 {
        current.push_str(&")".repeat(depth));
        pieces.push(Piece::Term(current));
    }
    if alternatives {
        // `a or b`: the whole query is one term.
        let all = pieces
            .into_iter()
            .filter_map(|p| match p {
                Piece::Term(text) => Some(text),
                Piece::And => Some("and".into()),
                Piece::Removed => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        return vec![Piece::Term(format!("({all})"))];
    }
    pieces
}

/// Make a half-typed query splittable: close an open quote or regex, and
/// drop terms that are missing their value (`cmc>=`).
fn complete(query: &str) -> String {
    let mut query = query.to_string();
    loop {
        let (toks, error) = tokenize_prefix(&query);
        let Some(error) = error else { return query };
        // The error for an open quote or regex points at its start.
        if let Some(open @ ('"' | '/')) = query[error.offset..].chars().next() {
            let closed = format!("{query}{open}");
            if tokenize(&closed).is_ok() {
                return closed;
            }
        }
        let good = toks.last().map_or(0, |t| t.span.end);
        let broken = good + query[good..].len() - query[good..].trim_start().len();
        // At least one character goes, so this ends.
        let from = broken + query[broken..].chars().next().map_or(0, char::len_utf8);
        let from = from.max(error.offset);
        let end = query[from..]
            .find(|c: char| c.is_whitespace() || c == '(' || c == ')')
            .map_or(query.len(), |n| from + n);
        // Also the operators that led up to it.
        let start = toks
            .iter()
            .rev()
            .take_while(|t| matches!(t.tok, Tok::Neg | Tok::And | Tok::Or))
            .last()
            .map_or(broken, |t| t.span.start);
        query.replace_range(start..end, " ");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(query: &str, change: impl FnOnce(&mut Filters)) -> String {
        let mut filters = Filters::read(query);
        change(&mut filters);
        let out = filters.write(query);
        assert_eq!(Filters::read(&out), filters, "{query} → {out}");
        out
    }

    fn green(f: &mut Filters) {
        f.colors = Some(Colors {
            mask: color::G,
            mode: ColorMode::Including,
        });
    }

    fn full() -> Filters {
        Filters {
            colors: Some(Colors {
                mask: color::W | color::U,
                mode: ColorMode::Identity,
            }),
            types: vec!["creature", "artifact"],
            legendary: true,
            subtype: "time lord".into(),
            text: r#"say "hi" \o/"#.into(),
            mana_value: Some(Amount {
                bound: Bound::AtMost,
                value: 3.,
            }),
            rarities: vec![Rarity::Rare, Rarity::Mythic],
            format: Some("modern"),
            set: Some("who".into()),
            usd: Some(Amount {
                bound: Bound::AtLeast,
                value: 0.5,
            }),
            eur: Some(Amount {
                bound: Bound::AtMost,
                value: 20.,
            }),
            sort: Some(Sort {
                key: OrderKey::Usd,
                direction: Some(Direction::Asc),
            }),
        }
    }

    #[test]
    fn writes_every_filter() {
        let query = full().write("");
        assert_eq!(
            query,
            r#"id:wu t:legendary (t:creature or t:artifact) t:"time lord" o:"say \"hi\" \\o/" mv<=3 (r:rare or r:mythic) f:modern set:who usd>=0.5 eur<=20 order:usd direction:asc"#
        );
        parse(&query).unwrap();
        assert_eq!(Filters::read(&query), full());
    }

    #[test]
    fn every_value_round_trips() {
        for mode in [
            ColorMode::Including,
            ColorMode::Exactly,
            ColorMode::AtMost,
            ColorMode::Identity,
        ] {
            for mask in 0..=color::ALL {
                edit("", |f| f.colors = Some(Colors { mask, mode }));
            }
        }
        for format in format::ALL {
            edit("", |f| f.format = Some(format));
        }
        for key in [
            OrderKey::Artist,
            OrderKey::Cmc,
            OrderKey::Power,
            OrderKey::Toughness,
            OrderKey::Set,
            OrderKey::Usd,
            OrderKey::Tix,
            OrderKey::Eur,
            OrderKey::Rarity,
            OrderKey::Color,
            OrderKey::Released,
            OrderKey::Spoiled,
            OrderKey::Edhrec,
            OrderKey::Penny,
            OrderKey::Review,
            OrderKey::ImageUpdated,
        ] {
            for direction in [None, Some(Direction::Desc)] {
                edit("", |f| f.sort = Some(Sort { key, direction }));
            }
        }
    }

    #[test]
    fn reads_aliases() {
        let f = Filters::read("color>=simic TYPE:Elf cmc=2 r=m legal:EDH sort:mv e:MH3");
        assert_eq!(f.colors.unwrap().mask, color::G | color::U);
        assert_eq!(f.subtype, "Elf");
        assert_eq!(f.mana_value.unwrap().value, 2.);
        assert_eq!(f.rarities, [Rarity::Mythic]);
        assert_eq!(f.set.as_deref(), Some("mh3"));
        assert_eq!(f.sort.unwrap().key, OrderKey::Cmc);
    }

    #[test]
    fn ignores_terms_that_are_not_plain_filters() {
        for q in [
            "",
            "bolt",
            "-c:g",
            "-t:creature",
            "bolt (c:g or t:elf)",
            "c!=g",
            "c>=c",
            "c:m",
            "mv<3",
            "pow=3",
            "r>=rare",
            "banned:modern",
            "o:/draw/",
            "fo:draw",
            "nope:x",
            "t:\" \"",
            "c:nope",
        ] {
            assert_eq!(Filters::read(q), Filters::default(), "{q}");
        }
    }

    #[test]
    fn a_price_is_the_marketplaces() {
        use Marketplace::{Cardmarket, TcgPlayer};
        let five = Some(Amount {
            bound: Bound::AtMost,
            value: 5.,
        });
        assert_eq!(
            edit("bolt", |f| f.set_price(Cardmarket, five)),
            "bolt eur<=5"
        );
        assert_eq!(
            edit("usd>=1 bolt", |f| f.set_price(Cardmarket, five)),
            "bolt eur<=5"
        );
        assert_eq!(edit("usd>=1 eur<=5", |f| f.set_price(TcgPlayer, None)), "");
        let currency = |q: &str, market| Filters::read(q).price(market).map(|(c, _)| c);
        assert_eq!(currency("usd<=5", Cardmarket), Some(Currency::Usd));
        assert_eq!(currency("usd<=5 eur<=5", Cardmarket), Some(Currency::Eur));
        assert_eq!(currency("usd<=5 eur<=5", TcgPlayer), Some(Currency::Usd));
        assert_eq!(currency("bolt", TcgPlayer), None);
    }

    #[test]
    fn edits_only_the_changed_term() {
        let q = r#"bolt c:azorius -t:land  o:"draw a card""#;
        assert_eq!(edit(q, green), r#"bolt c:g -t:land o:"draw a card""#);
        assert_eq!(edit("c:r bolt mv<=3", |f| f.colors = None), "bolt mv<=3");
        assert_eq!(
            edit("t:elf t:creature", |f| f.types = vec!["creature", "land"]),
            "t:elf (t:creature or t:land)"
        );
        assert_eq!(
            edit("order:usd direction:asc elf", |f| f.sort = None),
            "elf"
        );
        assert_eq!(
            edit("x usd>=1 usd<=5", |f| f.legendary = true),
            "x usd>=1 usd<=5 t:legendary"
        );
    }

    #[test]
    fn alternatives_are_grouped() {
        assert_eq!(edit("bolt or t:elf", green), "(bolt or t:elf) c:g");
        assert_eq!(edit("a and b or -c", green), "(a and b or -c) c:g");
        // Alternatives for one filter are that filter.
        let q = "t:instant or t:sorcery";
        assert_eq!(Filters::read(q).types, ["instant", "sorcery"]);
        assert_eq!(edit(q, |f| f.types = vec!["instant"]), "t:instant");
    }

    #[test]
    fn and_goes_with_its_term() {
        let none = |f: &mut Filters| f.colors = None;
        assert_eq!(edit("a and c:g", none), "a");
        assert_eq!(edit("c:g and a", none), "a");
        assert_eq!(edit("a and c:g and b", none), "a and b");
        assert_eq!(edit("a and c:r", green), "a and c:g");
        assert_eq!(edit("c:g and t:land", |f| *f = Filters::default()), "");
    }

    #[test]
    fn half_typed_queries() {
        // `rin and` is part of a name; `and c:g` must not become an operator.
        assert_eq!(edit("rin and", green), r#"rin "and" c:g"#);
        assert_eq!(edit("this or", green), r#"this "or" c:g"#);
        assert_eq!(edit(r#"elf o:"draw a"#, green), r#"elf o:"draw a" c:g"#);
        assert_eq!(edit("elf o:/draw a", green), "elf o:/draw a/ c:g");
        assert_eq!(edit("elf cmc>=", green), "elf c:g");
        assert_eq!(edit("elf or -t:", green), "elf c:g");
        assert_eq!(edit("t: elf", green), "elf c:g");
        assert_eq!(edit("elf -", green), "elf c:g");
        assert_eq!(edit("(elf or (a", green), "(elf or (a)) c:g");
        assert_eq!(edit("elf) orc", green), "elf orc c:g");
        assert_eq!(edit("o:/tap it/gi é", green), "é c:g");
    }

    /// Whatever is typed, editing ends and keeps the filter that was set.
    #[test]
    fn never_gets_stuck() {
        let parts = [
            "a", "and", "or", "-", "(", ")", "c:r", "t:", "\"", "/", "o:/", "\\", " ", "é", "!",
            "++",
        ];
        for a in parts {
            for b in parts {
                for c in parts {
                    for q in [[a, b, c].concat(), [a, b, c].join(" ")] {
                        let mut f = Filters::read(&q);
                        green(&mut f);
                        let out = f.write(&q);
                        assert_eq!(Filters::read(&out), f, "{q:?} → {out:?}");
                        assert!(!Filters::read(&Filters::clear(&out)).any());
                    }
                }
            }
        }
    }

    #[test]
    fn clear_keeps_the_rest() {
        assert_eq!(
            Filters::clear("bolt usd>=1 usd<=5 c:r -t:land order:usd"),
            "bolt -t:land order:usd"
        );
        assert_eq!(Filters::clear("bolt  or a"), "bolt  or a");
        assert_eq!(Filters::clear(&full().write("")), "order:usd direction:asc");
    }

    #[test]
    fn subtype_naming_a_type_is_that_type() {
        let f = Filters {
            subtype: "Creature".into(),
            ..Filters::default()
        };
        assert_eq!(Filters::read(&f.write("")).types, ["creature"]);
    }
}
