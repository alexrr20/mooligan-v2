//! Decks: create, edit, list, import/export as text, legality.
//!
//! Stored in the user database ([`crate::db::open_user`]); every function
//! takes a user connection. Writes follow the sync conventions documented
//! on the user schema in [`crate::db`] (UUIDv7 ids, ms timestamps, soft
//! deletes, revive-on-re-add) and bump the deck's `updated_at`.
//!
//! Functions that write more than one row run in a transaction of their own
//! (`unchecked_transaction`), so they must not be called while the
//! connection is already inside one.

#[cfg(test)]
pub(crate) mod tests;

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::cards::{SUMMARY_COLUMNS, summary_row};
use crate::decklist::{
    self, ExportEntry, Exported, ImportReport, ParsedList, Resolved, ResolvedEntry, Style,
};
use crate::ids;
use crate::legality;
use crate::model::{Board, CardSummary, format, text};
use crate::search;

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
    let format = format.map(normalize_format).transpose()?;
    let deck = new_deck(name, format, String::new());
    insert_deck(conn, &deck)?;
    Ok(deck)
}

pub fn update_deck(conn: &Connection, id: &str, update: &DeckUpdate) -> Result<Deck, Error> {
    let mut deck = live_deck(conn, id)?;
    if let Some(name) = &update.name {
        deck.name.clone_from(name);
    }
    if let Some(f) = &update.format {
        deck.format = f.as_deref().map(normalize_format).transpose()?;
    }
    if let Some(d) = &update.description {
        deck.description.clone_from(d);
    }
    deck.updated_at = next_updated_at(deck.updated_at);
    conn.execute(
        "UPDATE decks SET name = ?2, format = ?3, description = ?4, updated_at = ?5
         WHERE id = ?1",
        params![
            deck.id,
            deck.name,
            deck.format,
            deck.description,
            deck.updated_at
        ],
    )?;
    Ok(deck)
}

/// Soft-delete a deck and its cards.
pub fn delete_deck(conn: &Connection, id: &str) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, id)?;
    let now = ids::now_ms();
    tx.execute(
        "UPDATE deck_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE deck_id = ?1 AND deleted_at IS NULL",
        params![id, now],
    )?;
    tx.execute(
        "UPDATE decks SET deleted_at = ?2, updated_at = max(?2, updated_at + 1) WHERE id = ?1",
        params![id, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// Copy a deck and its cards under a new name.
pub fn duplicate_deck(conn: &Connection, id: &str, name: &str) -> Result<Deck, Error> {
    let tx = conn.unchecked_transaction()?;
    let source = live_deck(&tx, id)?;
    let deck = new_deck(name, source.format, source.description);
    insert_deck(&tx, &deck)?;
    let slots: Vec<(String, String, String, u32)> = tx
        .prepare(
            "SELECT board, card_id, oracle_id, quantity FROM deck_cards
             WHERE deck_id = ?1 AND deleted_at IS NULL",
        )?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    // Copied by key, so boards written by a newer version survive the copy.
    for (board, card_id, oracle_id, quantity) in slots {
        insert_slot(
            &tx,
            &deck.id,
            &board,
            &card_id,
            &oracle_id,
            quantity,
            deck.created_at,
        )?;
    }
    tx.commit()?;
    Ok(deck)
}

/// Every live deck, most recently updated first.
pub fn list_decks(conn: &Connection) -> Result<Vec<DeckSummary>, Error> {
    let mut summaries: Vec<DeckSummary> = conn
        .prepare_cached(&format!(
            "SELECT {DECK_COLUMNS} FROM decks WHERE deleted_at IS NULL
             ORDER BY updated_at DESC, id DESC"
        ))?
        .query_map([], deck_row)?
        .map(|deck| {
            Ok(DeckSummary {
                deck: deck?,
                main_count: 0,
                sideboard_count: 0,
                color_identity: 0,
                cover_image: None,
            })
        })
        .collect::<rusqlite::Result<_>>()?;
    let index: HashMap<String, usize> = summaries
        .iter()
        .enumerate()
        .map(|(i, s)| (s.deck.id.clone(), i))
        .collect();

    // Every counted slot of every live deck in one query; a few thousand
    // rows for dozens of decks, aggregated below.
    let rows: Vec<TileRow> = conn
        .prepare_cached(
            "SELECT dc.deck_id, dc.board, dc.quantity, dc.oracle_id,
                    c.id IS NOT NULL, c.name, c.type_line, c.color_identity, i.art_crop
             FROM deck_cards dc
             JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
             LEFT JOIN cards c ON c.id = dc.card_id
             LEFT JOIN card_images i ON i.card_id = dc.card_id
             WHERE dc.deleted_at IS NULL AND dc.board != 'maybe'",
        )?
        .query_map([], tile_row)?
        .collect::<Result<_, _>>()?;

    let mut covers: Vec<Covers> = vec![Covers::default(); summaries.len()];
    for mut row in rows {
        let (Some(&i), Some(board)) = (index.get(&row.deck_id), Board::from_key(&row.board)) else {
            continue;
        };
        if !row.in_catalog
            && let Some(f) = fallback_facts(conn, &row.oracle_id)?
        {
            row.name = Some(f.summary.name);
            row.type_line = f.summary.type_line;
            row.color_identity = Some(f.color_identity);
            row.art_crop = f.art_crop;
        }
        let s = &mut summaries[i];
        match board {
            Board::Main | Board::Commander => s.main_count += row.quantity,
            Board::Sideboard => s.sideboard_count += row.quantity,
            Board::Companion | Board::Maybe => {}
        }
        if matches!(board, Board::Main | Board::Commander | Board::Companion) {
            s.color_identity |= row.color_identity.unwrap_or(0);
        }
        covers[i].consider(board, &row);
    }
    for (s, c) in summaries.iter_mut().zip(covers) {
        s.cover_image = c.image();
    }
    Ok(summaries)
}

/// A deck with its cards, or `None` if there's no live deck with this id.
pub fn deck(conn: &Connection, id: &str) -> Result<Option<DeckList>, Error> {
    let Some(deck) = find_deck(conn, id)? else {
        return Ok(None);
    };
    let cards = deck_cards(conn, id)?;
    Ok(Some(DeckList { deck, cards }))
}

/// Add `delta` copies of a printing to a board (negative removes; the
/// quantity never goes below 0, and 0 soft-deletes the slot). Returns the
/// new quantity.
///
/// The printing must be in the catalog unless the slot already holds it
/// (so copies of a printing that left the catalog can still be removed).
pub fn add_card(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    delta: i32,
) -> Result<u32, Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let current = live_quantity(&tx, deck_id, board, card_id)?;
    let quantity =
        u32::try_from((i64::from(current) + i64::from(delta)).max(0)).unwrap_or(u32::MAX);
    if set_slot(&tx, deck_id, board, card_id, quantity, None)? {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(quantity)
}

/// Set a slot's quantity (0 soft-deletes it).
pub fn set_quantity(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    quantity: u32,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    if set_slot(&tx, deck_id, board, card_id, quantity, None)? {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(())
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
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let source = slot_row(&tx, deck_id, from.as_str(), card_id)?.filter(|r| r.live);
    let Some(source) = source.filter(|_| from != to && quantity > 0) else {
        return Ok(());
    };
    let moved = quantity.min(source.quantity);
    set_slot(
        &tx,
        deck_id,
        from,
        card_id,
        source.quantity - moved,
        Some(&source.oracle_id),
    )?;
    let target = live_quantity(&tx, deck_id, to, card_id)?;
    set_slot(
        &tx,
        deck_id,
        to,
        card_id,
        target.saturating_add(moved),
        Some(&source.oracle_id),
    )?;
    touch_deck(&tx, deck_id)?;
    tx.commit()?;
    Ok(())
}

/// Swap a slot's printing for another printing of the same card, merging
/// quantities if the new printing is already on that board.
///
/// A no-op when the slot is empty or the printing is the same.
pub fn set_printing(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    new_card_id: &str,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let new_oracle = catalog_oracle(&tx, new_card_id)?
        .ok_or_else(|| Error::UnknownCard(new_card_id.to_string()))?;
    let source = slot_row(&tx, deck_id, board.as_str(), card_id)?.filter(|r| r.live);
    let Some(source) = source.filter(|_| card_id != new_card_id) else {
        return Ok(());
    };
    if source.oracle_id != new_oracle {
        return Err(Error::DifferentCard(new_card_id.to_string()));
    }
    set_slot(&tx, deck_id, board, card_id, 0, Some(&source.oracle_id))?;
    let target = live_quantity(&tx, deck_id, board, new_card_id)?;
    let quantity = target.saturating_add(source.quantity);
    set_slot(
        &tx,
        deck_id,
        board,
        new_card_id,
        quantity,
        Some(&new_oracle),
    )?;
    touch_deck(&tx, deck_id)?;
    tx.commit()?;
    Ok(())
}

/// Create a deck from a text deck list ([`crate::decklist`]). The deck is
/// named `name`, else the list's own name, else "Imported deck". Unreadable
/// and unknown lines are skipped and reported. All or nothing: on an error
/// no deck is created.
///
/// Lines naming the same printing on the same board are merged into one
/// slot.
pub fn import_text(
    conn: &Connection,
    name: Option<&str>,
    text: &str,
    format: Option<&str>,
) -> Result<(Deck, ImportReport), Error> {
    let format = format.map(normalize_format).transpose()?;
    let list = decklist::parse(text);
    let mut resolved = decklist::resolve(conn, &list)?;
    promote_commanders(conn, format.as_deref(), &mut resolved.entries)?;
    let slots = merge_slots(&resolved.entries);
    let name = non_blank(name)
        .or_else(|| non_blank(list.name.as_deref()))
        .unwrap_or("Imported deck");

    let tx = conn.unchecked_transaction()?;
    let deck = new_deck(name, format, String::new());
    insert_deck(&tx, &deck)?;
    for s in &slots {
        let board = s.board.as_str();
        insert_slot(
            &tx,
            &deck.id,
            board,
            &s.card_id,
            &s.oracle_id,
            s.quantity,
            deck.created_at,
        )?;
    }
    tx.commit()?;
    Ok((deck, import_report(list, resolved)))
}

/// Replace a deck's cards with a text deck list's, keeping the deck itself.
///
/// Slots the list keeps are updated in place (so unchanged slots aren't
/// rewritten); the others are soft-deleted.
pub fn replace_from_text(
    conn: &Connection,
    deck_id: &str,
    text: &str,
) -> Result<ImportReport, Error> {
    let deck = live_deck(conn, deck_id)?;
    let list = decklist::parse(text);
    let mut resolved = decklist::resolve(conn, &list)?;
    promote_commanders(conn, deck.format.as_deref(), &mut resolved.entries)?;
    let slots = merge_slots(&resolved.entries);
    let keep: HashSet<(&str, &str)> = slots
        .iter()
        .map(|s| (s.board.as_str(), s.card_id.as_str()))
        .collect();

    let tx = conn.unchecked_transaction()?;
    let live: Vec<(String, String, String)> = tx
        .prepare(
            "SELECT id, board, card_id FROM deck_cards WHERE deck_id = ?1 AND deleted_at IS NULL",
        )?
        .query_map([deck_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut changed = false;
    let now = ids::now_ms();
    for (id, board, card_id) in &live {
        if !keep.contains(&(board.as_str(), card_id.as_str())) {
            soft_delete_slot(&tx, id, now)?;
            changed = true;
        }
    }
    for s in &slots {
        changed |= set_slot(
            &tx,
            deck_id,
            s.board,
            &s.card_id,
            s.quantity,
            Some(&s.oracle_id),
        )?;
    }
    if changed {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(import_report(list, resolved))
}

/// The deck as text, cards within a board sorted by name.
pub fn export_text(conn: &Connection, deck_id: &str, style: Style) -> Result<Exported, Error> {
    let list = deck(conn, deck_id)?.ok_or_else(|| Error::NotFound(deck_id.to_string()))?;
    let entries: Vec<ExportEntry> = list
        .cards
        .iter()
        .map(|c| ExportEntry {
            board: c.board,
            card_id: c.card_id.clone(),
            oracle_id: c.oracle_id.clone(),
            quantity: c.quantity,
            finish: None,
        })
        .collect();
    Ok(decklist::export(
        conn,
        Some(&list.deck.name),
        &entries,
        style,
    )?)
}

/// The deck's legality problems in its format (empty when it has none, or
/// when the deck has no format).
pub fn check_legality(conn: &Connection, deck_id: &str) -> Result<Vec<legality::Issue>, Error> {
    let list = deck(conn, deck_id)?.ok_or_else(|| Error::NotFound(deck_id.to_string()))?;
    let Some(format) = &list.deck.format else {
        return Ok(Vec::new());
    };
    // In deck order, so per-card issues come out in the order the deck shows.
    let entries: Vec<legality::Entry> = list
        .cards
        .iter()
        .map(|c| legality::Entry {
            board: c.board,
            card_id: c.card_id.clone(),
            oracle_id: c.oracle_id.clone(),
            quantity: c.quantity,
        })
        .collect();
    legality::check(conn, format, &entries).map_err(|e| match e {
        legality::Error::UnknownFormat(f) => Error::UnknownFormat(f),
        e => Error::Legality(e),
    })
}

/// Copies owned in the collection per Oracle card of the deck (any
/// printing, finish or condition), for a "have / need" view. Cards with
/// none owned are absent.
pub fn owned_counts(conn: &Connection, deck_id: &str) -> Result<HashMap<String, u32>, Error> {
    live_deck(conn, deck_id)?;
    let counts = conn
        .prepare_cached(
            "SELECT oracle_id, sum(quantity) FROM collection_cards
             WHERE deleted_at IS NULL AND oracle_id IN
                   (SELECT oracle_id FROM deck_cards WHERE deck_id = ?1 AND deleted_at IS NULL)
             GROUP BY oracle_id",
        )?
        .query_map([deck_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(counts)
}

// ---------------------------------------------------------------------------
// Decks

const DECK_COLUMNS: &str = "id, name, format, description, created_at, updated_at";

fn deck_row(r: &Row) -> rusqlite::Result<Deck> {
    Ok(Deck {
        id: r.get(0)?,
        name: r.get(1)?,
        format: r.get(2)?,
        description: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

fn find_deck(conn: &Connection, id: &str) -> rusqlite::Result<Option<Deck>> {
    conn.prepare_cached(&format!(
        "SELECT {DECK_COLUMNS} FROM decks WHERE id = ?1 AND deleted_at IS NULL"
    ))?
    .query_row([id], deck_row)
    .optional()
}

/// The live deck `id`, or [`Error::NotFound`].
fn live_deck(conn: &Connection, id: &str) -> Result<Deck, Error> {
    find_deck(conn, id)?.ok_or_else(|| Error::NotFound(id.to_string()))
}

fn new_deck(name: &str, format: Option<String>, description: String) -> Deck {
    let now = ids::now_ms();
    Deck {
        id: ids::new_id(),
        name: name.to_string(),
        format,
        description,
        created_at: now,
        updated_at: now,
    }
}

fn insert_deck(conn: &Connection, deck: &Deck) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO decks (id, name, format, description, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        deck.id,
        deck.name,
        deck.format,
        deck.description,
        deck.created_at,
        deck.updated_at
    ])?;
    Ok(())
}

/// A format key from [`format::ALL`], lowercased.
fn normalize_format(f: &str) -> Result<String, Error> {
    let key = f.trim().to_ascii_lowercase();
    if format::ALL.contains(&key.as_str()) {
        Ok(key)
    } else {
        Err(Error::UnknownFormat(f.to_string()))
    }
}

/// The `updated_at` for a write to a row last written at `previous`: now,
/// but always later than `previous`, so a row's timestamp strictly grows
/// (last-write-wins and "recently updated" order hold within one
/// millisecond, or if the clock steps back).
fn next_updated_at(previous: i64) -> i64 {
    ids::now_ms().max(previous.saturating_add(1))
}

/// Record that a deck's cards changed.
fn touch_deck(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached("UPDATE decks SET updated_at = max(?2, updated_at + 1) WHERE id = ?1")?
        .execute(params![id, ids::now_ms()])?;
    Ok(())
}

fn non_blank(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Slots

/// A `deck_cards` row, live or soft-deleted.
struct SlotRow {
    id: String,
    oracle_id: String,
    quantity: u32,
    live: bool,
}

/// The row for a slot, including a soft-deleted one (the unique index
/// covers deleted rows, so there's at most one).
fn slot_row(
    conn: &Connection,
    deck_id: &str,
    board: &str,
    card_id: &str,
) -> rusqlite::Result<Option<SlotRow>> {
    conn.prepare_cached(
        "SELECT id, oracle_id, quantity, deleted_at IS NULL FROM deck_cards
         WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3",
    )?
    .query_row(params![deck_id, board, card_id], |r| {
        Ok(SlotRow {
            id: r.get(0)?,
            oracle_id: r.get(1)?,
            quantity: r.get(2)?,
            live: r.get(3)?,
        })
    })
    .optional()
}

/// A slot's quantity; 0 when it's empty or deleted.
fn live_quantity(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
) -> rusqlite::Result<u32> {
    Ok(slot_row(conn, deck_id, board.as_str(), card_id)?
        .filter(|r| r.live)
        .map_or(0, |r| r.quantity))
}

/// `coalesce(oracle_id, id)` of a printing, `None` if it isn't in the catalog.
fn catalog_oracle(conn: &Connection, card_id: &str) -> rusqlite::Result<Option<String>> {
    conn.prepare_cached("SELECT coalesce(oracle_id, id) FROM cards WHERE id = ?1")?
        .query_row([card_id], |r| r.get(0))
        .optional()
}

/// Set a slot to `quantity`: 0 soft-deletes it, a soft-deleted row is
/// revived rather than a new one inserted. Doesn't touch the deck; returns
/// whether anything changed so the caller can, once.
///
/// The Oracle id comes from the live row, else `oracle_id` (when the caller
/// already knows it), else the catalog; a printing that's in neither is
/// [`Error::UnknownCard`].
fn set_slot(
    conn: &Connection,
    deck_id: &str,
    board: Board,
    card_id: &str,
    quantity: u32,
    oracle_id: Option<&str>,
) -> Result<bool, Error> {
    let row = slot_row(conn, deck_id, board.as_str(), card_id)?;
    let live = row.as_ref().filter(|r| r.live);
    let oracle_id = match (live, oracle_id) {
        (Some(r), _) => r.oracle_id.clone(),
        (None, Some(o)) => o.to_string(),
        (None, None) => {
            catalog_oracle(conn, card_id)?.ok_or_else(|| Error::UnknownCard(card_id.to_string()))?
        }
    };
    let now = ids::now_ms();
    match row {
        Some(r) if r.live && r.quantity == quantity => Ok(false),
        Some(r) if r.live && quantity == 0 => {
            soft_delete_slot(conn, &r.id, now)?;
            Ok(true)
        }
        _ if quantity == 0 => Ok(false),
        Some(r) => {
            conn.prepare_cached(
                "UPDATE deck_cards SET quantity = ?2, oracle_id = ?3, deleted_at = NULL,
                        updated_at = max(?4, updated_at + 1)
                 WHERE id = ?1",
            )?
            .execute(params![r.id, quantity, oracle_id, now])?;
            Ok(true)
        }
        None => {
            insert_slot(
                conn,
                deck_id,
                board.as_str(),
                card_id,
                &oracle_id,
                quantity,
                now,
            )?;
            Ok(true)
        }
    }
}

/// Insert a new slot row; the caller knows there's no row for it yet.
fn insert_slot(
    conn: &Connection,
    deck_id: &str,
    board: &str,
    card_id: &str,
    oracle_id: &str,
    quantity: u32,
    now: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id, quantity,
                                 created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
    )?
    .execute(params![
        ids::new_id(),
        deck_id,
        board,
        card_id,
        oracle_id,
        quantity,
        now
    ])?;
    Ok(())
}

fn soft_delete_slot(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "UPDATE deck_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE id = ?1",
    )?
    .execute(params![id, now])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading cards

/// Catalog data of one printing.
struct CardFacts {
    summary: CardSummary,
    cmc: f64,
    colors: u8,
    color_identity: u8,
    art_crop: Option<String>,
}

/// Columns read by [`facts_row`], over `cards c LEFT JOIN card_images i`.
fn facts_columns() -> String {
    format!("{SUMMARY_COLUMNS}, c.cmc, c.colors, c.color_identity, i.art_crop")
}

/// A row selecting [`facts_columns`] first; `None` when the `LEFT JOIN`
/// found no card.
fn facts_row(r: &Row) -> rusqlite::Result<Option<CardFacts>> {
    if r.get::<_, Option<String>>(0)?.is_none() {
        return Ok(None);
    }
    Ok(Some(CardFacts {
        summary: summary_row(r)?,
        cmc: r.get(15)?,
        colors: r.get(16)?,
        color_identity: r.get(17)?,
        art_crop: r.get(18)?,
    }))
}

/// Number of columns [`facts_columns`] selects.
const FACTS_LEN: usize = 19;

/// Facts of an Oracle card's default printing, for slots whose printing
/// has left the catalog. Rare, so one query per such slot is fine.
fn fallback_facts(conn: &Connection, oracle_id: &str) -> rusqlite::Result<Option<CardFacts>> {
    let Some(id) = search::default_printing(conn, oracle_id)? else {
        return Ok(None);
    };
    let sql = format!(
        "SELECT {} FROM cards c LEFT JOIN card_images i ON i.card_id = c.id WHERE c.id = ?1",
        facts_columns()
    );
    Ok(conn
        .prepare_cached(&sql)?
        .query_row([id], facts_row)
        .optional()?
        .flatten())
}

/// A deck's live slots with catalog data, in [`DeckList::cards`] order.
/// One query for the deck, plus one per slot whose printing is missing.
fn deck_cards(conn: &Connection, deck_id: &str) -> rusqlite::Result<Vec<DeckCard>> {
    let sql = format!(
        "SELECT {}, dc.id, dc.board, dc.quantity, dc.card_id, dc.oracle_id
         FROM deck_cards dc
         LEFT JOIN cards c ON c.id = dc.card_id
         LEFT JOIN card_images i ON i.card_id = dc.card_id
         WHERE dc.deck_id = ?1 AND dc.deleted_at IS NULL",
        facts_columns()
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map([deck_id], |r| {
        let n = FACTS_LEN;
        Ok((
            facts_row(r)?,
            r.get::<_, String>(n)?,
            r.get::<_, String>(n + 1)?,
            r.get::<_, u32>(n + 2)?,
            r.get::<_, String>(n + 3)?,
            r.get::<_, String>(n + 4)?,
        ))
    })?;
    let mut cards = Vec::new();
    for row in rows {
        let (facts, id, board, quantity, card_id, oracle_id) = row?;
        // A board key from a newer version of the app: not shown.
        let Some(board) = Board::from_key(&board) else {
            continue;
        };
        let facts = match facts {
            Some(f) => Some(f),
            None => fallback_facts(conn, &oracle_id)?,
        };
        cards.push(match facts {
            Some(f) => DeckCard {
                id,
                board,
                quantity,
                card_id,
                oracle_id,
                card: Some(f.summary),
                cmc: f.cmc,
                colors: f.colors,
                color_identity: f.color_identity,
            },
            None => DeckCard {
                id,
                board,
                quantity,
                card_id,
                oracle_id,
                card: None,
                cmc: 0.0,
                colors: 0,
                color_identity: 0,
            },
        });
    }
    cards.sort_by_cached_key(|c| {
        let board = Board::ALL.iter().position(|&b| b == c.board);
        // Cards missing from the catalog last within their board.
        let name = c
            .card
            .as_ref()
            .map(|s| (text::fold(&s.name), s.name.clone()));
        (board, name.is_none(), name, c.card_id.clone())
    });
    Ok(cards)
}

// ---------------------------------------------------------------------------
// Deck tiles

/// One slot as [`list_decks`] needs it.
struct TileRow {
    deck_id: String,
    board: String,
    quantity: u32,
    oracle_id: String,
    in_catalog: bool,
    name: Option<String>,
    type_line: Option<String>,
    color_identity: Option<u8>,
    art_crop: Option<String>,
}

fn tile_row(r: &Row) -> rusqlite::Result<TileRow> {
    Ok(TileRow {
        deck_id: r.get(0)?,
        board: r.get(1)?,
        quantity: r.get(2)?,
        oracle_id: r.get(3)?,
        in_catalog: r.get(4)?,
        name: r.get(5)?,
        type_line: r.get(6)?,
        color_identity: r.get(7)?,
        art_crop: r.get(8)?,
    })
}

/// A cover candidate: its sort key (lowest wins) and `art_crop` URL.
type Candidate<K> = Option<(K, Option<String>)>;

/// Cover art candidates of one deck.
#[derive(Clone, Default)]
struct Covers {
    /// The commander first by (folded) name.
    commander: Candidate<String>,
    /// The most numerous main-deck non-land, then first by name.
    main: Candidate<(std::cmp::Reverse<u32>, String)>,
}

impl Covers {
    fn consider(&mut self, board: Board, row: &TileRow) {
        let Some(name) = &row.name else {
            return;
        };
        let name = text::fold(name);
        match board {
            Board::Commander => {
                if self.commander.as_ref().is_none_or(|(n, _)| name < *n) {
                    self.commander = Some((name, row.art_crop.clone()));
                }
            }
            Board::Main if !is_land(row.type_line.as_deref()) => {
                let key = (std::cmp::Reverse(row.quantity), name);
                if self.main.as_ref().is_none_or(|(k, _)| key < *k) {
                    self.main = Some((key, row.art_crop.clone()));
                }
            }
            _ => {}
        }
    }

    fn image(self) -> Option<String> {
        match self.commander {
            Some((_, art)) => art,
            None => self.main.and_then(|(_, art)| art),
        }
    }
}

/// Whether a card's (front face's) type line makes it a land.
fn is_land(type_line: Option<&str>) -> bool {
    type_line
        .and_then(|t| t.split(" // ").next())
        .is_some_and(|front| front.split_whitespace().any(|w| w == "Land"))
}

// ---------------------------------------------------------------------------
// Text import

/// One slot to write from an import.
struct ImportSlot {
    board: Board,
    card_id: String,
    oracle_id: String,
    quantity: u32,
}

/// Lists without a commander section (MTGO's format, and MTGO-style
/// exports) put a commander-format deck's commander(s) and companion in the
/// sideboard, since those formats have no sideboard of their own. For a
/// commander format with no commander-board lines and at most 3 sideboard
/// cards, move them back: cards with the Companion keyword become the
/// companion when something else is left to be the commander; the rest
/// become commanders (an oathbreaker and its signature spell included).
/// Anything else is left for the legality check to report.
fn promote_commanders(
    conn: &Connection,
    format: Option<&str>,
    entries: &mut [ResolvedEntry],
) -> Result<(), Error> {
    let commander_format = format
        .and_then(legality::rules)
        .is_some_and(|r| r.commander.is_some());
    let side: Vec<usize> = (0..entries.len())
        .filter(|&i| entries[i].entry.board == Board::Sideboard)
        .collect();
    let side_cards: u32 = side.iter().map(|&i| entries[i].entry.quantity).sum();
    if !commander_format
        || side.is_empty()
        || side_cards > 3
        || entries.iter().any(|e| e.entry.board == Board::Commander)
    {
        return Ok(());
    }
    let mut keywords = conn.prepare_cached("SELECT keywords FROM cards WHERE id = ?1")?;
    let mut companion_taken = false;
    for &i in &side {
        let kw: Option<String> = keywords
            .query_row([&entries[i].card_id], |r| r.get(0))
            .optional()?;
        let is_companion = kw.is_some_and(|k| k.contains("\"Companion\""));
        entries[i].entry.board = if is_companion && !companion_taken && side.len() > 1 {
            companion_taken = true;
            Board::Companion
        } else {
            Board::Commander
        };
    }
    Ok(())
}

/// Resolved lines merged into one slot per board and printing (quantities
/// summed), in order of first appearance.
fn merge_slots(entries: &[ResolvedEntry]) -> Vec<ImportSlot> {
    let mut slots: Vec<ImportSlot> = Vec::new();
    let mut index: HashMap<(Board, &str), usize> = HashMap::new();
    for e in entries.iter().filter(|e| e.entry.quantity > 0) {
        match index.get(&(e.entry.board, e.card_id.as_str())) {
            Some(&i) => slots[i].quantity = slots[i].quantity.saturating_add(e.entry.quantity),
            None => {
                index.insert((e.entry.board, &e.card_id), slots.len());
                slots.push(ImportSlot {
                    board: e.entry.board,
                    card_id: e.card_id.clone(),
                    oracle_id: e.oracle_id.clone(),
                    quantity: e.entry.quantity,
                });
            }
        }
    }
    slots
}

/// What an import did, from what was parsed and resolved (everything
/// resolved is imported).
pub(crate) fn import_report(list: ParsedList, resolved: Resolved) -> ImportReport {
    ImportReport {
        cards_added: resolved
            .entries
            .iter()
            .fold(0u32, |n, e| n.saturating_add(e.entry.quantity)),
        inexact: resolved
            .entries
            .iter()
            .filter(|e| !e.printing_matched)
            .cloned()
            .collect(),
        unresolved: resolved.unresolved,
        errors: list.errors,
        short: Vec::new(),
    }
}
