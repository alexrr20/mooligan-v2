//! The user's card collection: owned copies by printing, finish, condition
//! and language.
//!
//! Stored in the user database ([`crate::db::open_user`]); every function
//! takes a user connection. Writes follow the sync conventions documented
//! on the user schema in [`crate::db`].

use std::collections::HashMap;

use rusqlite::Connection;

use crate::decklist::{Exported, ImportReport, Style};
use crate::model::{CardSummary, Condition, Finish};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// The printing id isn't in the catalog.
    #[error("card not found in the catalog: {0}")]
    UnknownCard(String),
    #[error("collection entry not found: {0}")]
    NotFound(String),
    /// [`ListOptions::query`] is invalid.
    #[error(transparent)]
    Search(#[from] crate::search::Error),
}

/// Identifies a pile of identical copies.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Slot {
    /// Scryfall printing id.
    pub card_id: String,
    pub finish: Finish,
    pub condition: Condition,
    /// Scryfall language code; `None` means the printing's own language.
    pub lang: Option<String>,
}

impl Slot {
    /// Nonfoil, near mint, the printing's language.
    pub fn new(card_id: impl Into<String>) -> Self {
        Slot {
            card_id: card_id.into(),
            finish: Finish::Nonfoil,
            condition: Condition::NearMint,
            lang: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CollectionEntry {
    /// Row id in `collection_cards`.
    pub id: String,
    pub card_id: String,
    pub oracle_id: String,
    pub finish: Finish,
    pub condition: Condition,
    pub lang: String,
    pub quantity: u32,
    /// `None` if the printing has left the catalog.
    pub card: Option<CardSummary>,
    /// Unix ms.
    pub updated_at: i64,
}

impl CollectionEntry {
    /// Price of one copy in USD for its finish (foil/etched use
    /// `usd_foil`), if known.
    pub fn unit_usd(&self) -> Option<f64> {
        let p = &self.card.as_ref()?.prices;
        match self.finish {
            Finish::Nonfoil => p.usd,
            Finish::Foil | Finish::Etched => p.usd_foil,
        }
    }
}

/// Add `delta` copies to a slot (negative removes, never below 0; 0
/// soft-deletes it). Returns the new quantity.
pub fn add(conn: &Connection, slot: &Slot, delta: i32) -> Result<u32, Error> {
    let _ = (conn, slot, delta);
    todo!("collection::add")
}

/// Set a slot's quantity (0 soft-deletes it).
pub fn set_quantity(conn: &Connection, slot: &Slot, quantity: u32) -> Result<(), Error> {
    let _ = (conn, slot, quantity);
    todo!("collection::set_quantity")
}

/// Change an entry's printing, finish, condition or language, merging into
/// an existing entry with the same slot.
pub fn update_entry(conn: &Connection, entry_id: &str, slot: &Slot) -> Result<(), Error> {
    let _ = (conn, entry_id, slot);
    todo!("collection::update_entry")
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    /// Most recently changed first.
    Updated,
    /// Most valuable (quantity × unit price, USD) first.
    Value,
    /// By set release date (newest first), then collector number.
    Set,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListOptions {
    /// Scryfall search syntax limiting the entries (`t:creature c:g`);
    /// blank lists everything.
    pub query: String,
    pub sort: Sort,
    pub limit: usize,
    pub offset: usize,
}

impl Default for ListOptions {
    fn default() -> Self {
        ListOptions {
            query: String::new(),
            sort: Sort::Name,
            limit: 200,
            offset: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CollectionPage {
    pub entries: Vec<CollectionEntry>,
    /// Entries matching the query in total (for paging).
    pub total: usize,
}

pub fn list(conn: &Connection, opts: &ListOptions) -> Result<CollectionPage, Error> {
    let _ = (conn, opts);
    todo!("collection::list")
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    /// Distinct Oracle cards.
    pub cards: u32,
    /// Distinct printings.
    pub printings: u32,
    /// Total copies.
    pub copies: u32,
    /// Sum of quantity × unit price over entries with a known price.
    pub value_usd: f64,
    pub value_eur: f64,
}

pub fn stats(conn: &Connection) -> Result<Stats, Error> {
    let _ = conn;
    todo!("collection::stats")
}

/// Copies owned per Oracle card (any printing, finish, condition), for the
/// given Oracle ids; ids with none owned are absent.
pub fn owned_counts(conn: &Connection, oracle_ids: &[&str]) -> Result<HashMap<String, u32>, Error> {
    let _ = (conn, oracle_ids);
    todo!("collection::owned_counts")
}

/// Every entry of an Oracle card, for a card detail view.
pub fn entries_for_card(conn: &Connection, oracle_id: &str) -> Result<Vec<CollectionEntry>, Error> {
    let _ = (conn, oracle_id);
    todo!("collection::entries_for_card")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode {
    /// Add the list's quantities to what's there.
    Add,
    /// Replace the whole collection with the list.
    Replace,
}

/// Import a card list ([`crate::decklist`] syntax; boards are ignored,
/// `*F*`/`*E*` set the finish). All or nothing.
pub fn import_text(conn: &Connection, text: &str, mode: ImportMode) -> Result<ImportReport, Error> {
    let _ = (conn, text, mode);
    todo!("collection::import_text")
}

/// The whole collection as a card list, one line per printing and finish,
/// sorted by name.
pub fn export_text(conn: &Connection, style: Style) -> Result<Exported, Error> {
    let _ = (conn, style);
    todo!("collection::export_text")
}
