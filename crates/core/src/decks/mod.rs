//! Decks: create, edit, list, import/export as text, legality.
//!
//! Stored in the user database ([`crate::db::open_user`]); every function
//! takes a user connection. Writes follow the sync conventions documented
//! on the user schema in [`crate::db`] (UUIDv7 ids, ms timestamps, soft
//! deletes, revive-on-re-add) and bump the deck's `updated_at`.

use rusqlite::Connection;

use crate::decklist::{Exported, ImportReport, Style};
use crate::legality;
use crate::model::{Board, CardSummary};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// No live (non-deleted) deck with this id.
    #[error("deck not found: {0}")]
    NotFound(String),
    /// The printing id isn't in the catalog.
    #[error("card not found in the catalog: {0}")]
    UnknownCard(String),
    #[error("unknown format `{0}`")]
    UnknownFormat(String),
    /// [`set_printing`] to a printing of a different card.
    #[error("{0} is a printing of a different card")]
    DifferentCard(String),
    #[error(transparent)]
    Legality(#[from] legality::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deck {
    pub id: String,
    pub name: String,
    /// Key from [`crate::model::format::ALL`].
    pub format: Option<String>,
    pub description: String,
    /// Unix ms.
    pub created_at: i64,
    pub updated_at: i64,
}

/// A deck in a deck list view.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckSummary {
    pub deck: Deck,
    /// Main deck plus commander board.
    pub main_count: u32,
    pub sideboard_count: u32,
    /// Union of the color identities of main, commander and companion cards
    /// ([`crate::model::color`] bitmask).
    pub color_identity: u8,
    /// Art for a tile: the first commander, else the main deck's most
    /// numerous non-land card; `art_crop` URL.
    pub cover_image: Option<String>,
}

/// One slot of a deck: a printing on a board, with catalog data.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckCard {
    /// Row id in `deck_cards`.
    pub id: String,
    pub board: Board,
    pub quantity: u32,
    /// The stored printing id.
    pub card_id: String,
    pub oracle_id: String,
    /// The stored printing, or the card's default printing if that one has
    /// left the catalog; `None` if the card isn't in the catalog at all.
    pub card: Option<CardSummary>,
    pub cmc: f64,
    pub colors: u8,
    pub color_identity: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeckList {
    pub deck: Deck,
    /// Ordered by [`Board::ALL`], then by name.
    pub cards: Vec<DeckCard>,
}

impl DeckList {
    /// Total quantity on `board`.
    pub fn count(&self, board: Board) -> u32 {
        self.cards
            .iter()
            .filter(|c| c.board == board)
            .map(|c| c.quantity)
            .sum()
    }
}

/// Fields to change in [`update_deck`]; `None` leaves a field alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeckUpdate {
    pub name: Option<String>,
    /// `Some(None)` clears the format.
    pub format: Option<Option<String>>,
    pub description: Option<String>,
}

/// Create an empty deck. `format` must be a key of
/// [`crate::model::format::ALL`] (case-insensitive; stored lowercase).
pub fn create_deck(conn: &Connection, name: &str, format: Option<&str>) -> Result<Deck, Error> {
    let _ = (conn, name, format);
    todo!("decks::create_deck")
}

pub fn update_deck(conn: &Connection, id: &str, update: &DeckUpdate) -> Result<Deck, Error> {
    let _ = (conn, id, update);
    todo!("decks::update_deck")
}

/// Soft-delete a deck and its cards.
pub fn delete_deck(conn: &Connection, id: &str) -> Result<(), Error> {
    let _ = (conn, id);
    todo!("decks::delete_deck")
}

/// Copy a deck and its cards under a new name.
pub fn duplicate_deck(conn: &Connection, id: &str, name: &str) -> Result<Deck, Error> {
    let _ = (conn, id, name);
    todo!("decks::duplicate_deck")
}

/// Every live deck, most recently updated first.
pub fn list_decks(conn: &Connection) -> Result<Vec<DeckSummary>, Error> {
    let _ = conn;
    todo!("decks::list_decks")
}

/// A deck with its cards, or `None` if there's no live deck with this id.
pub fn deck(conn: &Connection, id: &str) -> Result<Option<DeckList>, Error> {
    let _ = (conn, id);
    todo!("decks::deck")
}

/// Add `delta` copies of a printing to a board (negative removes; the
/// quantity never goes below 0, and 0 soft-deletes the slot). Returns the
/// new quantity.
pub fn add_card(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    delta: i32,
) -> Result<u32, Error> {
    let _ = (conn, deck_id, board, card_id, delta);
    todo!("decks::add_card")
}

/// Set a slot's quantity (0 soft-deletes it).
pub fn set_quantity(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    quantity: u32,
) -> Result<(), Error> {
    let _ = (conn, deck_id, board, card_id, quantity);
    todo!("decks::set_quantity")
}

/// Move up to `quantity` copies of a printing from one board to another.
pub fn move_card(
    conn: &Connection,
    deck_id: &str,
    card_id: &str,
    from: Board,
    to: Board,
    quantity: u32,
) -> Result<(), Error> {
    let _ = (conn, deck_id, card_id, from, to, quantity);
    todo!("decks::move_card")
}

/// Swap a slot's printing for another printing of the same card, merging
/// quantities if the new printing is already on that board.
pub fn set_printing(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    new_card_id: &str,
) -> Result<(), Error> {
    let _ = (conn, deck_id, board, card_id, new_card_id);
    todo!("decks::set_printing")
}

/// Create a deck from a text deck list ([`crate::decklist`]). The deck is
/// named `name`, else the list's own name, else "Imported deck". Unreadable
/// and unknown lines are skipped and reported. All or nothing: on an error
/// no deck is created.
pub fn import_text(
    conn: &Connection,
    name: Option<&str>,
    text: &str,
    format: Option<&str>,
) -> Result<(Deck, ImportReport), Error> {
    let _ = (conn, name, text, format);
    todo!("decks::import_text")
}

/// Replace a deck's cards with a text deck list's, keeping the deck itself.
pub fn replace_from_text(conn: &Connection, deck_id: &str, text: &str) -> Result<ImportReport, Error> {
    let _ = (conn, deck_id, text);
    todo!("decks::replace_from_text")
}

/// The deck as text, cards within a board sorted by name.
pub fn export_text(conn: &Connection, deck_id: &str, style: Style) -> Result<Exported, Error> {
    let _ = (conn, deck_id, style);
    todo!("decks::export_text")
}

/// The deck's legality problems in its format (empty when it has none, or
/// when the deck has no format).
pub fn check_legality(conn: &Connection, deck_id: &str) -> Result<Vec<legality::Issue>, Error> {
    let _ = (conn, deck_id);
    todo!("decks::check_legality")
}
