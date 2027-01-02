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

pub mod arrange;
pub mod categories;
pub mod price;
pub mod primer;
pub mod shopping;
#[cfg(test)]
pub(crate) mod tests;
pub mod tokens;

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::art::{self, Art};
use crate::bracket::Bracket;
use crate::cards::{SUMMARY_COLUMNS, SUMMARY_LEN, summary_row};
#[cfg(doc)]
use crate::category;
use crate::decklist::{
    self, ExportEntry, Exported, ImportReport, ParsedList, Resolved, ResolvedEntry, Style,
};
use crate::ids;
use crate::legality;
use crate::model::{Board, CardSummary, Finish, Marketplace, format, text};
use crate::search;
pub use crate::sync::protocol::MAX_BANNER_POSITION;
use crate::sync::protocol::{MAX_CARD_CATEGORIES, PublicDeck};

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
    /// The printing isn't made in this finish (per Scryfall's `finishes`).
    #[error("this printing isn't made in {finish}")]
    UnavailableFinish {
        card_id: String,
        finish: &'static str,
    },
    /// [`set_printing`] to a printing of a different card.
    #[error("{0} is a printing of a different card")]
    DifferentCard(String),
    /// Replacing cards with a list that has none that are in the catalog,
    /// which would just remove them all.
    #[error("none of the list's cards were found, so nothing was replaced")]
    NothingListed,
    /// Nothing is left of it that a name can have ([`category::name`]).
    #[error("a category needs a name")]
    BlankCategory,
    #[error("a card can't have more than {MAX_CARD_CATEGORIES} categories")]
    TooManyCategories,
    #[error(transparent)]
    Legality(#[from] legality::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deck {
    pub id: String,
    pub name: String,
    /// Key from [`crate::model::format::ALL`].
    pub format: Option<String>,
    /// The primer: how the deck works and is played, in Markdown. A card
    /// named in it is written `[[Name]]`; see [`primer`].
    pub description: String,
    /// The printing picked for the deck's [`banner`]; `None` for the usual.
    pub banner_card_id: Option<String>,
    /// What part of the banner's art shows: 0 for its top to
    /// [`MAX_BANNER_POSITION`] for its bottom. `None` for the usual.
    pub banner_position: Option<i64>,
    /// The bracket picked for it, whatever its cards say. `None` to go by
    /// [`bracket::estimate`](crate::bracket::estimate).
    pub bracket: Option<Bracket>,
    /// Whether everyone with an account can see it, once it's synced. Means
    /// nothing without an account.
    pub public: bool,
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
    /// Art for a tile, the same as the deck's [`banner`]: the printing picked
    /// for it, else the first commander, else the main deck's most numerous
    /// non-land card, in any printing and finish; `art_crop` URL.
    pub cover_image: Option<String>,
}

/// Identifies copies in a deck that are all the same: where they are, and the
/// printing in a finish.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Slot {
    pub board: Board,
    /// Scryfall printing id.
    pub card_id: String,
    /// `None` means the printing's usual one ([`Finish::usual`]).
    pub finish: Option<Finish>,
}

impl Slot {
    /// In the printing's usual finish.
    pub fn new(board: Board, card_id: impl Into<String>) -> Self {
        Slot {
            board,
            card_id: card_id.into(),
            finish: None,
        }
    }
}

/// One slot of a deck, with catalog data.
#[derive(Debug, Clone, PartialEq)]
pub struct DeckCard {
    /// Row id in `deck_cards`.
    pub id: String,
    pub board: Board,
    pub quantity: u32,
    /// The stored printing id.
    pub card_id: String,
    pub finish: Finish,
    /// The finishes the printing is made in; empty if it isn't known.
    pub finishes: Vec<Finish>,
    pub oracle_id: String,
    /// The stored printing, or the card's default printing if that one has
    /// left the catalog; `None` if the card isn't in the catalog at all.
    pub card: Option<CardSummary>,
    pub cmc: f64,
    pub colors: u8,
    pub color_identity: u8,
    /// What it's in the deck for, in order: see [`categories`]. The same for
    /// every slot of the card.
    pub categories: Vec<String>,
}

impl DeckCard {
    /// The slot it is, with its finish spelled out.
    pub fn slot(&self) -> Slot {
        Slot {
            board: self.board,
            card_id: self.card_id.clone(),
            finish: Some(self.finish),
        }
    }

    /// Price of one copy in its finish, if known.
    pub fn unit_price(&self, market: Marketplace) -> Option<f64> {
        self.card.as_ref()?.prices.on(market, self.finish)
    }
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
    /// `Some(None)` goes back to the usual one.
    pub banner_card_id: Option<Option<String>>,
    /// `Some(None)` goes back to the usual one, and so does another banner.
    pub banner_position: Option<Option<i64>>,
    /// `Some(None)` goes back to the estimate.
    pub bracket: Option<Option<Bracket>>,
    pub public: Option<bool>,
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
    if let Some(b) = &update.banner_card_id {
        if deck.banner_card_id != *b {
            // It was for the other art.
            deck.banner_position = None;
        }
        deck.banner_card_id.clone_from(b);
    }
    if let Some(p) = update.banner_position {
        deck.banner_position = p.map(|p| p.clamp(0, MAX_BANNER_POSITION));
    }
    if let Some(bracket) = update.bracket {
        deck.bracket = bracket;
    }
    if let Some(public) = update.public {
        deck.public = public;
    }
    deck.updated_at = next_updated_at(deck.updated_at);
    conn.execute(
        "UPDATE decks SET name = ?2, format = ?3, description = ?4, banner_card_id = ?5,
                banner_position = ?6, bracket = ?7, public = ?8, updated_at = ?9
         WHERE id = ?1",
        params![
            deck.id,
            deck.name,
            deck.format,
            deck.description,
            deck.banner_card_id,
            deck.banner_position,
            deck.bracket.map(Bracket::number),
            deck.public,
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
    tx.execute("DELETE FROM deck_categories WHERE deck_id = ?1", [id])?;
    tx.execute(
        "UPDATE decks SET deleted_at = ?2, updated_at = max(?2, updated_at + 1) WHERE id = ?1",
        params![id, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// Copy a deck, its cards and their categories under a new name. The copy is private.
pub fn duplicate_deck(conn: &Connection, id: &str, name: &str) -> Result<Deck, Error> {
    let tx = conn.unchecked_transaction()?;
    let source = live_deck(&tx, id)?;
    let deck = Deck {
        banner_card_id: source.banner_card_id,
        banner_position: source.banner_position,
        bracket: source.bracket,
        ..new_deck(name, source.format, source.description)
    };
    insert_deck(&tx, &deck)?;
    let slots: Vec<(Key, String, u32)> = tx
        .prepare(
            "SELECT board, card_id, finish, oracle_id, quantity FROM deck_cards
             WHERE deck_id = ?1 AND deleted_at IS NULL",
        )?
        .query_map([id], |r| Ok((key_columns(r)?, r.get(3)?, r.get(4)?)))?
        .collect::<Result<_, _>>()?;
    // Copied by key, so boards written by a newer version survive the copy.
    for (key, oracle_id, quantity) in slots {
        insert_slot(&tx, &deck.id, &key, &oracle_id, quantity, deck.created_at)?;
    }
    tx.execute(
        "INSERT INTO deck_categories (deck_id, oracle_id, categories)
         SELECT ?2, oracle_id, categories FROM deck_categories WHERE deck_id = ?1",
        [id, &deck.id],
    )?;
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
            "SELECT dc.deck_id, dc.board, dc.quantity, dc.oracle_id, dc.card_id,
                    c.id, c.name, c.type_line, c.color_identity
             FROM deck_cards dc
             JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
             LEFT JOIN cards c ON c.id = dc.card_id
             WHERE dc.deleted_at IS NULL AND dc.board != 'maybe'",
        )?
        .query_map([], tile_row)?
        .collect::<Result<_, _>>()?;

    let mut covers: Vec<Covers> = summaries.iter().map(|_| Covers::default()).collect();
    for mut row in rows {
        let (Some(&i), Some(board)) = (index.get(&row.deck_id), Board::from_key(&row.board)) else {
            continue;
        };
        if row.shown.is_none()
            && let Some(f) = fallback_facts(conn, &row.oracle_id)?
        {
            row.shown = Some(f.summary.id);
            row.name = Some(f.summary.name);
            row.type_line = f.summary.type_line;
            row.color_identity = Some(f.color_identity);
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
        if let (Some(shown), Some(name)) = (row.shown, row.name) {
            covers[i].consider(Copies {
                board,
                quantity: row.quantity,
                oracle_id: &row.oracle_id,
                card_id: &row.card_id,
                shown: &shown,
                name: &name,
                type_line: row.type_line.as_deref(),
            });
        }
    }
    for (s, c) in summaries.iter_mut().zip(covers) {
        let art = picked_or_usual(conn, &s.deck, || c.usual())?;
        s.cover_image = art.map(|art| art.url);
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

/// Add `delta` copies to a slot (negative removes; the quantity never goes
/// below 0, and 0 soft-deletes the slot). Returns the new quantity.
///
/// The printing must be in the catalog, and made in the slot's finish, unless
/// the slot already has copies (so those of a printing that left the catalog
/// can still be removed).
pub fn add_card(conn: &Connection, deck_id: &str, slot: &Slot, delta: i32) -> Result<u32, Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let key = resolve_slot(&tx, slot)?;
    let current = live_quantity(&tx, deck_id, &key)?;
    let quantity =
        u32::try_from((i64::from(current) + i64::from(delta)).max(0)).unwrap_or(u32::MAX);
    if set_slot(&tx, deck_id, &key, quantity, None)? {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(quantity)
}

/// Set a slot's quantity (0 soft-deletes it).
pub fn set_quantity(
    conn: &Connection,
    deck_id: &str,
    slot: &Slot,
    quantity: u32,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let key = resolve_slot(&tx, slot)?;
    if set_slot(&tx, deck_id, &key, quantity, None)? {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(())
}

/// Move up to `quantity` copies in a slot to another board.
pub fn move_card(
    conn: &Connection,
    deck_id: &str,
    slot: &Slot,
    to: Board,
    quantity: u32,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let from = resolve_slot(&tx, slot)?;
    let to = Key {
        board: to.as_str().to_string(),
        ..from.clone()
    };
    transfer(&tx, deck_id, &from, &to, quantity)?;
    tx.commit()?;
    Ok(())
}

/// Turn up to `quantity` copies in a slot into another finish of the same
/// printing.
pub fn set_finish(
    conn: &Connection,
    deck_id: &str,
    slot: &Slot,
    finish: Finish,
    quantity: u32,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let from = resolve_slot(&tx, slot)?;
    let to = Key {
        finish: finish.as_str().to_string(),
        ..from.clone()
    };
    transfer(&tx, deck_id, &from, &to, quantity)?;
    tx.commit()?;
    Ok(())
}

/// Swap a slot's printing for another printing of the same card, merging
/// quantities if the new one is already on that board. The copies keep their
/// finish, or get the new printing's usual one if it isn't made in it.
///
/// A no-op when the slot is empty or the printing is the same.
pub fn set_printing(
    conn: &Connection,
    deck_id: &str,
    slot: &Slot,
    new_card_id: &str,
) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let new_oracle = catalog_oracle(&tx, new_card_id)?
        .ok_or_else(|| Error::UnknownCard(new_card_id.to_string()))?;
    let from = resolve_slot(&tx, slot)?;
    let source = slot_row(&tx, deck_id, &from)?.filter(|r| r.live);
    let Some(source) = source.filter(|_| from.card_id != new_card_id) else {
        return Ok(());
    };
    if source.oracle_id != new_oracle {
        return Err(Error::DifferentCard(new_card_id.to_string()));
    }
    let finishes = finishes(&tx, new_card_id)?;
    let kept = Finish::from_key(&from.finish).filter(|f| comes_in(&finishes, *f));
    let to = Key {
        card_id: new_card_id.to_string(),
        finish: (kept.unwrap_or_else(|| Finish::usual(&finishes)).as_str()).to_string(),
        ..from.clone()
    };
    transfer(&tx, deck_id, &from, &to, source.quantity)?;
    tx.commit()?;
    Ok(())
}

/// Swap every card, on every board, for its cheapest printing and finish on a
/// marketplace, of those that count for [`price::DeckPrice::cheapest`]. What
/// already costs as little stays, and so do cards without a known price.
/// Returns how many copies changed.
pub fn use_cheapest_printings(
    conn: &Connection,
    deck_id: &str,
    market: Marketplace,
) -> Result<u32, Error> {
    let tx = conn.unchecked_transaction()?;
    live_deck(&tx, deck_id)?;
    let mut changed = 0;
    for card in deck_cards(&tx, deck_id)? {
        let Some(offer) = price::cheapest_printing(&tx, &card.oracle_id, market)? else {
            continue;
        };
        // Another printing stands in for one that left the catalog.
        let in_catalog = (card.card.as_ref()).is_some_and(|c| c.id == card.card_id);
        let current = card.unit_price(market).filter(|_| in_catalog);
        if current.is_some_and(|price| price <= offer.price) {
            continue;
        }
        let from = resolve_slot(&tx, &card.slot())?;
        let to = Key {
            card_id: offer.card_id,
            finish: offer.finish.as_str().to_string(),
            ..from.clone()
        };
        if from != to {
            transfer(&tx, deck_id, &from, &to, card.quantity)?;
            changed += card.quantity;
        }
    }
    tx.commit()?;
    Ok(changed)
}

/// Create a deck from a text deck list ([`crate::decklist`]). The deck is
/// named `name`, else the list's own name, else "Imported deck". Unreadable
/// and unknown lines are skipped and reported. All or nothing: on an error
/// no deck is created.
///
/// Lines naming the same printing on the same board are merged into one
/// slot, unless they mark another finish. A printing not made in the finish a
/// line asks for (nonfoil, if it doesn't) is added in its usual one. Cards get
/// the categories their lines have, all lines together.
pub fn import_text(
    conn: &Connection,
    name: Option<&str>,
    text: &str,
    format: Option<&str>,
) -> Result<(Deck, ImportReport), Error> {
    let tx = conn.unchecked_transaction()?;
    let imported = import_in(&tx, name, text, format)?;
    tx.commit()?;
    Ok(imported)
}

/// Look at a text deck list as if it were one of the user's decks, without
/// keeping it: `read` gets the connection with it imported, and its id, and
/// none of it is left afterwards. Takes the arguments of [`import_text`].
pub fn preview<T, E: From<Error>>(
    conn: &Connection,
    name: Option<&str>,
    text: &str,
    format: Option<&str>,
    read: impl FnOnce(&Connection, &str) -> Result<T, E>,
) -> Result<T, E> {
    let tx = conn.unchecked_transaction().map_err(Error::from)?;
    let (deck, _) = import_in(&tx, name, text, format)?;
    let read = read(&tx, &deck.id);
    tx.rollback().map_err(Error::from)?;
    read
}

/// Keep a copy of someone's public deck as one of the user's own, a private
/// one.
pub fn copy_public(conn: &Connection, shared: &PublicDeck) -> Result<Deck, Error> {
    let tx = conn.unchecked_transaction()?;
    let deck = copy_public_in(&tx, shared)?;
    tx.commit()?;
    Ok(deck)
}

/// Look at someone's public deck without keeping it, as [`preview`] does.
pub fn preview_public<T, E: From<Error>>(
    conn: &Connection,
    shared: &PublicDeck,
    read: impl FnOnce(&Connection, &str) -> Result<T, E>,
) -> Result<T, E> {
    let tx = conn.unchecked_transaction().map_err(Error::from)?;
    let deck = copy_public_in(&tx, shared)?;
    let read = read(&tx, &deck.id);
    tx.rollback().map_err(Error::from)?;
    read
}

/// [`copy_public`], in a transaction that's already there. The server checked
/// the fields and the cards, but by the rules of its version: what this one
/// doesn't know (a format, a board) is left as it is, as when syncing.
fn copy_public_in(tx: &Connection, shared: &PublicDeck) -> Result<Deck, Error> {
    let row = &shared.deck;
    let deck = Deck {
        banner_card_id: row.banner_card_id.clone(),
        banner_position: row.banner_position,
        bracket: row.bracket.and_then(Bracket::from_number),
        ..new_deck(&row.name, row.format.clone(), row.description.clone())
    };
    insert_deck(tx, &deck)?;
    for c in &shared.cards {
        let key = Key {
            board: c.board.clone(),
            card_id: c.card_id.clone(),
            finish: c.finish.clone(),
        };
        let quantity = u32::try_from(c.quantity).unwrap_or(0);
        if quantity > 0 {
            insert_slot(tx, &deck.id, &key, &c.oracle_id, quantity, deck.created_at)?;
        }
    }
    for c in &shared.categories {
        categories::write(tx, &deck.id, &c.oracle_id, &c.categories)?;
    }
    Ok(deck)
}

/// [`import_text`], in a transaction that's already there.
fn import_in(
    tx: &Connection,
    name: Option<&str>,
    text: &str,
    format: Option<&str>,
) -> Result<(Deck, ImportReport), Error> {
    let format = format.map(normalize_format).transpose()?;
    let list = decklist::parse(text);
    let mut resolved = decklist::resolve(tx, &list)?;
    promote_commanders(tx, format.as_deref(), &mut resolved.entries)?;
    let slots = merge_slots(tx, &resolved.entries)?;
    let name = non_blank(name)
        .or_else(|| non_blank(list.name.as_deref()))
        .unwrap_or("Imported deck");

    let deck = new_deck(name, format, String::new());
    insert_deck(tx, &deck)?;
    for s in &slots {
        insert_slot(
            tx,
            &deck.id,
            &s.key,
            &s.oracle_id,
            s.quantity,
            deck.created_at,
        )?;
    }
    for (oracle_id, names) in categories::listed(tx, &resolved.entries)? {
        categories::write(tx, &deck.id, &oracle_id, &names)?;
    }
    Ok((deck, import_report(list, resolved)))
}

/// Replace a deck's cards with a text deck list's, keeping the deck itself.
///
/// Slots the list keeps are updated in place (so unchanged slots aren't
/// rewritten); the others are soft-deleted. A list without a card that's in
/// the catalog is an error.
///
/// A list with categories replaces those of the cards on it. Most formats have
/// none, so one without leaves them as they are.
pub fn replace_from_text(
    conn: &Connection,
    deck_id: &str,
    text: &str,
) -> Result<ImportReport, Error> {
    let deck = live_deck(conn, deck_id)?;
    let list = decklist::parse(text);
    let mut resolved = decklist::resolve(conn, &list)?;
    if resolved.entries.is_empty() {
        return Err(Error::NothingListed);
    }
    promote_commanders(conn, deck.format.as_deref(), &mut resolved.entries)?;
    let slots = merge_slots(conn, &resolved.entries)?;
    let keep: HashSet<&Key> = slots.iter().map(|s| &s.key).collect();
    let listed = categories::listed(conn, &resolved.entries)?;

    let tx = conn.unchecked_transaction()?;
    let live: Vec<(Key, String)> = tx
        .prepare(
            "SELECT board, card_id, finish, id FROM deck_cards
             WHERE deck_id = ?1 AND deleted_at IS NULL",
        )?
        .query_map([deck_id], |r| Ok((key_columns(r)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut changed = false;
    let now = ids::now_ms();
    for (key, id) in &live {
        if !keep.contains(key) {
            soft_delete_slot(&tx, id, now)?;
            changed = true;
        }
    }
    for s in &slots {
        changed |= set_slot(&tx, deck_id, &s.key, s.quantity, Some(&s.oracle_id))?;
    }
    if !listed.is_empty() {
        for s in &slots {
            let names = listed.get(&s.oracle_id).map_or(&[][..], Vec::as_slice);
            changed |= categories::write(&tx, deck_id, &s.oracle_id, names)?;
        }
    }
    if changed {
        touch_deck(&tx, deck_id)?;
    }
    tx.commit()?;
    Ok(import_report(list, resolved))
}

/// The deck as text, cards within a board sorted by name.
///
/// `finishes` marks foil and etched cards in [`Style::Arena`]. Deck sites
/// understand that, MTG Arena itself doesn't. The styles made for other
/// programs than the game always have them, and the cards' categories.
pub fn export_text(
    conn: &Connection,
    deck_id: &str,
    style: Style,
    finishes: bool,
) -> Result<Exported, Error> {
    let list = deck(conn, deck_id)?.ok_or_else(|| Error::NotFound(deck_id.to_string()))?;
    let entries: Vec<ExportEntry> = list
        .cards
        .iter()
        .map(|c| ExportEntry {
            board: c.board,
            card_id: c.card_id.clone(),
            oracle_id: c.oracle_id.clone(),
            quantity: c.quantity,
            finish: (finishes || style.has_finishes()).then_some(c.finish),
            categories: c.categories.clone(),
            ..ExportEntry::default()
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
    // The finish makes no difference, and a printing's slots are neighbors.
    let mut entries: Vec<legality::Entry> = Vec::new();
    for c in &list.cards {
        match entries.last_mut() {
            Some(e) if e.board == c.board && e.card_id == c.card_id => {
                e.quantity = e.quantity.saturating_add(c.quantity);
            }
            _ => entries.push(legality::Entry {
                board: c.board,
                card_id: c.card_id.clone(),
                oracle_id: c.oracle_id.clone(),
                quantity: c.quantity,
            }),
        }
    }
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

const DECK_COLUMNS: &str =
    "id, name, format, description, banner_card_id, banner_position, bracket, public,
     created_at, updated_at";

fn deck_row(r: &Row) -> rusqlite::Result<Deck> {
    Ok(Deck {
        id: r.get(0)?,
        name: r.get(1)?,
        format: r.get(2)?,
        description: r.get(3)?,
        banner_card_id: r.get(4)?,
        banner_position: r.get(5)?,
        bracket: r.get::<_, Option<i64>>(6)?.and_then(Bracket::from_number),
        public: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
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
        banner_card_id: None,
        banner_position: None,
        bracket: None,
        public: false,
        created_at: now,
        updated_at: now,
    }
}

fn insert_deck(conn: &Connection, deck: &Deck) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO decks
             (id, name, format, description, banner_card_id, banner_position, bracket,
              public, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    )?
    .execute(params![
        deck.id,
        deck.name,
        deck.format,
        deck.description,
        deck.banner_card_id,
        deck.banner_position,
        deck.bracket.map(Bracket::number),
        deck.public,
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

/// What identifies a `deck_cards` row within its deck, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    /// [`Board`] key.
    board: String,
    card_id: String,
    /// [`Finish`] key.
    finish: String,
}

/// The [`Key`] in a row's first three columns: board, printing, finish.
fn key_columns(r: &Row) -> rusqlite::Result<Key> {
    Ok(Key {
        board: r.get(0)?,
        card_id: r.get(1)?,
        finish: r.get(2)?,
    })
}

fn resolve_slot(conn: &Connection, slot: &Slot) -> rusqlite::Result<Key> {
    let finish = match slot.finish {
        Some(finish) => finish,
        None => Finish::usual(&finishes(conn, &slot.card_id)?),
    };
    Ok(Key {
        board: slot.board.as_str().to_string(),
        card_id: slot.card_id.clone(),
        finish: finish.as_str().to_string(),
    })
}

/// The finishes a printing is made in; empty if it isn't known, or the
/// printing isn't in the catalog.
fn finishes(conn: &Connection, card_id: &str) -> rusqlite::Result<Vec<Finish>> {
    let json: Option<String> = conn
        .prepare_cached("SELECT finishes FROM cards WHERE id = ?1")?
        .query_row([card_id], |r| r.get(0))
        .optional()?;
    Ok(json.map(|json| Finish::list(&json)).unwrap_or_default())
}

/// Whether a printing with these `finishes` may be made in `finish`.
fn comes_in(finishes: &[Finish], finish: Finish) -> bool {
    finishes.is_empty() || finishes.contains(&finish)
}

/// A `deck_cards` row, live or soft-deleted.
struct SlotRow {
    id: String,
    oracle_id: String,
    quantity: u32,
    live: bool,
}

/// The row for a slot, including a soft-deleted one (the unique index
/// covers deleted rows, so there's at most one).
fn slot_row(conn: &Connection, deck_id: &str, key: &Key) -> rusqlite::Result<Option<SlotRow>> {
    conn.prepare_cached(
        "SELECT id, oracle_id, quantity, deleted_at IS NULL FROM deck_cards
         WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3 AND finish = ?4",
    )?
    .query_row(params![deck_id, key.board, key.card_id, key.finish], |r| {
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
fn live_quantity(conn: &Connection, deck_id: &str, key: &Key) -> rusqlite::Result<u32> {
    Ok(slot_row(conn, deck_id, key)?
        .filter(|r| r.live)
        .map_or(0, |r| r.quantity))
}

/// Move up to `quantity` copies of a card from one slot to another, and
/// record that the deck changed if there are any.
fn transfer(
    conn: &Connection,
    deck_id: &str,
    from: &Key,
    to: &Key,
    quantity: u32,
) -> Result<(), Error> {
    let source = slot_row(conn, deck_id, from)?.filter(|r| r.live);
    let Some(source) = source.filter(|_| from != to && quantity > 0) else {
        return Ok(());
    };
    let oracle_id = Some(source.oracle_id.as_str());
    let moved = quantity.min(source.quantity);
    set_slot(conn, deck_id, from, source.quantity - moved, oracle_id)?;
    let target = live_quantity(conn, deck_id, to)?;
    // Copies that only change boards are as they were.
    if (&from.card_id, &from.finish) != (&to.card_id, &to.finish) && target == 0 {
        check_finish(conn, to)?;
    }
    set_slot(conn, deck_id, to, target.saturating_add(moved), oracle_id)?;
    touch_deck(conn, deck_id)?;
    Ok(())
}

fn check_finish(conn: &Connection, key: &Key) -> Result<(), Error> {
    match Finish::from_key(&key.finish) {
        Some(finish) if !comes_in(&finishes(conn, &key.card_id)?, finish) => {
            Err(Error::UnavailableFinish {
                card_id: key.card_id.clone(),
                finish: finish.as_str(),
            })
        }
        _ => Ok(()),
    }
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
/// already knows it, and that the printing is made in the finish), else the
/// catalog; a printing that's in neither is [`Error::UnknownCard`].
fn set_slot(
    conn: &Connection,
    deck_id: &str,
    key: &Key,
    quantity: u32,
    oracle_id: Option<&str>,
) -> Result<bool, Error> {
    let row = slot_row(conn, deck_id, key)?;
    let live = row.as_ref().filter(|r| r.live);
    let oracle_id = match (live, oracle_id) {
        (Some(r), _) => r.oracle_id.clone(),
        (None, Some(o)) => o.to_string(),
        (None, None) => {
            let oracle_id = catalog_oracle(conn, &key.card_id)?
                .ok_or_else(|| Error::UnknownCard(key.card_id.clone()))?;
            if quantity > 0 {
                check_finish(conn, key)?;
            }
            oracle_id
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
            insert_slot(conn, deck_id, key, &oracle_id, quantity, now)?;
            Ok(true)
        }
    }
}

/// Insert a new slot row; the caller knows there's no row for it yet.
fn insert_slot(
    conn: &Connection,
    deck_id: &str,
    key: &Key,
    oracle_id: &str,
    quantity: u32,
    now: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO deck_cards (id, deck_id, board, card_id, finish, oracle_id, quantity,
                                 created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
    )?
    .execute(params![
        ids::new_id(),
        deck_id,
        key.board,
        key.card_id,
        key.finish,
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
    finishes: Vec<Finish>,
}

/// Columns read by [`facts_row`], over `cards c LEFT JOIN card_images i`.
fn facts_columns() -> String {
    format!("{SUMMARY_COLUMNS}, c.cmc, c.colors, c.color_identity, c.finishes")
}

/// A row selecting [`facts_columns`] first; `None` when the `LEFT JOIN`
/// found no card.
fn facts_row(r: &Row) -> rusqlite::Result<Option<CardFacts>> {
    if r.get::<_, Option<String>>(0)?.is_none() {
        return Ok(None);
    }
    let n = SUMMARY_LEN;
    Ok(Some(CardFacts {
        summary: summary_row(r)?,
        cmc: r.get(n)?,
        colors: r.get(n + 1)?,
        color_identity: r.get(n + 2)?,
        finishes: Finish::list(&r.get::<_, String>(n + 3)?),
    }))
}

/// Number of columns [`facts_columns`] selects.
const FACTS_LEN: usize = SUMMARY_LEN + 4;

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
/// One query for the deck and one for its categories, plus one per slot whose
/// printing is missing.
fn deck_cards(conn: &Connection, deck_id: &str) -> rusqlite::Result<Vec<DeckCard>> {
    let sql = format!(
        "SELECT {}, dc.id, dc.board, dc.quantity, dc.card_id, dc.oracle_id,
                dc.finish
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
            r.get::<_, String>(n + 5)?,
        ))
    })?;
    let categories = categories::by_card(conn, deck_id)?;
    let mut cards = Vec::new();
    for row in rows {
        let (facts, id, board, quantity, card_id, oracle_id, finish) = row?;
        // Keys from a newer version of the app: not shown.
        let (Some(board), Some(finish)) = (Board::from_key(&board), Finish::from_key(&finish))
        else {
            continue;
        };
        // Those of another printing say nothing about this one's.
        let finishes = (facts.as_ref()).map_or_else(Vec::new, |f| f.finishes.clone());
        let facts = match facts {
            Some(f) => Some(f),
            None => fallback_facts(conn, &oracle_id)?,
        };
        let categories = categories.get(&oracle_id).cloned().unwrap_or_default();
        cards.push(match facts {
            Some(f) => DeckCard {
                id,
                board,
                quantity,
                card_id,
                finish,
                finishes,
                oracle_id,
                card: Some(f.summary),
                cmc: f.cmc,
                colors: f.colors,
                color_identity: f.color_identity,
                categories,
            },
            None => DeckCard {
                id,
                board,
                quantity,
                card_id,
                finish,
                finishes,
                oracle_id,
                card: None,
                cmc: 0.0,
                colors: 0,
                color_identity: 0,
                categories,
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
        (board, name.is_none(), name, c.card_id.clone(), c.finish)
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
    card_id: String,
    /// The printing the facts below are of, if the catalog has it.
    shown: Option<String>,
    name: Option<String>,
    type_line: Option<String>,
    color_identity: Option<u8>,
}

fn tile_row(r: &Row) -> rusqlite::Result<TileRow> {
    Ok(TileRow {
        deck_id: r.get(0)?,
        board: r.get(1)?,
        quantity: r.get(2)?,
        oracle_id: r.get(3)?,
        card_id: r.get(4)?,
        shown: r.get(5)?,
        name: r.get(6)?,
        type_line: r.get(7)?,
        color_identity: r.get(8)?,
    })
}

/// A slot, as [`Covers`] needs it.
struct Copies<'a> {
    board: Board,
    quantity: u32,
    oracle_id: &'a str,
    card_id: &'a str,
    /// The printing whose art to use: the slot's, or another one if that has
    /// left the catalog.
    shown: &'a str,
    name: &'a str,
    type_line: Option<&'a str>,
}

/// Finds the card whose art a deck shows if none was picked.
#[derive(Default)]
struct Covers {
    /// The commander first by (folded) name, then printing, and the printing
    /// to show.
    commander: Option<((String, String), String)>,
    /// The main deck's non-lands, by Oracle id.
    main: HashMap<String, CoverCard>,
}

#[derive(Default)]
struct CoverCard {
    /// Folded.
    name: String,
    /// In every printing and finish.
    copies: u32,
    /// By printing: its copies in every finish, and the printing to show.
    printings: HashMap<String, (u32, String)>,
}

impl Covers {
    fn consider(&mut self, slot: Copies) {
        let name = text::fold(slot.name);
        match slot.board {
            Board::Commander => {
                let key = (name, slot.card_id.to_string());
                if self.commander.as_ref().is_none_or(|(k, _)| key < *k) {
                    self.commander = Some((key, slot.shown.to_string()));
                }
            }
            Board::Main if !is_land(slot.type_line) => {
                let card = self.main.entry(slot.oracle_id.to_string()).or_default();
                card.name = name;
                card.copies = card.copies.saturating_add(slot.quantity);
                let (copies, shown) = card.printings.entry(slot.card_id.to_string()).or_default();
                *copies = copies.saturating_add(slot.quantity);
                *shown = slot.shown.to_string();
            }
            _ => {}
        }
    }

    /// The printing to show: the commander, else the most numerous card, then
    /// first by name, in the printing there's most of.
    fn usual(self) -> Option<String> {
        if let Some((_, shown)) = self.commander {
            return Some(shown);
        }
        let (_, card) = (self.main.into_iter()).min_by(|(a_id, a), (b_id, b)| {
            (b.copies.cmp(&a.copies)).then_with(|| (&a.name, a_id).cmp(&(&b.name, b_id)))
        })?;
        let (_, (_, shown)) = (card.printings.into_iter())
            .min_by(|(a_id, (a, _)), (b_id, (b, _))| b.cmp(a).then_with(|| a_id.cmp(b_id)))?;
        Some(shown)
    }
}

/// The art behind a deck's header and on its tile
/// ([`DeckSummary::cover_image`]): of the printing picked for it, else the
/// first commander's, else the main deck's most numerous non-land card's.
/// `None` if there's no such card or art.
pub fn banner(conn: &Connection, list: &DeckList) -> rusqlite::Result<Option<Art>> {
    picked_or_usual(conn, &list.deck, || {
        let mut covers = Covers::default();
        for slot in &list.cards {
            if let Some(card) = &slot.card {
                covers.consider(Copies {
                    board: slot.board,
                    quantity: slot.quantity,
                    oracle_id: &slot.oracle_id,
                    card_id: &slot.card_id,
                    shown: &card.id,
                    name: &card.name,
                    type_line: card.type_line.as_deref(),
                });
            }
        }
        covers.usual()
    })
}

/// The art of the printing picked for a deck, else of the `usual` one.
fn picked_or_usual(
    conn: &Connection,
    deck: &Deck,
    usual: impl FnOnce() -> Option<String>,
) -> rusqlite::Result<Option<Art>> {
    if let Some(picked) = &deck.banner_card_id
        && let Some(art) = art::get(conn, picked)?
    {
        return Ok(Some(art));
    }
    match usual() {
        Some(id) => art::get(conn, &id),
        None => Ok(None),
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
    key: Key,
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

/// Resolved lines merged into one slot per board, printing and finish
/// (quantities summed), in order of first appearance. A printing that isn't
/// made in a line's finish gets its usual one.
fn merge_slots(conn: &Connection, entries: &[ResolvedEntry]) -> rusqlite::Result<Vec<ImportSlot>> {
    let mut slots: Vec<ImportSlot> = Vec::new();
    let mut index: HashMap<Key, usize> = HashMap::new();
    for e in entries.iter().filter(|e| e.entry.quantity > 0) {
        let finishes = finishes(conn, &e.card_id)?;
        let key = resolve_slot(
            conn,
            &Slot {
                board: e.entry.board,
                card_id: e.card_id.clone(),
                finish: e.entry.finish.filter(|f| comes_in(&finishes, *f)),
            },
        )?;
        match index.get(&key) {
            Some(&i) => slots[i].quantity = slots[i].quantity.saturating_add(e.entry.quantity),
            None => {
                index.insert(key.clone(), slots.len());
                slots.push(ImportSlot {
                    key,
                    oracle_id: e.oracle_id.clone(),
                    quantity: e.entry.quantity,
                });
            }
        }
    }
    Ok(slots)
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
