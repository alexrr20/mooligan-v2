//! Deck legality: construction rules per format (deck size, sideboard size,
//! copy limits, singleton, commander rules, color identity) plus each card's
//! legality from the catalog's legality masks.
//!
//! Works on plain [`Entry`] lists, so it doesn't care where a deck is
//! stored; [`crate::decks::check_legality`] feeds it a saved deck.
//!
//! Rule decisions, where the formats or Scryfall's data leave room:
//!
//! - **Sideboards.** Commander-style formats, Gladiator (an Arena Bo1
//!   format) and Brawl have none; Tiny Leaders allows 10 cards. 60-card
//!   formats allow 15.
//! - **Companion.** At most one card, which must have the Companion keyword.
//!   Where the format has a sideboard and no commander, it counts toward the
//!   sideboard (it *is* a sideboard card); elsewhere it sits outside the deck.
//!   In commander formats it must fit the commanders' color identity. Each
//!   companion's own deck-building condition (Lurrus, Yorion, …) is not
//!   checked: those need the whole deck's card data and are mostly about
//!   permanents, mana values and names, which is a project of its own.
//! - **Copies** are counted per Oracle card over main deck, sideboard,
//!   companion and (in commander formats) commander board, across printings.
//!   Copy limits aren't reported for cards that are already banned or not
//!   legal: they have to go anyway.
//! - **Restricted** means different things in Scryfall's data per format:
//!   one copy at most in 60-card formats (Vintage, Old School, Timeless);
//!   "banned as commander" in commander formats (Duel Commander, Tiny
//!   Leaders and Competitive Brawl use it that way: legal in the deck, not in
//!   the commander board); and in Pauper Commander "legal only as the
//!   commander" (older Scryfall data marked uncommon creatures that way).
//! - **Pauper Commander** commanders: any creature (legendary or not) that
//!   was printed at uncommon on paper or MTGO, or a Background paired with
//!   one. Scryfall marks those as not legal (they aren't commons), so in the
//!   commander board "not legal + has an uncommon printing" is fine.
//! - **Competitive Brawl** is treated like Brawl (100 cards, planeswalkers may
//!   lead).
//! - **Commanders:** a legendary creature, a legendary Vehicle or Spacecraft
//!   with power and toughness, or a card that says it can be your commander;
//!   Brawl adds legendary planeswalkers. Two commanders need a pairing
//!   ability: Partner, "Partner with" each other, the same "Partner—…"
//!   group (Friends forever, Character select, …), Choose a Background plus a
//!   Background, or Doctor's companion plus a Time Lord Doctor. Cards that
//!   change these rules for themselves (Clara Oswald's chosen color,
//!   Tolabow's identity, …) aren't special-cased.
//! - **Brawl:** with a colorless commander, any number of basic lands of one
//!   basic land type are allowed (the first such basic in deck order is the
//!   chosen type).
//! - **Oathbreaker:** exactly one planeswalker and one instant or sorcery in
//!   the commander board; the oathbreaker alone sets the color identity.
//!   Partner oathbreakers (each with their own signature spell) aren't
//!   supported.
//! - **Tiny Leaders:** every card, commander included, has mana value 3 or
//!   less ([`IssueKind::ManaValueTooHigh`]).

use std::collections::{HashMap, HashSet};
use std::mem::Discriminant;

use rusqlite::Connection;

use crate::model::format::{self, Status};
use crate::model::{Board, color, text};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("unknown format `{0}`")]
    UnknownFormat(String),
}

/// How a format's deck is led.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommanderStyle {
    /// Commander, Pauper Commander, Duel Commander, PreDH, Tiny Leaders:
    /// a legendary creature (or a card that says it can be your commander),
    /// or a legal pair (Partner, Partner with, Friends forever, Choose a
    /// Background + Background, Doctor's companion + Time Lord Doctor).
    Commander,
    /// Brawl, Standard Brawl: as Commander, and planeswalkers may lead too.
    Brawl,
    /// Oathbreaker: one planeswalker plus one instant/sorcery signature spell.
    Oathbreaker,
}

/// Construction rules of one format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatRules {
    /// Key from [`crate::model::format::ALL`].
    pub format: &'static str,
    /// Minimum cards in the main deck (commander board included for
    /// commander formats).
    pub min_main: u32,
    /// Exact-size formats (Commander: 100) set `max_main == Some(min_main)`.
    pub max_main: Option<u32>,
    /// `Some(0)` when the format has no sideboard.
    pub max_sideboard: Option<u32>,
    /// Copies allowed of a card that isn't a basic land or otherwise exempt:
    /// 4, or 1 for singleton formats.
    pub max_copies: u32,
    pub commander: Option<CommanderStyle>,
}

/// Rules for a format key (case-insensitive), `None` if the format is
/// unknown.
pub fn rules(format: &str) -> Option<FormatRules> {
    use CommanderStyle::{Brawl, Commander, Oathbreaker};
    let key: &'static str = format::ALL
        .iter()
        .copied()
        .find(|f| f.eq_ignore_ascii_case(format))?;
    let constructed = FormatRules {
        format: key,
        min_main: 60,
        max_main: None,
        max_sideboard: Some(15),
        max_copies: 4,
        commander: None,
    };
    let singleton = |size: u32, sideboard: u32, commander: Option<CommanderStyle>| FormatRules {
        format: key,
        min_main: size,
        max_main: Some(size),
        max_sideboard: Some(sideboard),
        max_copies: 1,
        commander,
    };
    Some(match key {
        "standard" | "future" | "historic" | "timeless" | "pioneer" | "modern" | "legacy"
        | "vintage" | "pauper" | "penny" | "alchemy" | "oldschool" | "premodern" => constructed,
        "gladiator" => singleton(100, 0, None),
        "commander" | "duel" | "paupercommander" | "predh" => singleton(100, 0, Some(Commander)),
        "brawl" | "competitivebrawl" => singleton(100, 0, Some(Brawl)),
        "standardbrawl" => singleton(60, 0, Some(Brawl)),
        "oathbreaker" => singleton(60, 0, Some(Oathbreaker)),
        "tlr" => singleton(50, 10, Some(Commander)),
        // A format appended to `format::ALL` without rules yet.
        _ => return None,
    })
}

/// Highest mana value a format allows on any card (Tiny Leaders: 3), or
/// `None` when there's no such limit.
pub fn max_mana_value(format: &str) -> Option<u32> {
    format.eq_ignore_ascii_case("tlr").then_some(3)
}

/// One deck slot to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub board: Board,
    /// Scryfall printing id.
    pub card_id: String,
    /// `coalesce(cards.oracle_id, cards.id)`; used when the printing is
    /// missing from the catalog, and to count copies across printings.
    pub oracle_id: String,
    pub quantity: u32,
}

/// What's wrong. May grow; match with a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum IssueKind {
    TooFewCards {
        count: u32,
        min: u32,
    },
    TooManyCards {
        count: u32,
        max: u32,
    },
    SideboardTooLarge {
        count: u32,
        max: u32,
    },
    /// The card isn't legal in the format at all.
    NotLegal,
    Banned,
    /// Restricted card with more than one copy.
    Restricted {
        count: u32,
    },
    TooManyCopies {
        count: u32,
        max: u32,
    },
    /// A commander format without a valid commander.
    MissingCommander,
    /// More commanders than the format allows, or an invalid pair.
    InvalidCommanders,
    /// This card can't be a commander (or oathbreaker/signature spell).
    NotACommander,
    /// Outside the commander's color identity.
    OutsideColorIdentity,
    /// Commander-board cards in a non-commander format.
    UnexpectedCommander,
    /// More than one companion, or the card has no Companion ability.
    InvalidCompanion,
    /// Neither the printing nor its Oracle card is in the catalog.
    UnknownCard,
    /// The card's mana value is above the format's limit (Tiny Leaders: 3;
    /// see [`max_mana_value`]).
    ManaValueTooHigh {
        max: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub kind: IssueKind,
    /// The card this is about, if any (for marking rows in a deck view).
    pub card_id: Option<String>,
    pub oracle_id: Option<String>,
    pub card_name: Option<String>,
    /// A sentence for the UI, e.g. "Lightning Bolt is banned in Pauper."
    pub message: String,
}

/// Check a deck against `format`'s rules. Returns every problem found
/// (empty: legal), deck-level issues first, then per-card issues in deck
/// order. [`Board::Maybe`] entries are ignored.
pub fn check(conn: &Connection, format: &str, entries: &[Entry]) -> Result<Vec<Issue>, Error> {
    let rules = rules(format).ok_or_else(|| Error::UnknownFormat(format.to_string()))?;
    let entries: Vec<&Entry> = entries.iter().filter(|e| e.board != Board::Maybe).collect();
    let cards = load_cards(conn, &entries)?;
    let slots: Vec<Slot> = entries
        .iter()
        .map(|&entry| Slot {
            entry,
            card: cards.get(&entry.card_id),
        })
        .collect();
    let uncommon = if rules.format == "paupercommander" {
        uncommon_cards(conn, &slots)?
    } else {
        HashSet::new()
    };
    let checker = Checker::new(&rules, &slots, uncommon);
    let mut issues = checker.deck_issues();
    issues.extend(checker.card_issues());
    Ok(issues)
}

// ---------------------------------------------------------------------------
// Catalog data

/// What legality needs of one Oracle card, read from one of its printings
/// (legalities and rules text are the same on every printing).
#[derive(Debug, Clone)]
struct Card {
    oracle_id: String,
    name: String,
    /// Front face's type line: what counts for commander eligibility (a
    /// transforming card's back face doesn't make it a creature).
    front_type: String,
    /// Full Oracle text, reminder text included ("Spell commander (This card
    /// can be your commander.)" only says so in reminder text).
    oracle_text: String,
    /// Oracle text without reminder text, so ability lines read bare
    /// ("Partner", "Partner with Amy Pond").
    plain_text: String,
    keywords: Vec<String>,
    cmc: f64,
    identity: u8,
    has_power: bool,
    legal: u32,
    banned: u32,
    restricted: u32,
}

const CARD_COLUMNS: &str = "id, coalesce(oracle_id, id), name, coalesce(type_line, ''), \
     coalesce(oracle_text, ''), coalesce(oracle_text_plain, oracle_text, ''), keywords, cmc, \
     color_identity, power IS NOT NULL, legal_formats, banned_formats, restricted_formats";

/// Catalog rows for the entries, keyed by the entry's `card_id`. A printing
/// missing from the catalog is replaced by its Oracle card's default
/// printing; entries with neither are absent.
fn load_cards(conn: &Connection, entries: &[&Entry]) -> rusqlite::Result<HashMap<String, Card>> {
    let mut ids: Vec<&str> = entries.iter().map(|e| e.card_id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut cards = fetch_printings(conn, &ids)?;

    // Rare: printings dropped from a newer catalog. One query per card.
    let mut substitutes: Vec<(&str, String)> = Vec::new();
    let mut tried: HashSet<&str> = HashSet::new();
    for e in entries {
        if cards.contains_key(&e.card_id) || !tried.insert(e.card_id.as_str()) {
            continue;
        }
        if let Some(printing) = crate::search::default_printing(conn, &e.oracle_id)? {
            substitutes.push((e.card_id.as_str(), printing));
        }
    }
    if !substitutes.is_empty() {
        let printings: Vec<&str> = substitutes.iter().map(|(_, p)| p.as_str()).collect();
        let found = fetch_printings(conn, &printings)?;
        for (card_id, printing) in &substitutes {
            if let Some(card) = found.get(printing) {
                cards.insert((*card_id).to_string(), card.clone());
            }
        }
    }
    Ok(cards)
}

/// Rows for printing ids, in one query.
fn fetch_printings(conn: &Connection, ids: &[&str]) -> rusqlite::Result<HashMap<String, Card>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // A JSON array keeps the statement text fixed (cacheable) for any
    // number of ids.
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {CARD_COLUMNS} FROM cards WHERE id IN (SELECT value FROM json_each(?1))"
    ))?;
    let rows = stmt.query_map([json_array(ids)], |r| {
        let keywords: String = r.get(6)?;
        let id: String = r.get(0)?;
        let type_line: String = r.get(3)?;
        Ok((
            id,
            Card {
                oracle_id: r.get(1)?,
                name: r.get(2)?,
                front_type: front(&type_line).to_string(),
                oracle_text: r.get(4)?,
                plain_text: r.get(5)?,
                keywords: serde_json::from_str(&keywords).unwrap_or_default(),
                cmc: r.get(7)?,
                identity: r.get(8)?,
                has_power: r.get(9)?,
                legal: r.get(10)?,
                banned: r.get(11)?,
                restricted: r.get(12)?,
            },
        ))
    })?;
    rows.collect()
}

/// Oracle ids (among the commander board's) with a paper or MTGO printing at
/// uncommon: who may lead a Pauper Commander deck.
fn uncommon_cards(conn: &Connection, slots: &[Slot]) -> rusqlite::Result<HashSet<String>> {
    let oracles: Vec<&str> = slots
        .iter()
        .filter(|s| s.entry.board == Board::Commander)
        .filter_map(|s| s.card.map(|c| c.oracle_id.as_str()))
        .collect();
    if oracles.is_empty() {
        return Ok(HashSet::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT oracle_id FROM cards
         WHERE oracle_id IN (SELECT value FROM json_each(?1)) AND rarity = 'uncommon'
           AND (digital = 0 OR games LIKE '%\"mtgo\"%')",
    )?;
    let rows = stmt.query_map([json_array(&oracles)], |r| r.get(0))?;
    rows.collect()
}

fn json_array(values: &[&str]) -> String {
    serde_json::Value::from(values.to_vec()).to_string()
}

/// First face of a `" // "`-joined value (type line or name).
fn front(s: &str) -> &str {
    s.split(" // ").next().unwrap_or(s)
}

// ---------------------------------------------------------------------------
// Card properties

impl Card {
    fn has_type(&self, word: &str) -> bool {
        let types = self.front_type.split('—').next().unwrap_or("");
        types.split_whitespace().any(|w| w == word)
    }

    /// Front face's subtypes, as written ("Time Lord Doctor").
    fn subtypes(&self) -> &str {
        self.front_type
            .split_once('—')
            .map_or("", |(_, sub)| sub.trim())
    }

    fn has_keyword(&self, keyword: &str) -> bool {
        self.keywords
            .iter()
            .any(|k| k.eq_ignore_ascii_case(keyword))
    }

    fn is_basic_land(&self) -> bool {
        self.has_type("Basic") && self.has_type("Land")
    }

    fn has_subtype(&self, word: &str) -> bool {
        self.subtypes().split_whitespace().any(|s| s == word)
    }

    fn is_background(&self) -> bool {
        self.has_type("Enchantment") && self.has_subtype("Background")
    }

    /// The Doctor's companion pairs with "a Time Lord Doctor with no other
    /// creature types".
    fn is_time_lord_doctor(&self) -> bool {
        self.has_type("Creature") && self.subtypes() == "Time Lord Doctor"
    }

    fn says_can_be_commander(&self) -> bool {
        self.oracle_text
            .to_lowercase()
            .contains("can be your commander")
    }

    /// Can lead a deck on its own (or as half of a pair). Backgrounds are
    /// handled separately: they only lead alongside Choose a Background.
    fn can_lead(&self, style: CommanderStyle, pauper: bool) -> bool {
        if self.says_can_be_commander() {
            return true;
        }
        if pauper {
            // Pauper Commander: any creature; rarity is checked by the caller.
            return self.has_type("Creature");
        }
        let legendary = self.has_type("Legendary");
        let vehicle =
            (self.has_subtype("Vehicle") || self.has_subtype("Spacecraft")) && self.has_power;
        legendary
            && (self.has_type("Creature")
                || vehicle
                || (style == CommanderStyle::Brawl && self.has_type("Planeswalker")))
    }

    fn pair_abilities(&self) -> Vec<Pairing> {
        let mut out = Vec::new();
        for line in self.plain_text.lines().map(str::trim) {
            let lower = line.to_lowercase().replace('’', "'");
            let pairing = if lower == "partner" {
                Pairing::Partner
            } else if let Some(name) = lower.strip_prefix("partner with ") {
                Pairing::With(text::fold(name))
            } else if let Some(group) = lower
                .strip_prefix("partner—")
                .or_else(|| lower.strip_prefix("partner - "))
            {
                Pairing::Group(group.trim().to_string())
            } else if lower == "friends forever" {
                Pairing::Group("friends forever".into())
            } else if lower == "choose a background" {
                Pairing::ChooseBackground
            } else if lower == "doctor's companion" {
                Pairing::DoctorsCompanion
            } else {
                continue;
            };
            out.push(pairing);
        }
        // Keywords as a fallback for text worded differently.
        if self.has_keyword("Choose a background") {
            out.push(Pairing::ChooseBackground);
        }
        if self.has_keyword("Doctor's companion") {
            out.push(Pairing::DoctorsCompanion);
        }
        if self.has_keyword("Friends forever") {
            out.push(Pairing::Group("friends forever".into()));
        }
        out
    }

    fn named(&self, folded: &str) -> bool {
        text::fold(&self.name) == folded || text::fold(front(&self.name)) == folded
    }

    /// How many copies a deck may hold, overriding the format's limit:
    /// basic lands and "A deck can have any number of cards named …" are
    /// unlimited (`None`), "up to seven"/"only one" set a number.
    fn copy_rule(&self) -> CopyRule {
        if self.is_basic_land() {
            return CopyRule::Unlimited;
        }
        copy_rule_from_text(&self.oracle_text)
    }
}

/// A two-commander pairing ability.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pairing {
    Partner,
    /// "Partner with <name>", name folded.
    With(String),
    /// "Partner—<group>" (Friends forever, Character select, Survivors, …),
    /// lowercase.
    Group(String),
    ChooseBackground,
    DoctorsCompanion,
}

/// Whether `a` and `b` may be commanders together.
fn valid_pair(a: &Card, b: &Card) -> bool {
    let (pa, pb) = (a.pair_abilities(), b.pair_abilities());
    let has = |p: &[Pairing], x: &Pairing| p.contains(x);
    let partner_with = |p: &[Pairing], other: &Card| {
        p.iter()
            .any(|x| matches!(x, Pairing::With(name) if other.named(name)))
    };
    (has(&pa, &Pairing::Partner) && has(&pb, &Pairing::Partner))
        || (partner_with(&pa, b) && partner_with(&pb, a))
        || pa
            .iter()
            .any(|x| matches!(x, Pairing::Group(_)) && pb.contains(x))
        || (has(&pa, &Pairing::ChooseBackground) && b.is_background())
        || (has(&pb, &Pairing::ChooseBackground) && a.is_background())
        || (has(&pa, &Pairing::DoctorsCompanion) && b.is_time_lord_doctor())
        || (has(&pb, &Pairing::DoctorsCompanion) && a.is_time_lord_doctor())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyRule {
    /// The format's limit.
    Format,
    Unlimited,
    UpTo(u32),
}

/// Reads "A deck can have any number of cards named …", "… up to seven
/// cards named …" and "… only one card named …" (also "Your deck can have
/// only one copy of this card").
fn copy_rule_from_text(oracle_text: &str) -> CopyRule {
    let lower = oracle_text.to_lowercase();
    let Some(at) = lower.find("deck can have ") else {
        return CopyRule::Format;
    };
    let rest = &lower[at + "deck can have ".len()..];
    if rest.starts_with("any number of cards") {
        return CopyRule::Unlimited;
    }
    let Some(rest) = rest
        .strip_prefix("up to ")
        .or_else(|| rest.strip_prefix("only "))
    else {
        return CopyRule::Format;
    };
    let mut words = rest.split_whitespace();
    let (Some(number), Some(noun)) = (words.next(), words.next()) else {
        return CopyRule::Format;
    };
    if !matches!(noun, "card" | "cards" | "copy" | "copies") {
        return CopyRule::Format;
    }
    number_word(number).map_or(CopyRule::Format, CopyRule::UpTo)
}

/// "seven" → 7, "9" → 9.
fn number_word(word: &str) -> Option<u32> {
    const WORDS: [&str; 21] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    WORDS
        .iter()
        .position(|w| *w == word)
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| word.parse().ok())
}

/// What Scryfall's "restricted" status means in a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restricted {
    /// At most one copy (Vintage, Old School, Timeless).
    OneCopy,
    /// Legal in the deck, banned in the commander board (Duel Commander,
    /// Tiny Leaders, Competitive Brawl).
    NotAsCommander,
    /// Legal only as the commander (Pauper Commander).
    OnlyAsCommander,
}

fn restricted_meaning(rules: &FormatRules) -> Restricted {
    match (rules.format, rules.commander) {
        ("paupercommander", _) => Restricted::OnlyAsCommander,
        (_, Some(_)) => Restricted::NotAsCommander,
        (_, None) => Restricted::OneCopy,
    }
}

/// "white and blue", "colorless".
fn color_names(mask: u8) -> String {
    let names: Vec<&str> = [
        (color::W, "white"),
        (color::U, "blue"),
        (color::B, "black"),
        (color::R, "red"),
        (color::G, "green"),
    ]
    .into_iter()
    .filter(|(bit, _)| mask & bit != 0)
    .map(|(_, name)| name)
    .collect();
    match names.as_slice() {
        [] => "colorless".into(),
        [one] => (*one).into(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ---------------------------------------------------------------------------
// Checking

/// One entry with its catalog card (`None`: unknown).
struct Slot<'a> {
    entry: &'a Entry,
    card: Option<&'a Card>,
}

impl Slot<'_> {
    /// The Oracle card copies are counted by: the catalog's, or the entry's
    /// own for unknown cards.
    fn oracle(&self) -> &str {
        self.card
            .map_or(self.entry.oracle_id.as_str(), |c| c.oracle_id.as_str())
    }

    fn name(&self) -> &str {
        self.card.map_or("This card", |c| c.name.as_str())
    }

    fn issue(&self, kind: IssueKind, message: String) -> Issue {
        Issue {
            kind,
            card_id: Some(self.entry.card_id.clone()),
            oracle_id: Some(self.oracle().to_string()),
            card_name: self.card.map(|c| c.name.clone()),
            message,
        }
    }
}

fn deck_issue(kind: IssueKind, message: String) -> Issue {
    Issue {
        kind,
        card_id: None,
        oracle_id: None,
        card_name: None,
        message,
    }
}

struct Checker<'a> {
    rules: &'a FormatRules,
    /// Display name, for messages.
    name: &'static str,
    bit: u32,
    slots: &'a [Slot<'a>],
    /// Copies per Oracle card over the boards that count.
    copies: HashMap<&'a str, u32>,
    /// Commander board, in a commander format.
    commanders: Vec<&'a Slot<'a>>,
    /// Color identity cards must fit; `None` when it can't be known (no
    /// commander format, no commander, or an unknown commander).
    identity: Option<u8>,
    /// Brawl with a colorless commander: the basic land name that may
    /// appear.
    brawl_basic: Option<&'a str>,
    /// Pauper Commander: commander-board cards with an uncommon printing.
    uncommon: HashSet<String>,
}

impl<'a> Checker<'a> {
    fn new(rules: &'a FormatRules, slots: &'a [Slot<'a>], uncommon: HashSet<String>) -> Self {
        let commanders: Vec<&Slot> = if rules.commander.is_some() {
            slots
                .iter()
                .filter(|s| s.entry.board == Board::Commander)
                .collect()
        } else {
            Vec::new()
        };
        let mut copies: HashMap<&str, u32> = HashMap::new();
        for s in slots {
            if s.entry.board != Board::Commander || rules.commander.is_some() {
                *copies.entry(s.oracle()).or_default() += s.entry.quantity;
            }
        }
        let identity = rules
            .commander
            .and_then(|style| commander_identity(style, &commanders));
        let brawl_basic = (rules.commander == Some(CommanderStyle::Brawl) && identity == Some(0))
            .then(|| {
                slots.iter().find_map(|s| {
                    s.card
                        .filter(|c| c.is_basic_land() && c.identity != 0)
                        .map(|c| c.name.as_str())
                })
            })
            .flatten();
        Checker {
            rules,
            name: format::display_name(rules.format).unwrap_or(rules.format),
            bit: format::bit(rules.format).unwrap_or(0),
            slots,
            copies,
            commanders,
            identity,
            brawl_basic,
            uncommon,
        }
    }

    fn count(&self, board: Board) -> u32 {
        self.slots
            .iter()
            .filter(|s| s.entry.board == board)
            .map(|s| s.entry.quantity)
            .sum()
    }

    /// The companion is a sideboard card where there is a sideboard (and
    /// no commander); otherwise it sits outside the deck.
    fn companion_in_sideboard(&self) -> bool {
        self.rules.commander.is_none() && self.rules.max_sideboard != Some(0)
    }

    fn status(&self, card: &Card) -> Status {
        format::status(self.bit, card.legal, card.banned, card.restricted)
    }

    // -- deck level --------------------------------------------------------

    fn deck_issues(&self) -> Vec<Issue> {
        let mut out = Vec::new();
        self.size_issues(&mut out);
        match self.rules.commander {
            Some(CommanderStyle::Oathbreaker) => self.oathbreaker_issues(&mut out),
            Some(_) => self.commander_issues(&mut out),
            None => {}
        }
        let companions = self.count(Board::Companion);
        if companions > 1 {
            out.push(deck_issue(
                IssueKind::InvalidCompanion,
                format!("A deck can have only one companion (this one has {companions})."),
            ));
        }
        out
    }

    fn size_issues(&self, out: &mut Vec<Issue>) {
        let r = self.rules;
        let with_commander = r.commander.is_some();
        let main = self.count(Board::Main)
            + if with_commander {
                self.count(Board::Commander)
            } else {
                0
            };
        let what = if with_commander {
            "The deck has"
        } else {
            "The main deck has"
        };
        let included = match r.commander {
            Some(CommanderStyle::Oathbreaker) => " (oathbreaker and signature spell included)",
            Some(_) => " (commander included)",
            None => "",
        };
        let needs = |n: u32| match r.max_main {
            Some(max) if max == r.min_main => format!("exactly {n}"),
            _ => format!("at least {n}"),
        };
        if main < r.min_main {
            out.push(deck_issue(
                IssueKind::TooFewCards {
                    count: main,
                    min: r.min_main,
                },
                format!(
                    "{what} {}{included}; {} decks need {}.",
                    plural(main, "card", "cards"),
                    self.name,
                    needs(r.min_main)
                ),
            ));
        }
        if let Some(max) = r.max_main.filter(|&max| main > max) {
            let limit = if max == r.min_main {
                format!("need exactly {max}")
            } else {
                format!("can have at most {max}")
            };
            out.push(deck_issue(
                IssueKind::TooManyCards { count: main, max },
                format!(
                    "{what} {}{included}; {} decks {limit}.",
                    plural(main, "card", "cards"),
                    self.name
                ),
            ));
        }

        let companion = self
            .companion_in_sideboard()
            .then(|| self.count(Board::Companion));
        let side = self.count(Board::Sideboard) + companion.unwrap_or(0);
        if let Some(max) = r.max_sideboard.filter(|&max| side > max) {
            let message = if max == 0 {
                format!(
                    "{} decks have no sideboard (this one has {}).",
                    self.name,
                    plural(side, "card", "cards")
                )
            } else {
                let note = if companion.is_some_and(|n| n > 0) {
                    " (companion included)"
                } else {
                    ""
                };
                format!(
                    "The sideboard has {}{note}; {} allows at most {max}.",
                    plural(side, "card", "cards"),
                    self.name
                )
            };
            out.push(deck_issue(
                IssueKind::SideboardTooLarge { count: side, max },
                message,
            ));
        }
    }

    fn commander_issues(&self, out: &mut Vec<Issue>) {
        let total: u32 = self.commanders.iter().map(|s| s.entry.quantity).sum();
        if total == 0 {
            out.push(deck_issue(
                IssueKind::MissingCommander,
                format!("{} decks need a commander.", self.name),
            ));
        } else if total > 2 {
            out.push(deck_issue(
                IssueKind::InvalidCommanders,
                format!("A deck can have at most two commanders (this one has {total})."),
            ));
        } else if total == 2 {
            match self.commanders.as_slice() {
                [a, b] if a.oracle() != b.oracle() => {
                    if let (Some(ca), Some(cb)) = (a.card, b.card)
                        && !valid_pair(ca, cb)
                    {
                        out.push(deck_issue(
                            IssueKind::InvalidCommanders,
                            format!(
                                "{} and {} can't be commanders together: two commanders \
                                 need a pairing ability such as Partner or Choose a Background.",
                                ca.name, cb.name
                            ),
                        ));
                    }
                }
                [a, ..] => out.push(deck_issue(
                    IssueKind::InvalidCommanders,
                    format!("{} can't be both of your commanders.", a.name()),
                )),
                [] => {}
            }
        }
    }

    fn oathbreaker_issues(&self, out: &mut Vec<Issue>) {
        // With an unknown card in the board, which role it plays is unknown.
        if self.commanders.iter().any(|s| s.card.is_none()) {
            return;
        }
        let count = |pred: fn(&Card) -> bool| -> u32 {
            self.commanders
                .iter()
                .filter(|s| s.card.is_some_and(pred))
                .map(|s| s.entry.quantity)
                .sum()
        };
        let walkers = count(|c| c.has_type("Planeswalker"));
        let spells = count(is_signature_spell);
        if walkers == 0 {
            out.push(deck_issue(
                IssueKind::MissingCommander,
                "Oathbreaker decks need an oathbreaker (a planeswalker in the commander board)."
                    .into(),
            ));
        } else if walkers > 1 {
            out.push(deck_issue(
                IssueKind::InvalidCommanders,
                format!(
                    "An Oathbreaker deck has exactly one oathbreaker (this one has {walkers})."
                ),
            ));
        }
        if spells == 0 {
            out.push(deck_issue(
                IssueKind::MissingCommander,
                "Oathbreaker decks need a signature spell (an instant or sorcery in the \
                 commander board)."
                    .into(),
            ));
        } else if spells > 1 {
            out.push(deck_issue(
                IssueKind::InvalidCommanders,
                format!(
                    "An Oathbreaker deck has exactly one signature spell (this one has {spells})."
                ),
            ));
        }
    }

    // -- per card ------------------------------------------------------------

    fn card_issues(&self) -> Vec<Issue> {
        let mut out = Vec::new();
        let mut seen: HashSet<(&str, Discriminant<IssueKind>)> = HashSet::new();
        for slot in self.slots {
            for issue in self.slot_issues(slot) {
                if seen.insert((slot.oracle(), std::mem::discriminant(&issue.kind))) {
                    out.push(issue);
                }
            }
        }
        out
    }

    fn slot_issues(&self, slot: &Slot) -> Vec<Issue> {
        let mut out = Vec::new();
        let Some(card) = slot.card else {
            out.push(slot.issue(
                IssueKind::UnknownCard,
                format!(
                    "A card in this deck isn't in the card catalog (printing {}).",
                    slot.entry.card_id
                ),
            ));
            return out;
        };
        let board = slot.entry.board;
        if board == Board::Commander && self.rules.commander.is_none() {
            out.push(slot.issue(
                IssueKind::UnexpectedCommander,
                format!(
                    "{} decks don't have commanders; move {} to the main deck.",
                    self.name, card.name
                ),
            ));
            return out;
        }

        let legal = self.legality_issue(slot, card, &mut out);
        if legal && board == Board::Commander {
            self.commander_card_issue(slot, card, &mut out);
        }
        if board == Board::Companion && !card.has_keyword("Companion") {
            out.push(slot.issue(
                IssueKind::InvalidCompanion,
                format!(
                    "{} doesn't have companion, so it can't be your companion.",
                    card.name
                ),
            ));
        }
        self.identity_issue(slot, card, &mut out);
        if legal {
            self.copies_issue(slot, card, &mut out);
        }
        if let Some(max) = max_mana_value(self.rules.format)
            && card.cmc > f64::from(max)
        {
            out.push(slot.issue(
                IssueKind::ManaValueTooHigh { max },
                format!(
                    "{} has mana value {}; {} allows at most {max}.",
                    card.name, card.cmc, self.name
                ),
            ));
        }
        out
    }

    /// Pushes the card's legality problem in this board, if any. Returns
    /// whether the card may be in the deck at all (false: banned or not
    /// legal, so other checks are moot).
    fn legality_issue(&self, slot: &Slot, card: &Card, out: &mut Vec<Issue>) -> bool {
        let in_commander = slot.entry.board == Board::Commander;
        match self.status(card) {
            Status::Legal => true,
            Status::Banned => {
                out.push(slot.issue(
                    IssueKind::Banned,
                    format!("{} is banned in {}.", card.name, self.name),
                ));
                false
            }
            // Pauper Commander's uncommon commanders aren't legal as cards.
            Status::NotLegal
                if in_commander
                    && self.rules.format == "paupercommander"
                    && self.uncommon.contains(&card.oracle_id) =>
            {
                true
            }
            Status::NotLegal => {
                out.push(slot.issue(
                    IssueKind::NotLegal,
                    format!("{} is not legal in {}.", card.name, self.name),
                ));
                false
            }
            Status::Restricted => match restricted_meaning(self.rules) {
                // The copy check reports it.
                Restricted::OneCopy => true,
                Restricted::NotAsCommander => {
                    if in_commander {
                        out.push(slot.issue(
                            IssueKind::NotACommander,
                            format!("{} is banned as a commander in {}.", card.name, self.name),
                        ));
                    }
                    true
                }
                Restricted::OnlyAsCommander => {
                    if in_commander {
                        true
                    } else {
                        out.push(slot.issue(
                            IssueKind::NotLegal,
                            format!(
                                "{} is legal in {} only as the commander.",
                                card.name, self.name
                            ),
                        ));
                        false
                    }
                }
            },
        }
    }

    fn commander_card_issue(&self, slot: &Slot, card: &Card, out: &mut Vec<Issue>) {
        let Some(style) = self.rules.commander else {
            return;
        };
        let not_a_commander = |message: String| slot.issue(IssueKind::NotACommander, message);
        if style == CommanderStyle::Oathbreaker {
            if !card.has_type("Planeswalker") && !is_signature_spell(card) {
                out.push(not_a_commander(format!(
                    "{} can't be an oathbreaker (a planeswalker) or a signature spell \
                     (an instant or sorcery).",
                    card.name
                )));
            }
            return;
        }
        let pauper = self.rules.format == "paupercommander";
        if card.is_background() && !card.says_can_be_commander() {
            let paired = self.commanders.iter().any(|other| {
                other.card.is_some_and(|o| {
                    o.oracle_id != card.oracle_id
                        && o.pair_abilities().contains(&Pairing::ChooseBackground)
                })
            });
            if !paired {
                out.push(not_a_commander(format!(
                    "{} is a Background: it can only be a commander alongside a creature \
                     with Choose a Background.",
                    card.name
                )));
                return;
            }
        } else if !card.can_lead(style, pauper) {
            let what = match (style, pauper) {
                (_, true) => "a creature",
                (CommanderStyle::Brawl, _) => "a legendary creature or planeswalker",
                _ => "a legendary creature",
            };
            out.push(not_a_commander(format!(
                "{} can't be your commander: {} commanders must be {what}.",
                card.name, self.name
            )));
            return;
        }
        if pauper && !self.uncommon.contains(&card.oracle_id) {
            out.push(not_a_commander(format!(
                "{} was never printed at uncommon, so it can't be your commander in {}.",
                card.name, self.name
            )));
        }
    }

    fn identity_issue(&self, slot: &Slot, card: &Card, out: &mut Vec<Issue>) {
        let Some(identity) = self.identity else {
            return;
        };
        let style = self.rules.commander;
        let checked = match slot.entry.board {
            Board::Main | Board::Sideboard | Board::Companion => true,
            // The oathbreaker sets the identity; the signature spell must
            // fit it. Commanders set it themselves.
            Board::Commander => {
                style == Some(CommanderStyle::Oathbreaker) && !card.has_type("Planeswalker")
            }
            Board::Maybe => false,
        };
        if !checked || card.identity & !identity == 0 {
            return;
        }
        if self.brawl_basic.is_some_and(|name| name == card.name) {
            return;
        }
        let leader = if style == Some(CommanderStyle::Oathbreaker) {
            "oathbreaker"
        } else {
            "commander"
        };
        out.push(slot.issue(
            IssueKind::OutsideColorIdentity,
            format!(
                "{} ({}) is outside your {leader}'s color identity ({}).",
                card.name,
                color_names(card.identity),
                color_names(identity)
            ),
        ));
    }

    fn copies_issue(&self, slot: &Slot, card: &Card, out: &mut Vec<Issue>) {
        let count = self.copies.get(slot.oracle()).copied().unwrap_or(0);
        if self.status(card) == Status::Restricted
            && restricted_meaning(self.rules) == Restricted::OneCopy
        {
            if count > 1 {
                out.push(slot.issue(
                    IssueKind::Restricted { count },
                    format!(
                        "{} is restricted in {}: a deck can have only one copy (this one has {count}).",
                        card.name, self.name
                    ),
                ));
            }
            return;
        }
        let (max, message) = match card.copy_rule() {
            CopyRule::Unlimited => return,
            CopyRule::UpTo(max) => (
                max,
                format!(
                    "A deck can have at most {max} cards named {} (this one has {count}).",
                    card.name
                ),
            ),
            CopyRule::Format if self.rules.max_copies == 1 => (
                1,
                format!(
                    "{} is a singleton format: {} appears {count} times.",
                    self.name, card.name
                ),
            ),
            CopyRule::Format => (
                self.rules.max_copies,
                format!(
                    "{} allows at most {} copies of {} (this deck has {count}).",
                    self.name, self.rules.max_copies, card.name
                ),
            ),
        };
        if count > max {
            out.push(slot.issue(IssueKind::TooManyCopies { count, max }, message));
        }
    }
}

fn is_signature_spell(card: &Card) -> bool {
    card.has_type("Instant") || card.has_type("Sorcery")
}

/// The commanders' combined color identity (the oathbreaker's alone in
/// Oathbreaker); `None` without a known commander.
fn commander_identity(style: CommanderStyle, commanders: &[&Slot]) -> Option<u8> {
    if commanders.is_empty() || commanders.iter().any(|s| s.card.is_none()) {
        return None;
    }
    let leaders: Vec<&Card> = commanders
        .iter()
        .filter_map(|s| s.card)
        .filter(|c| style != CommanderStyle::Oathbreaker || c.has_type("Planeswalker"))
        .collect();
    if leaders.is_empty() {
        return None;
    }
    Some(leaders.iter().fold(0, |mask, c| mask | c.identity))
}
