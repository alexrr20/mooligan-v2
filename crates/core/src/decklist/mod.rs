//! Card lists as text: parsing, resolving names against the catalog, and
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
//!
//! Also accepted: `// Sideboard`-style comment headers (Moxfield),
//! `Creatures (20)` category headings, `4 x` quantities and a missing
//! quantity (1), TappedOut's `*CMDR*`, and Archidekt's `^Label^` suffixes. A
//! blank line right after a `Commander`/`Companion` block returns to the main
//! deck.
//!
//! **Categories** ([`crate::category`]) come after the printing, the way the
//! deck sites have them:
//!
//! ```text
//! 1x Cultivate (m21) 177 [Ramp,Lands matter]
//! 1x Duress (m21) 96 *F* [Sideboard,Discard]
//! 1 Cultivate (M21) 177 #Ramp #!Lands matter
//! ```
//!
//! Archidekt's are in brackets. The first may name a board instead, and each may
//! have options in braces (`[Commander{top}]`). Moxfield's tags each follow a
//! `#`, or `#!` for those the user has in every deck. With a space after it, `#`
//! starts a comment.
//!
//! **CSV**: a table with a header, as collection apps export them. These also
//! say the condition and language of the copies, and often the Scryfall id.
//! [`parse`] tells them from the rest by the header; see the `csv` module for
//! the columns it knows.

mod csv;
mod exporter;
mod parser;
mod resolver;
#[cfg(test)]
mod tests;

use std::path::Path;

use rusqlite::Connection;

use crate::model::{Board, Condition, Finish};

use exporter::List;
pub use parser::MAX_QUANTITY;
pub(crate) use parser::header_board;

/// MTG Arena set codes that differ from Scryfall's, as (Arena, Scryfall),
/// lowercase. Arena calls Dominaria `DAR`; Alchemy's yearly codes (`Y22`,
/// …) span several Scryfall sets and aren't mapped: lines naming them fall
/// back to the card's default printing.
const ARENA_SET_CODES: &[(&str, &str)] = &[("dar", "dom")];

/// Scryfall's code for a set code as written in a list (lowercase).
fn scryfall_set_code(code: &str) -> &str {
    ARENA_SET_CODES
        .iter()
        .find(|(arena, _)| *arena == code)
        .map_or(code, |(_, scryfall)| scryfall)
}

/// Arena's code for a Scryfall set code (lowercase).
fn arena_set_code(code: &str) -> &str {
    ARENA_SET_CODES
        .iter()
        .find(|(_, scryfall)| *scryfall == code)
        .map_or(code, |(arena, _)| arena)
}

/// What card lists call a card of this layout: a split card by its whole name,
/// others with more than one part by the front one.
pub(crate) fn listed_name(layout: &str, name: &str) -> String {
    exporter::arena_name(layout, name)
}

/// Which text format to export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Section headers and `(SET) number` printings; front-face names for
    /// double-faced and adventure cards, `A // B` for split cards.
    Arena,
    /// Names only, main deck, blank line, sideboard; `A/B` for split cards.
    /// Commander and companion go in the sideboard, like MTGO does.
    Mtgo,
    /// One line for each card, which also names its board, finish and
    /// categories: `1x Duress (m21) 96 *F* [Sideboard,Discard]`.
    Archidekt,
    /// [`Style::Arena`] with finishes, categories as tags, and Scryfall's set
    /// codes: `1 Duress (M21) 96 *F* #Discard`.
    Moxfield,
    /// A table for spreadsheets and other collection apps, with everything
    /// that's known of the copies. The headers are ones ManaBox knows.
    Csv,
}

impl Style {
    /// Whether it always says what finish the cards are in.
    pub fn has_finishes(self) -> bool {
        matches!(self, Style::Archidekt | Style::Moxfield | Style::Csv)
    }
}

/// One card line of a parsed list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedEntry {
    /// 1-based line number in the input.
    pub line: usize,
    pub board: Board,
    pub quantity: u32,
    /// As written (trimmed).
    pub name: String,
    /// Lowercase, as written in `(SET)`.
    pub set_code: Option<String>,
    /// CSV only. A file may give both, one, or what could be either in both.
    pub set_name: Option<String>,
    pub collector_number: Option<String>,
    /// CSV only: the printing's id, lowercase.
    pub scryfall_id: Option<String>,
    /// From a `*F*` (foil) or `*E*` (etched) marker; `None` when absent.
    pub finish: Option<Finish>,
    /// CSV only.
    pub condition: Option<Condition>,
    /// CSV only: a Scryfall language code.
    pub lang: Option<String>,
    /// What it's in the deck for ([`crate::category`]), as written. Not those
    /// that name a board.
    pub categories: Vec<String>,
}

impl ParsedEntry {
    /// Whether it names a printing or a set, and not just a card.
    pub fn names_printing(&self) -> bool {
        self.set_code.is_some() || self.set_name.is_some() || self.scryfall_id.is_some()
    }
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
    csv::parse(text).unwrap_or_else(|| parser::parse(text))
}

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A CSV file whose header has no names of cards. Read as anything else,
    /// every line of it would be a card that doesn't exist.
    #[error("the first line has to name the columns, such as Quantity, Name and Set code")]
    NoHeader,
    /// Replacing a deck or the collection with it would just empty them.
    #[error("there are no cards in it")]
    NoCards,
}

/// The text of a card list in a file, for [`parse`]. Files from Windows
/// programs may not be in UTF-8.
pub fn read_file(path: &Path) -> Result<String, FileError> {
    let text = decode(&std::fs::read(path)?);
    let csv = (path.extension()).is_some_and(|e| e.eq_ignore_ascii_case("csv"));
    if csv && !csv::is_csv(&text) {
        return Err(FileError::NoHeader);
    }
    let list = parse(&text);
    if list.entries.is_empty() && list.errors.is_empty() {
        return Err(FileError::NoCards);
    }
    Ok(text)
}

/// UTF-8, UTF-16 if it's marked as such, or else Latin-1.
fn decode(bytes: &[u8]) -> String {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let (units, _) = bytes.as_chunks::<2>();
        String::from_utf16_lossy(&units.iter().map(|u| unit(*u)).collect::<Vec<_>>())
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => bytes.iter().copied().map(char::from).collect(),
        },
    }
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
    /// `false` when the line named a printing (`(SET) 123`, or a Scryfall id) that isn't in
    /// the catalog and the card's default printing was used instead. (When
    /// only the number is unknown, the set's preferred printing is used,
    /// still `false`.)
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
/// A Scryfall id in the catalog is that printing, whatever else the line
/// says. With `(SET) number` the printing is that one when it exists; with only
/// `(SET)` (or the set's name), the preferred printing in that set; otherwise the card's default
/// printing ([`crate::search::default_printing`]). Tokens and other extras
/// only match when nothing else does.
///
/// Arena's own set codes are understood (`DAR` is Scryfall's `dom`), and
/// Alchemy's `A-Name` falls back to `Name` when the catalog lacks the
/// rebalanced card. Same-named cards (folding drops punctuation, so "Lava
/// Axe" meets the playtest "Lava, Axe") prefer the one printed in the named
/// set, then the one written exactly so, then one legal somewhere.
pub fn resolve(conn: &Connection, list: &ParsedList) -> rusqlite::Result<Resolved> {
    resolver::resolve(conn, list)
}

/// A line to export.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportEntry {
    pub board: Board,
    /// Scryfall printing id.
    pub card_id: String,
    /// Used when `card_id` is no longer in the catalog: the card's default
    /// printing is exported instead.
    pub oracle_id: String,
    pub quantity: u32,
    /// Written as `*F*` / `*E*` in every style but MTGO's; `None` or nonfoil
    /// writes nothing. [`Style::Csv`] always says it.
    pub finish: Option<Finish>,
    /// Only written in [`Style::Csv`].
    pub condition: Option<Condition>,
    /// A Scryfall language code. Only written in [`Style::Csv`].
    pub lang: Option<String>,
    /// Only written in [`Style::Archidekt`], [`Style::Moxfield`] and
    /// [`Style::Csv`].
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Exported {
    pub text: String,
    /// `card_id`s left out because neither the printing nor any printing of
    /// its Oracle card is in the catalog.
    pub missing: Vec<String>,
}

/// Write `entries` as a deck list in `style`, boards in the order the
/// format expects (in the given order in a CSV), cards within a board in the
/// given order (callers sort).
/// `name` adds an Arena `About`/`Name` header (ignored for the others).
/// Lines that come out identical are merged (MTGO lists two printings of a
/// card as one line); entries with quantity 0 are skipped.
/// [`Board::Maybe`] isn't written in MTGO style.
///
/// In [`Style::Csv`] the columns for the condition, language, board and
/// categories are left out if no entry has one (or one other than the main
/// deck).
pub fn export(
    conn: &Connection,
    name: Option<&str>,
    entries: &[ExportEntry],
    style: Style,
) -> rusqlite::Result<Exported> {
    match style {
        Style::Arena => exporter::list(conn, name, entries, List::Arena),
        Style::Mtgo => exporter::list(conn, name, entries, List::Mtgo),
        Style::Archidekt => exporter::list(conn, name, entries, List::Archidekt),
        Style::Moxfield => exporter::list(conn, name, entries, List::Moxfield),
        Style::Csv => exporter::table(conn, entries),
    }
}

/// A line of a list that asked for more copies than there were to take.
#[derive(Debug, Clone, PartialEq)]
pub struct ShortLine {
    pub line: ResolvedEntry,
    /// Copies imported, fewer than the line's.
    pub added: u32,
    /// Copies in the collection of the printing and finish the line names.
    pub owned: u32,
}

/// What an import into a deck, the collection or a group did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ImportReport {
    /// Total quantity of cards added.
    pub cards_added: u32,
    /// Lines naming cards that aren't in the catalog (not imported).
    pub unresolved: Vec<ParsedEntry>,
    /// Lines that couldn't be parsed (not imported).
    pub errors: Vec<LineError>,
    /// Imported with another printing (the default one, unless copies the user
    /// has were asked for) because the named one wasn't found.
    pub inexact: Vec<ResolvedEntry>,
    /// Lines the collection doesn't have enough copies for, or has no more
    /// that aren't in the group already. Only when importing into a group from
    /// the collection.
    pub short: Vec<ShortLine>,
}
