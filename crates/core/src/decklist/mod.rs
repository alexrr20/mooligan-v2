//! Plain-text deck lists: parsing, resolving names against the catalog, and
//! exporting, in the formats people paste between apps.
//!
//! **Arena** (MTG Arena's import/export; Moxfield, Archidekt and others
//! accept it):
//!
//! ```text
//! About
//! Name Mono-Red Aggro
//!
//! Commander
//! 1 Krenko, Mob Boss (DDT) 52
//!
//! Deck
//! 4 Lightning Bolt (M10) 146
//! 4 Monastery Swiftspear
//!
//! Sideboard
//! 2 Duress (M21) 96
//! ```
//!
//! **MTGO** (Magic Online's `.txt` export): `4 Lightning Bolt` lines, the
//! main deck, then a blank line, then the sideboard. No set codes.
//!
//! [`parse`] accepts both and the usual variants: section headers (`Deck`,
//! `Main`, `Mainboard`, `Sideboard`, `SB:`/`Sideboard:` headers and line
//! prefixes, `Commander`, `Companion`, `Maybeboard`/`Considering`), `4x`
//! quantities, `(SET) 123` printings, `*F*`/`*E*` finish markers, `//` and
//! `#` comments. Without any header, a blank line after main-deck cards
//! starts the sideboard (MTGO).

use rusqlite::Connection;

use crate::model::{Board, Finish};

/// Which text format to export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Section headers and `(SET) number` printings; front-face names for
    /// double-faced and adventure cards, `A // B` for split cards.
    Arena,
    /// Names only, main deck, blank line, sideboard; `A/B` for split cards.
    /// Commander and companion go in the sideboard, like MTGO does.
    Mtgo,
}

/// One card line of a parsed list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedEntry {
    /// 1-based line number in the input.
    pub line: usize,
    pub board: Board,
    pub quantity: u32,
    /// As written (trimmed).
    pub name: String,
    /// Lowercase, as written in `(SET)`.
    pub set_code: Option<String>,
    pub collector_number: Option<String>,
    /// From a `*F*` (foil) or `*E*` (etched) marker; `None` when absent.
    pub finish: Option<Finish>,
}

/// A line [`parse`] couldn't read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineError {
    /// 1-based.
    pub line: usize,
    pub text: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedList {
    /// From an Arena `About` / `Name …` header, if present.
    pub name: Option<String>,
    /// In input order. The same card may appear more than once.
    pub entries: Vec<ParsedEntry>,
    pub errors: Vec<LineError>,
}

/// Parse a deck list in any of the supported formats. Never fails: lines it
/// can't read go to [`ParsedList::errors`].
pub fn parse(text: &str) -> ParsedList {
    let _ = text;
    todo!("decklist::parse")
}

/// A parsed line matched to a printing in the catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedEntry {
    pub entry: ParsedEntry,
    /// Scryfall printing id.
    pub card_id: String,
    /// `coalesce(cards.oracle_id, cards.id)`.
    pub oracle_id: String,
    /// The card's canonical name in the catalog.
    pub name: String,
    /// `false` when the line named a printing (`(SET) 123`) that isn't in
    /// the catalog and the card's default printing was used instead.
    pub printing_matched: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub entries: Vec<ResolvedEntry>,
    /// Lines whose card name matched nothing in the catalog.
    pub unresolved: Vec<ParsedEntry>,
}

/// Match every entry of `list` to a printing in the catalog.
///
/// Names match case-, accent- and punctuation-insensitively
/// ([`crate::model::text::fold`]), on the full name (`Fire // Ice`,
/// `Fire/Ice`) or the front face (`Delver of Secrets`, `Bonecrusher Giant`).
/// With `(SET) number` the printing is that one when it exists; with only
/// `(SET)`, the preferred printing in that set; otherwise the card's default
/// printing ([`crate::search::default_printing`]). Tokens and other extras
/// only match when nothing else does.
pub fn resolve(conn: &Connection, list: &ParsedList) -> rusqlite::Result<Resolved> {
    let _ = (conn, list);
    todo!("decklist::resolve")
}

/// A line to export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportEntry {
    pub board: Board,
    /// Scryfall printing id.
    pub card_id: String,
    /// Used when `card_id` is no longer in the catalog: the card's default
    /// printing is exported instead.
    pub oracle_id: String,
    pub quantity: u32,
    /// Written as `*F*` / `*E*` in [`Style::Arena`]; `None` or nonfoil
    /// writes nothing.
    pub finish: Option<Finish>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exported {
    pub text: String,
    /// `card_id`s left out because neither the printing nor any printing of
    /// its Oracle card is in the catalog.
    pub missing: Vec<String>,
}

/// Write `entries` as a deck list in `style`, boards in the order the
/// format expects, cards within a board in the given order (callers sort).
/// `name` adds an Arena `About`/`Name` header (ignored for MTGO).
/// [`Board::Maybe`] is only written in Arena style (as `Maybeboard`).
pub fn export(
    conn: &Connection,
    name: Option<&str>,
    entries: &[ExportEntry],
    style: Style,
) -> rusqlite::Result<Exported> {
    let _ = (conn, name, entries, style);
    todo!("decklist::export")
}

/// What an import into a deck or the collection did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportReport {
    /// Total quantity of cards added.
    pub cards_added: u32,
    /// Lines naming cards that aren't in the catalog (not imported).
    pub unresolved: Vec<ParsedEntry>,
    /// Lines that couldn't be parsed (not imported).
    pub errors: Vec<LineError>,
    /// Imported with the default printing because the named one wasn't found.
    pub inexact: Vec<ResolvedEntry>,
}
