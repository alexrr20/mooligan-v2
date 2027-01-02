//! The user's card collection: owned copies by printing, finish, condition
//! and language.
//!
//! Stored in the user database ([`crate::db::open_user`]); every function
//! takes a user connection. Writes follow the sync conventions documented
//! on the user schema in [`crate::db`], and take copies that are gone out of
//! the groups they were in ([`crate::groups`]).
//!
//! Writes run in a transaction of their own (`unchecked_transaction`), so
//! they must not be called while the connection is already inside one.

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};

use crate::cards::{SUMMARY_COLUMNS, SUMMARY_LEN, summary_row};
use crate::decklist::{self, ExportEntry, Exported, ImportReport, Resolved, Style};
use crate::model::{Board, CardSummary, Condition, Finish, Marketplace};
use crate::search;
use crate::{groups, ids};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// The printing id isn't in the catalog.
    #[error("card not found in the catalog: {0}")]
    UnknownCard(String),
    /// The printing isn't made in this finish (per Scryfall's `finishes`).
    #[error("{card_id} doesn't come in {finish}")]
    UnavailableFinish {
        card_id: String,
        finish: &'static str,
    },
    #[error("collection entry not found: {0}")]
    NotFound(String),
    /// Replacing cards with a list that has none that are in the catalog,
    /// which would just remove them all.
    #[error("none of the list's cards were found, so nothing was replaced")]
    NothingListed,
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
    /// The pile it is, with its language spelled out.
    pub fn slot(&self) -> Slot {
        Slot {
            card_id: self.card_id.clone(),
            finish: self.finish,
            condition: self.condition,
            lang: Some(self.lang.clone()),
        }
    }

    /// Price of one copy in its finish, if known.
    pub fn unit_price(&self, market: Marketplace) -> Option<f64> {
        self.card.as_ref()?.prices.on(market, self.finish)
    }
}

/// Add `delta` copies to a slot (negative removes, never below 0; 0
/// soft-deletes it). Returns the new quantity.
///
/// The printing must be in the catalog, unless the slot (with an explicit
/// language) already holds copies of it, so copies of a printing that left
/// the catalog can still be changed.
pub fn add(conn: &Connection, slot: &Slot, delta: i32) -> Result<u32, Error> {
    let tx = conn.unchecked_transaction()?;
    let key = resolve_slot(&tx, slot)?;
    let current = live_quantity(&tx, &key)?;
    let quantity =
        u32::try_from((i64::from(current) + i64::from(delta)).max(0)).unwrap_or(u32::MAX);
    if quantity > current {
        check_finish(&tx, &key)?;
    }
    set_slot(&tx, &key, quantity)?;
    groups::trim(&tx, Some(&key.card_id))?;
    tx.commit()?;
    Ok(quantity)
}

/// Set a slot's quantity (0 soft-deletes it).
pub fn set_quantity(conn: &Connection, slot: &Slot, quantity: u32) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    let key = resolve_slot(&tx, slot)?;
    if quantity > live_quantity(&tx, &key)? {
        check_finish(&tx, &key)?;
    }
    set_slot(&tx, &key, quantity)?;
    groups::trim(&tx, Some(&key.card_id))?;
    tx.commit()?;
    Ok(())
}

/// Change an entry's printing, finish, condition or language, merging into
/// an existing entry with the same slot.
///
/// The entry's row is changed in place unless the new slot already has a
/// row: then that row (revived if it was deleted) takes the copies and the
/// entry's row is soft-deleted. Copies in groups of owned cards stay in them.
pub fn update_entry(conn: &Connection, entry_id: &str, slot: &Slot) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    let (current, quantity): ([String; 4], u32) = tx
        .prepare_cached(
            "SELECT card_id, finish, condition, lang, quantity FROM collection_cards
             WHERE id = ?1 AND deleted_at IS NULL",
        )?
        .query_row([entry_id], |r| {
            Ok(([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get(4)?))
        })
        .optional()?
        .ok_or_else(|| Error::NotFound(entry_id.to_string()))?;
    let target = resolve_slot(&tx, slot)?;
    check_finish(&tx, &target)?;
    let [card_id, finish, condition, lang] = &current;
    if *card_id == target.card_id
        && finish == target.finish
        && condition == target.condition
        && *lang == target.lang
    {
        return Ok(());
    }
    let now = ids::now_ms();
    match slot_row(&tx, &target)? {
        Some(row) => {
            let merged = if row.live {
                row.quantity.saturating_add(quantity)
            } else {
                quantity
            };
            write_row(&tx, &row.id, &target.oracle_id, merged, now)?;
            soft_delete(&tx, entry_id, now)?;
        }
        None => {
            tx.prepare_cached(
                "UPDATE collection_cards
                 SET card_id = ?2, oracle_id = ?3, finish = ?4, condition = ?5, lang = ?6,
                     updated_at = max(?7, updated_at + 1)
                 WHERE id = ?1",
            )?
            .execute(params![
                entry_id,
                target.card_id,
                target.oracle_id,
                target.finish,
                target.condition,
                target.lang,
                now
            ])?;
        }
    }
    groups::follow(&tx, current.each_ref().map(String::as_str), &target)?;
    tx.commit()?;
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Name,
    /// Most recently changed first.
    Updated,
    /// Most valuable (quantity × unit price) first.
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
    /// Whose prices [`Sort::Value`] goes by.
    pub market: Marketplace,
    pub limit: usize,
    pub offset: usize,
}

impl Default for ListOptions {
    fn default() -> Self {
        ListOptions {
            query: String::new(),
            sort: Sort::Name,
            market: Marketplace::default(),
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

/// A page of entries.
///
/// A non-blank query is matched against each entry's printing like a
/// search with every printing shown, so search's default visibility rules
/// apply: entries whose printing search hides by default (other-language
/// printings from an `all_cards` catalog, tokens, art cards, …) only show
/// when the query asks for them (`lang:ja`, `t:token`, `include:extras`).
/// Entries whose printing has left the catalog only show with a blank
/// query. Display keywords (`order:`, `unique:`, …) are ignored.
pub fn list(conn: &Connection, opts: &ListOptions) -> Result<CollectionPage, Error> {
    list_from(conn, &Source::own(), opts)
}

/// Where entries are read from: the user's collection, or another table
/// laid out like it (a friend's, see [`crate::friends`], or a group's, see
/// [`crate::groups`]), listed, totalled and exported the same way.
pub(crate) struct Source {
    /// A table or subquery aliased `cc`, with the columns [`ENTRY_COLUMNS`]
    /// reads.
    pub table: &'static str,
    /// The condition picking `table`'s rows, given the number its first
    /// parameter is to have.
    pub scope: fn(usize) -> String,
    /// The parameters `scope` uses.
    pub params: Vec<Value>,
}

impl Source {
    pub fn own() -> Source {
        Source {
            table: "collection_cards cc",
            scope: |_| "cc.deleted_at IS NULL".to_string(),
            params: Vec::new(),
        }
    }
}

/// [`list`], over `source`.
pub(crate) fn list_from(
    conn: &Connection,
    source: &Source,
    opts: &ListOptions,
) -> Result<CollectionPage, Error> {
    let (filter, mut params) = if opts.query.trim().is_empty() {
        (String::new(), Vec::new())
    } else {
        let (sql, params) = search::card_filter(&opts.query)?;
        (
            format!(" AND EXISTS (SELECT 1 FROM cards WHERE cards.id = cc.card_id AND {sql})"),
            params,
        )
    };
    // The query's parameters are numbered from 1, so the source's go after.
    let scope = (source.scope)(params.len() + 1);
    params.extend(source.params.iter().cloned());
    let where_clause = format!("{scope} AND {}{filter}", known_keys());
    let table = source.table;

    let total: i64 = conn
        .prepare_cached(&format!(
            "SELECT count(*) FROM {table} WHERE {where_clause}"
        ))?
        .query_row(params_from_iter(&params), |r| r.get(0))?;
    let total = usize::try_from(total).unwrap_or(0);
    if opts.limit == 0 || opts.offset >= total {
        return Ok(CollectionPage {
            entries: Vec::new(),
            total,
        });
    }

    params.push(Value::Integer(
        i64::try_from(opts.limit).unwrap_or(i64::MAX),
    ));
    params.push(Value::Integer(
        i64::try_from(opts.offset).unwrap_or(i64::MAX),
    ));
    let n = params.len();
    let sql = format!(
        "SELECT {SUMMARY_COLUMNS}, {ENTRY_COLUMNS} FROM {table} {ENTRY_JOINS}
         WHERE {where_clause}
         ORDER BY {} LIMIT ?{} OFFSET ?{n}",
        order_by(opts.sort, opts.market),
        n - 1
    );
    let entries = conn
        .prepare_cached(&sql)?
        .query_map(params_from_iter(&params), entry_row)?
        .collect::<Result<_, _>>()?;
    Ok(CollectionPage { entries, total })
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

impl Stats {
    pub fn value(&self, market: Marketplace) -> f64 {
        match market {
            Marketplace::TcgPlayer => self.value_usd,
            Marketplace::Cardmarket => self.value_eur,
        }
    }
}

/// Collection totals. Values use each entry's finish
/// ([`CollectionEntry::unit_price`]).
pub fn stats(conn: &Connection) -> Result<Stats, Error> {
    stats_from(conn, &Source::own())
}

/// [`stats`], over `source`.
pub(crate) fn stats_from(conn: &Connection, source: &Source) -> Result<Stats, Error> {
    let stats = conn
        .prepare_cached(&format!(
            "SELECT count(DISTINCT cc.oracle_id), count(DISTINCT cc.card_id),
                    coalesce(sum(cc.quantity), 0),
                    coalesce(sum(cc.quantity * {}), 0.0),
                    coalesce(sum(cc.quantity * {}), 0.0)
             FROM {} LEFT JOIN cards c ON c.id = cc.card_id
             WHERE {}",
            unit_price(Marketplace::TcgPlayer),
            unit_price(Marketplace::Cardmarket),
            source.table,
            (source.scope)(1)
        ))?
        .query_row(params_from_iter(&source.params), |r| {
            Ok(Stats {
                cards: r.get(0)?,
                printings: r.get(1)?,
                copies: r.get(2)?,
                value_usd: r.get(3)?,
                value_eur: r.get(4)?,
            })
        })?;
    Ok(stats)
}

/// Copies owned per Oracle card (any printing, finish, condition), for the
/// given Oracle ids; ids with none owned are absent.
pub fn owned_counts(conn: &Connection, oracle_ids: &[&str]) -> Result<HashMap<String, u32>, Error> {
    if oracle_ids.is_empty() {
        return Ok(HashMap::new());
    }
    // One bound JSON array rather than a variable number of placeholders.
    let ids = serde_json::Value::from(oracle_ids.to_vec()).to_string();
    let counts = conn
        .prepare_cached(
            "SELECT oracle_id, sum(quantity) FROM collection_cards
             WHERE deleted_at IS NULL AND oracle_id IN (SELECT value FROM json_each(?1))
             GROUP BY oracle_id",
        )?
        .query_map([ids], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(counts)
}

/// Copies in the collection of each pile of these printings. The languages of
/// the slots are spelled out, as [`CollectionEntry::slot`]'s.
pub fn quantities(conn: &Connection, card_ids: &[&str]) -> Result<HashMap<Slot, u32>, Error> {
    // One bound JSON array rather than a variable number of placeholders.
    let ids = serde_json::Value::from(card_ids.to_vec()).to_string();
    let mut found = HashMap::new();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT cc.card_id, cc.finish, cc.condition, cc.lang, cc.quantity
         FROM collection_cards cc
         WHERE cc.card_id IN (SELECT value FROM json_each(?1)) AND cc.deleted_at IS NULL AND {}",
        known_keys()
    ))?;
    let mut rows = stmt.query([ids])?;
    while let Some(r) = rows.next()? {
        found.insert(slot_columns(r)?, r.get(4)?);
    }
    Ok(found)
}

/// The slot in a row's first four columns: printing, finish, condition and
/// language.
pub(crate) fn slot_columns(r: &Row) -> rusqlite::Result<Slot> {
    Ok(Slot {
        card_id: r.get(0)?,
        finish: Finish::from_key(&r.get::<_, String>(1)?).unwrap_or_default(),
        condition: Condition::from_key(&r.get::<_, String>(2)?).unwrap_or_default(),
        lang: Some(r.get(3)?),
    })
}

/// Every entry of an Oracle card, for a card detail view: newest printing
/// first, then by finish, condition and language.
pub fn entries_for_card(conn: &Connection, oracle_id: &str) -> Result<Vec<CollectionEntry>, Error> {
    let sql = format!(
        "SELECT {SUMMARY_COLUMNS}, {ENTRY_COLUMNS} FROM collection_cards cc {ENTRY_JOINS}
         WHERE cc.oracle_id = ?1 AND cc.deleted_at IS NULL AND {}
         ORDER BY {PRINTING_ORDER}, {}",
        known_keys(),
        slot_order()
    );
    let entries = conn
        .prepare_cached(&sql)?
        .query_map([oracle_id], entry_row)?
        .collect::<Result<_, _>>()?;
    Ok(entries)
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
///
/// Copies are near mint, in the printing's language, unless the list (a CSV)
/// says otherwise. In
/// [`ImportMode::Replace`], slots the list keeps are updated in place and
/// every other entry is soft-deleted. There, a list without a card that's in
/// the catalog is an error.
pub fn import_text(conn: &Connection, text: &str, mode: ImportMode) -> Result<ImportReport, Error> {
    let list = decklist::parse(text);
    let resolved = decklist::resolve(conn, &list)?;
    if mode == ImportMode::Replace && resolved.entries.is_empty() {
        return Err(Error::NothingListed);
    }

    let tx = conn.unchecked_transaction()?;
    let slots = listed_slots(&tx, &resolved)?;

    if mode == ImportMode::Replace {
        let keep: HashSet<(&str, &str, &str, &str)> = slots
            .iter()
            .map(|(k, _)| (k.card_id.as_str(), k.finish, k.condition, k.lang.as_str()))
            .collect();
        let live: Vec<(String, String, String, String, String)> = tx
            .prepare(
                "SELECT id, card_id, finish, condition, lang FROM collection_cards
                 WHERE deleted_at IS NULL",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        let now = ids::now_ms();
        for (id, card_id, finish, condition, lang) in &live {
            if !keep.contains(&(
                card_id.as_str(),
                finish.as_str(),
                condition.as_str(),
                lang.as_str(),
            )) {
                soft_delete(&tx, id, now)?;
            }
        }
    }
    for (key, quantity) in &slots {
        let quantity = match mode {
            ImportMode::Add => live_quantity(&tx, key)?.saturating_add(*quantity),
            ImportMode::Replace => *quantity,
        };
        set_slot(&tx, key, quantity)?;
    }
    groups::trim(&tx, None)?;
    tx.commit()?;
    Ok(crate::decks::import_report(list, resolved))
}

/// What a list adds when its copies are new: near mint, in the printing's
/// language, unless it says otherwise. One slot per pile, quantities summed, in
/// list order.
pub(crate) fn listed_slots(
    conn: &Connection,
    list: &Resolved,
) -> Result<Vec<(SlotKey, u32)>, Error> {
    let mut slots: Vec<(SlotKey, u32)> = Vec::new();
    let mut index: HashMap<SlotKey, usize> = HashMap::new();
    for e in list.entries.iter().filter(|e| e.entry.quantity > 0) {
        let slot = Slot {
            card_id: e.card_id.clone(),
            finish: e.entry.finish.unwrap_or_default(),
            condition: e.entry.condition.unwrap_or_default(),
            lang: e.entry.lang.clone(),
        };
        // Resolved first: a list may name the printing's own language on one
        // line and none on another.
        let key = resolve_slot(conn, &slot)?;
        match index.get(&key) {
            Some(&i) => slots[i].1 = slots[i].1.saturating_add(e.entry.quantity),
            None => {
                index.insert(key.clone(), slots.len());
                slots.push((key, e.entry.quantity));
            }
        }
    }
    Ok(slots)
}

/// The whole collection as a card list, sorted by name.
///
/// [`Style::Csv`] has a line per entry. The other formats can't express
/// conditions and languages: those of the same printing and finish are summed
/// into one line.
pub fn export_text(conn: &Connection, style: Style) -> Result<Exported, Error> {
    export_from(conn, &Source::own(), style)
}

/// [`export_text`], over `source`.
pub(crate) fn export_from(
    conn: &Connection,
    source: &Source,
    style: Style,
) -> Result<Exported, Error> {
    let sql = format!(
        "SELECT cc.card_id, cc.oracle_id, cc.finish, cc.quantity, cc.condition, cc.lang
         FROM {} LEFT JOIN cards c ON c.id = cc.card_id
         WHERE {}
         ORDER BY {NAME_ORDER}, cc.card_id, {}",
        source.table,
        (source.scope)(1),
        slot_order()
    );
    let entries: Vec<ExportEntry> = conn
        .prepare_cached(&sql)?
        .query_map(params_from_iter(&source.params), |r| {
            Ok(ExportEntry {
                board: Board::Main,
                card_id: r.get(0)?,
                oracle_id: r.get(1)?,
                finish: Finish::from_key(&r.get::<_, String>(2)?),
                quantity: r.get(3)?,
                condition: Condition::from_key(&r.get::<_, String>(4)?),
                lang: r.get(5)?,
                ..ExportEntry::default()
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(decklist::export(conn, None, &entries, style)?)
}

// ---------------------------------------------------------------------------
// Slots

/// A slot as stored: keys as strings, language resolved, plus the card's
/// Oracle id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct SlotKey {
    pub card_id: String,
    pub oracle_id: String,
    pub finish: &'static str,
    pub condition: &'static str,
    pub lang: String,
}

impl SlotKey {
    pub fn new(card_id: &str, oracle_id: String, slot: &Slot, lang: String) -> Self {
        SlotKey {
            card_id: card_id.to_string(),
            oracle_id,
            finish: slot.finish.as_str(),
            condition: slot.condition.as_str(),
            lang,
        }
    }
}

/// The stored form of `slot`: its language (the printing's when `None`;
/// codes are lowercased) and its card's Oracle id.
///
/// A printing missing from the catalog is [`Error::UnknownCard`], unless
/// the slot names its language and already has live copies (then the row
/// supplies the Oracle id).
pub(crate) fn resolve_slot(conn: &Connection, slot: &Slot) -> Result<SlotKey, Error> {
    let lang = slot
        .lang
        .as_deref()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty());
    let printing: Option<(String, String)> = conn
        .prepare_cached("SELECT coalesce(oracle_id, id), lang FROM cards WHERE id = ?1")?
        .query_row([&slot.card_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let unknown = || Error::UnknownCard(slot.card_id.clone());
    match (printing, lang) {
        (Some((oracle_id, own_lang)), lang) => Ok(SlotKey::new(
            &slot.card_id,
            oracle_id,
            slot,
            lang.unwrap_or(own_lang),
        )),
        (None, Some(lang)) => {
            let mut key = SlotKey::new(&slot.card_id, String::new(), slot, lang);
            let row = slot_row(conn, &key)?
                .filter(|r| r.live)
                .ok_or_else(unknown)?;
            key.oracle_id = row.oracle_id;
            Ok(key)
        }
        (None, None) => Err(unknown()),
    }
}

/// Refuse to add copies in a finish the printing isn't made in. Lenient
/// where the catalog can't tell: a printing that left the catalog, or one
/// with no finishes listed. (Removing copies is never checked, and list
/// imports aren't either: they keep what the list says.)
pub(crate) fn check_finish(conn: &Connection, key: &SlotKey) -> Result<(), Error> {
    let finishes: Option<String> = conn
        .prepare_cached("SELECT finishes FROM cards WHERE id = ?1")?
        .query_row([&key.card_id], |r| r.get(0))
        .optional()?;
    match finishes {
        Some(f) if f != "[]" && !f.contains(&format!("\"{}\"", key.finish)) => {
            Err(Error::UnavailableFinish {
                card_id: key.card_id.clone(),
                finish: key.finish,
            })
        }
        _ => Ok(()),
    }
}

/// A `collection_cards` row, live or soft-deleted.
struct SlotRow {
    id: String,
    oracle_id: String,
    quantity: u32,
    live: bool,
}

/// The row of a slot, including a soft-deleted one (the unique index covers
/// deleted rows, so there's at most one).
fn slot_row(conn: &Connection, key: &SlotKey) -> rusqlite::Result<Option<SlotRow>> {
    conn.prepare_cached(
        "SELECT id, oracle_id, quantity, deleted_at IS NULL FROM collection_cards
         WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4",
    )?
    .query_row(
        params![key.card_id, key.finish, key.condition, key.lang],
        |r| {
            Ok(SlotRow {
                id: r.get(0)?,
                oracle_id: r.get(1)?,
                quantity: r.get(2)?,
                live: r.get(3)?,
            })
        },
    )
    .optional()
}

pub(crate) fn live_quantity(conn: &Connection, key: &SlotKey) -> rusqlite::Result<u32> {
    Ok(slot_row(conn, key)?
        .filter(|r| r.live)
        .map_or(0, |r| r.quantity))
}

/// Set a slot to `quantity`: 0 soft-deletes it, a soft-deleted row is
/// revived rather than a new one inserted, an unchanged one isn't written.
pub(crate) fn set_slot(conn: &Connection, key: &SlotKey, quantity: u32) -> rusqlite::Result<()> {
    let now = ids::now_ms();
    match slot_row(conn, key)? {
        Some(r) if r.live && r.quantity == quantity => Ok(()),
        Some(r) if r.live && quantity == 0 => soft_delete(conn, &r.id, now),
        _ if quantity == 0 => Ok(()),
        // A live row keeps its Oracle id; a revived one takes the catalog's.
        Some(r) if r.live => write_row(conn, &r.id, &r.oracle_id, quantity, now),
        Some(r) => write_row(conn, &r.id, &key.oracle_id, quantity, now),
        None => {
            conn.prepare_cached(
                "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition, lang,
                                               quantity, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?
            .execute(params![
                ids::new_id(),
                key.card_id,
                key.oracle_id,
                key.finish,
                key.condition,
                key.lang,
                quantity,
                now
            ])?;
            Ok(())
        }
    }
}

/// Set a row's quantity, reviving it if it was deleted.
fn write_row(
    conn: &Connection,
    id: &str,
    oracle_id: &str,
    quantity: u32,
    now: i64,
) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "UPDATE collection_cards SET quantity = ?2, oracle_id = ?3, deleted_at = NULL,
                updated_at = max(?4, updated_at + 1)
         WHERE id = ?1",
    )?
    .execute(params![id, quantity, oracle_id, now])?;
    Ok(())
}

fn soft_delete(conn: &Connection, id: &str, now: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "UPDATE collection_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE id = ?1",
    )?
    .execute(params![id, now])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Reading entries

/// Columns read by [`entry_row`] after [`SUMMARY_COLUMNS`], from `cc` with
/// [`ENTRY_JOINS`].
const ENTRY_COLUMNS: &str =
    "cc.id, cc.card_id, cc.oracle_id, cc.finish, cc.condition, cc.lang, cc.quantity, cc.updated_at";

/// The catalog rows of an entry `cc`.
const ENTRY_JOINS: &str = "LEFT JOIN cards c ON c.id = cc.card_id
LEFT JOIN card_images i ON i.card_id = cc.card_id";

/// Unit price of an entry's finish (NULL when unknown), as in [`Prices::on`].
///
/// [`Prices::on`]: crate::model::Prices::on
fn unit_price(market: Marketplace) -> String {
    let (nonfoil, foil) = market.columns();
    format!("(CASE WHEN cc.finish = 'nonfoil' THEN c.{nonfoil} ELSE c.{foil} END)")
}

/// By card name; entries missing from the catalog last.
const NAME_ORDER: &str = "c.name_folded IS NULL, c.name_folded, c.name";

/// Newest printing first, then set and collector number (numerically, then
/// as text); entries missing from the catalog last.
const PRINTING_ORDER: &str = "c.released_at IS NULL, c.released_at DESC, c.set_code, \
CAST(c.collector_number AS INTEGER), c.collector_number";

/// Rank of `cc.finish` in [`Finish::ALL`] order.
fn finish_rank() -> String {
    rank("cc.finish", Finish::ALL.map(Finish::as_str))
}

/// Within one printing: finish, condition (best first), language, row.
fn slot_order() -> String {
    format!(
        "{}, {}, cc.lang, cc.id",
        finish_rank(),
        rank("cc.condition", Condition::ALL.map(Condition::as_str))
    )
}

fn rank<const N: usize>(column: &str, keys: [&str; N]) -> String {
    let whens: String = keys
        .iter()
        .enumerate()
        .map(|(i, k)| format!(" WHEN '{k}' THEN {i}"))
        .collect();
    format!("(CASE {column}{whens} ELSE {N} END)")
}

/// Rows whose finish and condition this version knows (a newer version
/// syncing a new key mustn't break listing).
pub(crate) fn known_keys() -> String {
    let list = |keys: &[&str]| {
        keys.iter()
            .map(|k| format!("'{k}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "cc.finish IN ({}) AND cc.condition IN ({})",
        list(&Finish::ALL.map(Finish::as_str)),
        list(&Condition::ALL.map(Condition::as_str))
    )
}

fn order_by(sort: Sort, market: Marketplace) -> String {
    let slot = slot_order();
    match sort {
        Sort::Name => format!("{NAME_ORDER}, {PRINTING_ORDER}, {slot}"),
        Sort::Updated => "cc.updated_at DESC, cc.id DESC".to_string(),
        Sort::Value => {
            let unit = unit_price(market);
            format!(
                "(cc.quantity * {unit}) IS NULL, cc.quantity * {unit} DESC, \
                 {NAME_ORDER}, {PRINTING_ORDER}, {slot}"
            )
        }
        Sort::Set => format!("{PRINTING_ORDER}, {NAME_ORDER}, {slot}"),
    }
}

/// A row selecting [`SUMMARY_COLUMNS`], [`ENTRY_COLUMNS`]. Callers filter with [`known_keys`],
/// so unknown keys can't occur; they'd read as the defaults.
fn entry_row(r: &Row) -> rusqlite::Result<CollectionEntry> {
    let card = match r.get::<_, Option<String>>(0)? {
        Some(_) => Some(summary_row(r)?),
        None => None,
    };
    let n = SUMMARY_LEN;
    let finish: String = r.get(n + 3)?;
    let condition: String = r.get(n + 4)?;
    Ok(CollectionEntry {
        id: r.get(n)?,
        card_id: r.get(n + 1)?,
        oracle_id: r.get(n + 2)?,
        finish: Finish::from_key(&finish).unwrap_or_default(),
        condition: Condition::from_key(&condition).unwrap_or_default(),
        lang: r.get(n + 5)?,
        quantity: r.get(n + 6)?,
        card,
        updated_at: r.get(n + 7)?,
    })
}
