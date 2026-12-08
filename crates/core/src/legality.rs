//! Deck legality: construction rules per format (deck size, sideboard size,
//! copy limits, singleton, commander rules, color identity) plus each card's
//! legality from the catalog's legality masks.
//!
//! Works on plain [`Entry`] lists, so it doesn't care where a deck is
//! stored; [`crate::decks::check_legality`] feeds it a saved deck.

use rusqlite::Connection;

use crate::model::Board;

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

/// Rules for a format key, `None` if the format is unknown.
pub fn rules(format: &str) -> Option<FormatRules> {
    let _ = format;
    todo!("legality::rules")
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
    TooFewCards { count: u32, min: u32 },
    TooManyCards { count: u32, max: u32 },
    SideboardTooLarge { count: u32, max: u32 },
    /// The card isn't legal in the format at all.
    NotLegal,
    Banned,
    /// Restricted card with more than one copy.
    Restricted { count: u32 },
    TooManyCopies { count: u32, max: u32 },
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
    let _ = (conn, format, entries);
    todo!("legality::check")
}
