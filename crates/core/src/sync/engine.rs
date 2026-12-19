//! Finding local changes and merging the server's, with no network.
//!
//! The base tables (`sync_*`, see [`crate::db`]) hold the server's state as
//! last seen. A round is:
//!
//! 1. [`begin`]: local − base becomes the outbox's batch (or the batch of an
//!    interrupted round is taken again, unchanged).
//! 2. The batch is sent and the account's news comes back. The database is
//!    free meanwhile.
//! 3. [`finish`]: the batch is added to the base (the server has it now),
//!    then each received row is merged and becomes the new base:
//!    - collection: `local = remote + (local - base)`, so edits made
//!      anywhere add up;
//!    - deck slots and fields: `local = remote` where `local == base`;
//!      otherwise the local edit stays and is sent next.
//!
//! A round belongs to one sign-in ([`Identity`]): the answer came with its
//! token, so it's only merged while that sign-in is the database's.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use mooligan_protocol::validate::clip;
use mooligan_protocol::{
    Batch, Changes, CollectionChange, CollectionRow, DeckCardChange, DeckCardRow, DeckChange,
    DeckRow, MAX_BATCH_CHANGES, MAX_DECK_DESCRIPTION, MAX_DECK_NAME, MAX_QUANTITY, SyncResponse,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::Error;
use super::account::Identity;
use crate::ids;

/// Most text (deck names and descriptions, in bytes) in one batch, to stay
/// well under the server's request size limit.
const MAX_BATCH_TEXT: usize = 2 * 1024 * 1024;

/// One exchange with the server, as started by [`begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    identity: Identity,
    pub cursor: i64,
    pub epoch: Option<String>,
    pub batch: Option<Batch>,
    /// On the first round after linking: the local decks as they were when
    /// it began. See [`Snapshot`].
    first: Option<Snapshot>,
}

/// The local decks and deck slots when a first round began. The base was
/// reset by linking, so it can't tell edits from what was already here; the
/// server's values win over what was already here (see [`merge_deck`]), but
/// not over edits made while the round was out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Snapshot {
    /// Deck id → name, format, description.
    decks: HashMap<String, DeckFields>,
    /// (deck, board, card) → quantity; 0 if removed.
    slots: HashMap<[String; 3], i64>,
}

type DeckFields = (String, Option<String>, String);

impl Snapshot {
    fn take(conn: &Connection) -> rusqlite::Result<Self> {
        let mut snapshot = Snapshot::default();
        let mut decks = conn
            .prepare("SELECT id, name, format, description FROM decks WHERE deleted_at IS NULL")?;
        let mut rows = decks.query([])?;
        while let Some(r) = rows.next()? {
            snapshot
                .decks
                .insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?));
        }
        let mut slots = conn.prepare(
            "SELECT deck_id, board, card_id,
                    CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM deck_cards",
        )?;
        let mut rows = slots.query([])?;
        while let Some(r) = rows.next()? {
            snapshot
                .slots
                .insert([r.get(0)?, r.get(1)?, r.get(2)?], r.get(3)?);
        }
        Ok(snapshot)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Merged {
    pub decks_changed: bool,
    pub collection_changed: bool,
    pub received: usize,
}

/// Take the write lock up front: these transactions read, then write, and
/// another process may be syncing the same file.
fn write_tx(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

impl Round {
    /// The sign-in the round is for.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
}

/// The cursor and whether this account ever synced here, if `identity` is
/// the one signed in; [`Error::SignedOut`] or [`Error::AccountChanged`] if not.
fn signed_in_as(conn: &Connection, identity: &Identity) -> Result<(i64, bool), Error> {
    let (account_id, token_key, cursor, synced_before): (String, String, i64, bool) = conn
        .query_row(
            "SELECT account_id, token_key, cursor, last_synced_at IS NOT NULL
             FROM sync_state WHERE signed_in",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or(Error::SignedOut)?;
    if account_id != identity.account_id || token_key != identity.token_key {
        return Err(Error::AccountChanged);
    }
    Ok((cursor, synced_before))
}

fn epoch(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT epoch FROM sync_state", [], |r| r.get(0))
}

/// Whether the database is as `round` found it: the same cursor, epoch and
/// outbox, so no other round was finished or reconciled meanwhile. An error
/// if `round`'s sign-in isn't the database's any more.
fn unchanged_since(tx: &Transaction, round: &Round) -> Result<bool, Error> {
    let (cursor, _) = signed_in_as(tx, &round.identity)?;
    let pending = outbox(tx)?;
    Ok(cursor == round.cursor
        && epoch(tx)? == round.epoch
        && pending.as_ref().map(|b| &b.id) == round.batch.as_ref().map(|b| &b.id))
}

/// Save where the next round starts. The epoch is the answer's, if it has one.
fn save_cursor(tx: &Transaction, pages: &[SyncResponse], cursor: i64) -> rusqlite::Result<()> {
    let epoch = pages
        .last()
        .map(|p| p.epoch.as_str())
        .filter(|e| !e.is_empty());
    tx.execute(
        "UPDATE sync_state SET cursor = ?1, epoch = coalesce(?2, epoch), last_synced_at = ?3",
        params![cursor, epoch, ids::now_ms()],
    )?;
    Ok(())
}

fn outbox(conn: &Connection) -> Result<Option<Batch>, Error> {
    let row: Option<(String, String)> = conn
        .query_row("SELECT batch_id, changes FROM sync_outbox", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    row.map(|(id, changes)| {
        let changes = serde_json::from_str(&changes).map_err(|e| Error::Damaged(e.to_string()))?;
        Ok(Batch { id, changes })
    })
    .transpose()
}

/// Start a round for `identity`: the batch to send (if anything changed) and
/// from where to ask for news. An error if `identity` isn't signed in.
///
/// The first round on an account only asks. This device may have decks the
/// account has too, in a newer version; with an empty base they'd look new
/// and overwrite it.
pub fn begin(conn: &Connection, identity: &Identity) -> Result<Round, Error> {
    let tx = write_tx(conn)?;
    let (cursor, synced_before) = signed_in_as(&tx, identity)?;
    let epoch = epoch(&tx)?;
    let mut batch = outbox(&tx)?;
    if batch.is_none() && synced_before {
        let changes = local_changes(&tx, MAX_BATCH_CHANGES)?;
        if !changes.is_empty() {
            let new = Batch {
                id: ids::new_id(),
                changes,
            };
            let json =
                serde_json::to_string(&new.changes).map_err(|e| Error::Damaged(e.to_string()))?;
            tx.execute(
                "INSERT INTO sync_outbox (id, batch_id, changes) VALUES (1, ?1, ?2)",
                params![new.id, json],
            )?;
            batch = Some(new);
        }
    }
    let first = (!synced_before).then(|| Snapshot::take(&tx)).transpose()?;
    tx.commit()?;
    Ok(Round {
        identity: identity.clone(),
        cursor,
        epoch,
        batch,
        first,
    })
}

/// Forget the round's batch, which the server refused as a whole. The next
/// round works out the changes anew. Does nothing if the outbox moved on, and
/// is an error if the round's sign-in isn't the database's any more.
pub fn drop_batch(conn: &Connection, round: &Round) -> Result<(), Error> {
    let tx = write_tx(conn)?;
    signed_in_as(&tx, &round.identity)?;
    if let Some(batch) = &round.batch {
        tx.execute("DELETE FROM sync_outbox WHERE batch_id = ?1", [&batch.id])?;
    }
    tx.commit()?;
    Ok(())
}

/// Whether anything waits to be sent.
pub fn has_local_changes(conn: &Connection) -> Result<bool, Error> {
    Ok(outbox(conn)?.is_some() || !local_changes(conn, 1)?.is_empty())
}

/// Finish a round with the server's answer, all its pages. `None` (and
/// nothing changes) if the database moved on since [`begin`]: another process
/// finished a round. An error (and nothing changes) if the round's sign-in
/// isn't the database's any more.
pub fn finish(
    conn: &Connection,
    round: &Round,
    pages: &[SyncResponse],
) -> Result<Option<Merged>, Error> {
    let tx = write_tx(conn)?;
    if !unchanged_since(&tx, round)? {
        return Ok(None);
    }
    if let Some(batch) = &round.batch {
        advance_base(&tx, &batch.changes)?;
        tx.execute("DELETE FROM sync_outbox", [])?;
    }

    let merged = merge_pages(&tx, pages, first_sync(&tx, round)?.as_deref())?;
    save_cursor(&tx, pages, pages.last().map_or(round.cursor, |p| p.cursor))?;
    tx.commit()?;
    Ok(Some(merged))
}

/// After the server was restored from a backup ([`ErrorCode::Resync`]):
/// merge everything it has (`pages`, asked from cursor 0), as if the base
/// were right. What the base has that the server doesn't is forgotten, so
/// it's sent again, unless it was removed here. The round's batch was refused
/// and goes too; its changes are still between the base and the local
/// tables.
///
/// As with [`finish`], `None` (and nothing changes) if another round was
/// finished or reconciled since [`begin`]: what it wrote must not be undone,
/// nor its batch dropped. An error if the round's sign-in isn't the
/// database's any more.
///
/// [`ErrorCode::Resync`]: mooligan_protocol::ErrorCode::Resync
pub fn reconcile(
    conn: &Connection,
    round: &Round,
    pages: &[SyncResponse],
) -> Result<Option<Merged>, Error> {
    let tx = write_tx(conn)?;
    if !unchanged_since(&tx, round)? {
        return Ok(None);
    }
    tx.execute("DELETE FROM sync_outbox", [])?;
    forget_unseen(&tx, pages)?;
    let merged = merge_pages(&tx, pages, first_sync(&tx, round)?.as_deref())?;
    save_cursor(&tx, pages, pages.last().map_or(0, |p| p.cursor))?;
    tx.commit()?;
    Ok(Some(merged))
}

/// If no sync has finished since the database was linked to `round`'s
/// account (the base was reset then, so it says nothing about what changed
/// here): what was here when the round began. If the round took no snapshot
/// (it began as a later round, so the link changed under it), what's here
/// now: nothing local is taken for an edit.
fn first_sync<'a>(tx: &Transaction, round: &'a Round) -> Result<Option<Cow<'a, Snapshot>>, Error> {
    if signed_in_as(tx, &round.identity)?.1 {
        return Ok(None);
    }
    Ok(Some(match &round.first {
        Some(snapshot) => Cow::Borrowed(snapshot),
        None => Cow::Owned(Snapshot::take(tx)?),
    }))
}

/// Merge the rows of every page. `first_sync`: see [`first_sync`].
fn merge_pages(
    tx: &Transaction,
    pages: &[SyncResponse],
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<Merged> {
    let mut merged = Merged::default();
    // A row can be in two pages if it changed in between. Only the last
    // (newest) one is merged: each merge compares the local row with the
    // base and then moves the base, so merging an earlier one too would make
    // a local edit look like none, or count a collection change twice.
    //
    // Decks go first: a card's deck may be on a later page.
    let decks = pages.iter().flat_map(|p| &p.decks);
    for row in latest(decks.clone(), |r| r.id.as_str()) {
        merged.decks_changed |= merge_deck(tx, row, first_sync)?;
    }
    let slots = pages.iter().flat_map(|p| &p.deck_cards);
    for row in latest(slots.clone(), |r| [&r.deck_id, &r.board, &r.card_id]) {
        merged.decks_changed |= merge_deck_card(tx, row, first_sync)?;
    }
    let entries = pages.iter().flat_map(|p| &p.collection);
    for row in latest(entries.clone(), CollectionKey::of_row) {
        merged.collection_changed |= merge_collection(tx, row)?;
    }
    merged.received = decks.count() + slots.count() + entries.count();
    Ok(merged)
}

/// The last of `rows` with each key, in their order.
fn latest<'a, R, K: Eq + Hash>(
    rows: impl Iterator<Item = &'a R> + Clone,
    key: impl Fn(&'a R) -> K,
) -> Vec<&'a R> {
    let mut last = HashMap::new();
    for (i, row) in rows.clone().enumerate() {
        last.insert(key(row), i);
    }
    rows.enumerate()
        .filter(|(i, row)| last[&key(row)] == *i)
        .map(|(_, row)| row)
        .collect()
}

/// Drop the base rows that aren't in `pages`, which hold all the server has.
fn forget_unseen(tx: &Transaction, pages: &[SyncResponse]) -> rusqlite::Result<()> {
    let decks: HashSet<&str> = pages
        .iter()
        .flat_map(|p| &p.decks)
        .map(|r| r.id.as_str())
        .collect();
    let slots: HashSet<[&str; 3]> = (pages.iter().flat_map(|p| &p.deck_cards))
        .map(|r| [r.deck_id.as_str(), &r.board, &r.card_id])
        .collect();
    let entries: HashSet<[&str; 4]> = (pages.iter().flat_map(|p| &p.collection))
        .map(|r| [r.card_id.as_str(), &r.finish, &r.condition, &r.lang])
        .collect();

    let mut ids = Vec::new();
    let mut stmt = tx.prepare("SELECT id FROM sync_decks")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let id: String = r.get(0)?;
        if !decks.contains(id.as_str()) {
            ids.push(id);
        }
    }
    for id in &ids {
        tx.execute("DELETE FROM sync_decks WHERE id = ?1", [id])?;
    }

    let mut keys = Vec::new();
    let mut stmt = tx.prepare("SELECT deck_id, board, card_id FROM sync_deck_cards")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: [String; 3] = [r.get(0)?, r.get(1)?, r.get(2)?];
        if !slots.contains(&key.each_ref().map(String::as_str)) {
            keys.push(key);
        }
    }
    for [deck_id, board, card_id] in &keys {
        tx.execute(
            "DELETE FROM sync_deck_cards WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3",
            params![deck_id, board, card_id],
        )?;
    }

    let mut keys = Vec::new();
    let mut stmt = tx.prepare("SELECT card_id, finish, condition, lang FROM sync_collection")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: [String; 4] = [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?];
        if !entries.contains(&key.each_ref().map(String::as_str)) {
            keys.push(key);
        }
    }
    for [card_id, finish, condition, lang] in &keys {
        tx.execute(
            "DELETE FROM sync_collection
             WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4",
            params![card_id, finish, condition, lang],
        )?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local changes

/// Up to `limit` changes that turn the base into the local tables. Decks come
/// first so they reach the server no later than their cards.
///
/// Rows the server wouldn't take (only possible in a damaged or hand-edited
/// database) are left out and stay local.
fn local_changes(conn: &Connection, limit: usize) -> rusqlite::Result<Changes> {
    let mut changes = Changes {
        decks: changed_decks(conn, limit)?,
        ..Changes::default()
    };
    // Cards wait until every deck is sent.
    if changes.len() < limit {
        changes.deck_cards = changed_deck_cards(conn, &changes.decks, limit - changes.len())?;
    }
    if changes.len() < limit {
        changes.collection = changed_collection(conn, limit - changes.len())?;
    }
    Ok(changes)
}

fn changed_decks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<DeckChange>> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.id, d.name, d.format, d.description, d.deleted_at IS NOT NULL, d.created_at,
                b.name, b.format, b.description
         FROM decks d LEFT JOIN sync_decks b ON b.id = d.id
         WHERE CASE WHEN b.id IS NULL THEN d.deleted_at IS NULL
                    ELSE NOT b.deleted AND (d.deleted_at IS NOT NULL OR d.name <> b.name
                         OR d.format IS NOT b.format OR d.description <> b.description) END
         ORDER BY d.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    let mut text = 0;
    while let Some(r) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let name = clip(&r.get::<_, String>(1)?, MAX_DECK_NAME);
        let format: Option<String> = r.get(2)?;
        let description = clip(&r.get::<_, String>(3)?, MAX_DECK_DESCRIPTION);
        let deleted: bool = r.get(4)?;
        let base_name: Option<String> = r.get(6)?;
        let change = match base_name {
            None => DeckChange {
                id: r.get(0)?,
                name: Some(name),
                format: Some(format),
                description: Some(description),
                deleted: false,
                created_at: r.get(5)?,
            },
            Some(base_name) => {
                let base_format: Option<String> = r.get(7)?;
                let base_description: String = r.get(8)?;
                DeckChange {
                    id: r.get(0)?,
                    name: (!deleted && name != base_name).then_some(name),
                    format: (!deleted && format != base_format).then_some(format),
                    description: (!deleted && description != base_description)
                        .then_some(description),
                    deleted,
                    created_at: r.get(5)?,
                }
            }
        };
        // Nothing left once the text is clipped.
        let empty = !change.deleted
            && change.name.is_none()
            && change.format.is_none()
            && change.description.is_none();
        if empty || !change.is_valid() {
            continue;
        }
        text += change.name.as_ref().map_or(0, String::len)
            + change.description.as_ref().map_or(0, String::len);
        if text > MAX_BATCH_TEXT && !out.is_empty() {
            break;
        }
        out.push(change);
    }
    Ok(out)
}

/// Changed slots of decks the server knows or gets in the same batch
/// (`sending`); it drops cards of any other deck. Deleted decks take their
/// cards with them.
fn changed_deck_cards(
    conn: &Connection,
    sending: &[DeckChange],
    limit: usize,
) -> rusqlite::Result<Vec<DeckCardChange>> {
    let sending: HashSet<&str> = sending.iter().map(|d| d.id.as_str()).collect();
    // The base has no Oracle id for a removed slot's change, but the local
    // row is still there, soft-deleted.
    let mut stmt = conn.prepare_cached(
        "SELECT dc.deck_id, dc.board, dc.card_id, dc.oracle_id,
                CASE WHEN dc.deleted_at IS NULL THEN min(dc.quantity, ?1) ELSE 0 END AS q,
                bd.id IS NOT NULL
         FROM deck_cards dc
         JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
         LEFT JOIN sync_decks bd ON bd.id = dc.deck_id
         LEFT JOIN sync_deck_cards b
           ON b.deck_id = dc.deck_id AND b.board = dc.board AND b.card_id = dc.card_id
         WHERE bd.deleted IS NOT 1 AND q <> coalesce(b.quantity, 0)
         ORDER BY dc.deck_id, dc.board, dc.card_id",
    )?;
    let mut rows = stmt.query([MAX_QUANTITY])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let change = DeckCardChange {
            deck_id: r.get(0)?,
            board: r.get(1)?,
            card_id: r.get(2)?,
            oracle_id: r.get(3)?,
            quantity: r.get(4)?,
        };
        let known: bool = r.get(5)?;
        if (known || sending.contains(change.deck_id.as_str())) && change.is_valid() {
            out.push(change);
        }
    }
    Ok(out)
}

fn changed_collection(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<CollectionChange>> {
    // A full join because an entry moved to another slot leaves no local row
    // for its old one (`collection::update_entry`).
    let mut stmt = conn.prepare_cached(
        "SELECT coalesce(c.card_id, b.card_id) AS card, coalesce(c.finish, b.finish) AS fin,
                coalesce(c.condition, b.condition) AS cond, coalesce(c.lang, b.lang) AS lng,
                coalesce(c.oracle_id, b.oracle_id),
                coalesce(min(c.quantity, ?1), 0) - coalesce(b.quantity, 0) AS delta
         FROM (SELECT * FROM collection_cards WHERE deleted_at IS NULL) c
         FULL JOIN sync_collection b
           ON b.card_id = c.card_id AND b.finish = c.finish
              AND b.condition = c.condition AND b.lang = c.lang
         WHERE delta <> 0
         ORDER BY card, fin, cond, lng",
    )?;
    let rows = stmt.query_map([MAX_QUANTITY], |r| {
        Ok(CollectionChange {
            card_id: r.get(0)?,
            finish: r.get(1)?,
            condition: r.get(2)?,
            lang: r.get(3)?,
            oracle_id: r.get(4)?,
            delta: r.get(5)?,
        })
    })?;
    rows.filter(|c| c.as_ref().map_or(true, CollectionChange::is_valid))
        .take(limit)
        .collect()
}

// ---------------------------------------------------------------------------
// The base

/// Record that the server has `changes`.
fn advance_base(tx: &Transaction, changes: &Changes) -> rusqlite::Result<()> {
    for d in &changes.decks {
        // A new deck's change has every field.
        tx.prepare_cached(
            "INSERT INTO sync_decks (id, name, format, description, deleted)
             VALUES (?1, coalesce(?2, ''), ?4, coalesce(?5, ''), ?6)
             ON CONFLICT (id) DO UPDATE SET
                 name = coalesce(?2, name),
                 format = CASE WHEN ?3 THEN ?4 ELSE format END,
                 description = coalesce(?5, description),
                 deleted = deleted OR ?6",
        )?
        .execute(params![
            d.id,
            d.name,
            d.format.is_some(),
            d.format.as_ref().and_then(|f| f.as_deref()),
            d.description,
            d.deleted
        ])?;
        if d.deleted {
            forget_deck_cards(tx, &d.id)?;
        }
    }
    for c in &changes.deck_cards {
        set_deck_card_base(tx, &c.deck_id, &c.board, &c.card_id, c.quantity)?;
    }
    for c in &changes.collection {
        let key = CollectionKey::of_change(c);
        let base = collection_base(tx, &key)?;
        set_collection_base(tx, &key, &c.oracle_id, base + c.delta)?;
    }
    Ok(())
}

fn forget_deck_cards(tx: &Transaction, deck_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM sync_deck_cards WHERE deck_id = ?1")?
        .execute([deck_id])?;
    Ok(())
}

fn set_deck_card_base(
    tx: &Transaction,
    deck_id: &str,
    board: &str,
    card_id: &str,
    quantity: i64,
) -> rusqlite::Result<()> {
    if quantity > 0 {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_deck_cards (deck_id, board, card_id, quantity)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![deck_id, board, card_id, quantity])?;
    } else {
        tx.prepare_cached(
            "DELETE FROM sync_deck_cards WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3",
        )?
        .execute(params![deck_id, board, card_id])?;
    }
    Ok(())
}

#[derive(PartialEq, Eq, Hash)]
struct CollectionKey<'a> {
    card_id: &'a str,
    finish: &'a str,
    condition: &'a str,
    lang: &'a str,
}

impl<'a> CollectionKey<'a> {
    fn of_change(c: &'a CollectionChange) -> Self {
        CollectionKey {
            card_id: &c.card_id,
            finish: &c.finish,
            condition: &c.condition,
            lang: &c.lang,
        }
    }

    fn of_row(r: &'a CollectionRow) -> Self {
        CollectionKey {
            card_id: &r.card_id,
            finish: &r.finish,
            condition: &r.condition,
            lang: &r.lang,
        }
    }
}

fn collection_base(tx: &Transaction, key: &CollectionKey) -> rusqlite::Result<i64> {
    Ok(tx
        .prepare_cached(
            "SELECT quantity FROM sync_collection
             WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4",
        )?
        .query_row(
            params![key.card_id, key.finish, key.condition, key.lang],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn set_collection_base(
    tx: &Transaction,
    key: &CollectionKey,
    oracle_id: &str,
    quantity: i64,
) -> rusqlite::Result<()> {
    if quantity > 0 {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_collection
                 (card_id, finish, condition, lang, oracle_id, quantity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            key.card_id,
            key.finish,
            key.condition,
            key.lang,
            oracle_id,
            quantity
        ])?;
    } else {
        tx.prepare_cached(
            "DELETE FROM sync_collection
             WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4",
        )?
        .execute(params![key.card_id, key.finish, key.condition, key.lang])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Merging. Each returns whether the local tables changed.

/// `first_sync`: see [`first_sync`].
fn merge_deck(
    tx: &Transaction,
    row: &DeckRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    type Fields = DeckFields;
    let base: Option<Fields> = tx
        .prepare_cached("SELECT name, format, description FROM sync_decks WHERE id = ?1")?
        .query_row([&row.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_decks (id, name, format, description, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        row.id,
        row.name,
        row.format,
        row.description,
        row.deleted
    ])?;
    if row.deleted {
        forget_deck_cards(tx, &row.id)?;
    }

    let local: Option<(Fields, bool)> = tx
        .prepare_cached(
            "SELECT name, format, description, deleted_at IS NULL FROM decks WHERE id = ?1",
        )?
        .query_row([&row.id], |r| {
            Ok(((r.get(0)?, r.get(1)?, r.get(2)?), r.get(3)?))
        })
        .optional()?;
    let Some(((name, format, description), live)) = local else {
        if !row.deleted {
            tx.prepare_cached(
                "INSERT INTO decks (id, name, format, description, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?
            .execute(params![
                row.id,
                row.name,
                row.format,
                row.description,
                row.created_at,
                row.updated_at
            ])?;
        }
        return Ok(!row.deleted);
    };
    if !live {
        // Deleted here: the deletion is sent if the server doesn't know.
        return Ok(false);
    }
    if row.deleted {
        for table in [
            "UPDATE deck_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
             WHERE deck_id = ?1 AND deleted_at IS NULL",
            "UPDATE decks SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
             WHERE id = ?1",
        ] {
            tx.prepare_cached(table)?
                .execute(params![row.id, ids::now_ms()])?;
        }
        return Ok(true);
    }
    // Per field: the server's value, unless it was edited here meanwhile.
    // Compared as sent, i.e. clipped.
    let (base_name, base_format, base_description) = base.unwrap_or_else(|| {
        // Known locally but not in the base: only after the base was reset.
        // The server's values win over what was here when the round began;
        // an edit since then stays.
        let (name, format, description) = first_sync
            .and_then(|s| s.decks.get(&row.id))
            .unwrap_or(&(name.clone(), format.clone(), description.clone()))
            .clone();
        (
            clip(&name, MAX_DECK_NAME),
            format,
            clip(&description, MAX_DECK_DESCRIPTION),
        )
    });
    let pick = |local: &String, base: &String, remote: &String, max: usize| {
        let sent = clip(local, max);
        if sent == *base && sent != *remote {
            remote.clone()
        } else {
            local.clone()
        }
    };
    let new_name = pick(&name, &base_name, &row.name, MAX_DECK_NAME);
    let new_format = if format == base_format {
        row.format.clone()
    } else {
        format.clone()
    };
    let new_description = pick(
        &description,
        &base_description,
        &row.description,
        MAX_DECK_DESCRIPTION,
    );
    if new_name == name && new_format == format && new_description == description {
        return Ok(false);
    }
    tx.prepare_cached(
        "UPDATE decks SET name = ?2, format = ?3, description = ?4,
                updated_at = max(?5, updated_at)
         WHERE id = ?1",
    )?
    .execute(params![
        row.id,
        new_name,
        new_format,
        new_description,
        row.updated_at
    ])?;
    Ok(true)
}

/// `first_sync`: see [`first_sync`].
fn merge_deck_card(
    tx: &Transaction,
    row: &DeckCardRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    let base: Option<i64> = tx
        .prepare_cached(
            "SELECT quantity FROM sync_deck_cards
             WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3",
        )?
        .query_row(params![row.deck_id, row.board, row.card_id], |r| r.get(0))
        .optional()?;
    // Cards of a deck that's deleted (here or there) don't matter, and a deck
    // that never arrived can only mean it's deleted.
    let wanted: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM decks d JOIN sync_decks b ON b.id = d.id
                            WHERE d.id = ?1 AND d.deleted_at IS NULL AND NOT b.deleted)",
        )?
        .query_row([&row.deck_id], |r| r.get(0))?;
    if !wanted {
        return Ok(false);
    }
    set_deck_card_base(tx, &row.deck_id, &row.board, &row.card_id, row.quantity)?;

    let local: Option<(String, i64)> = tx
        .prepare_cached(
            "SELECT id, CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM deck_cards WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3",
        )?
        .query_row(params![row.deck_id, row.board, row.card_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let quantity = local.as_ref().map_or(0, |(_, q)| *q).min(MAX_QUANTITY);
    let base = match base {
        Some(base) => base,
        // Linked afresh: the base was reset, so the quantity that was here
        // when the round began isn't an edit to keep, and the server's wins,
        // as with deck fields in `merge_deck`. A slot added since then is an
        // edit. Otherwise no base means the server had none.
        None => first_sync
            .and_then(|s| {
                s.slots
                    .get(&[row.deck_id.clone(), row.board.clone(), row.card_id.clone()])
            })
            .map_or(0, |q| (*q).min(MAX_QUANTITY)),
    };
    if quantity != base || quantity == row.quantity {
        return Ok(false);
    }
    write_slot(
        tx,
        Slot::DeckCard(row),
        local.map(|(id, _)| id),
        row.quantity,
        row.updated_at,
    )?;
    tx.prepare_cached("UPDATE decks SET updated_at = max(?2, updated_at) WHERE id = ?1")?
        .execute(params![row.deck_id, row.updated_at])?;
    Ok(true)
}

fn merge_collection(tx: &Transaction, row: &CollectionRow) -> rusqlite::Result<bool> {
    let key = CollectionKey::of_row(row);
    let base = collection_base(tx, &key)?;
    set_collection_base(tx, &key, &row.oracle_id, row.quantity)?;

    let local: Option<(String, i64)> = tx
        .prepare_cached(
            "SELECT id, CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM collection_cards
             WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4",
        )?
        .query_row(
            params![key.card_id, key.finish, key.condition, key.lang],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let quantity = local.as_ref().map_or(0, |(_, q)| *q);
    let merged = (row.quantity + quantity - base).clamp(0, i64::from(u32::MAX));
    if merged == quantity {
        return Ok(false);
    }
    write_slot(
        tx,
        Slot::Collection(row),
        local.map(|(id, _)| id),
        merged,
        row.updated_at,
    )?;
    Ok(true)
}

enum Slot<'a> {
    DeckCard(&'a DeckCardRow),
    Collection(&'a CollectionRow),
}

/// Set a slot's local row (`id`, if it has one) to `quantity`, with the same
/// conventions as the `decks` and `collection` modules: 0 soft-deletes, and a
/// soft-deleted row is revived.
fn write_slot(
    tx: &Transaction,
    slot: Slot,
    id: Option<String>,
    quantity: i64,
    updated_at: i64,
) -> rusqlite::Result<()> {
    let table = match slot {
        Slot::DeckCard(_) => "deck_cards",
        Slot::Collection(_) => "collection_cards",
    };
    match (id, quantity) {
        (None, 0) => {}
        (Some(id), 0) => {
            tx.prepare_cached(&format!(
                "UPDATE {table} SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
                 WHERE id = ?1"
            ))?
            .execute(params![id, updated_at])?;
        }
        (Some(id), _) => {
            tx.prepare_cached(&format!(
                "UPDATE {table} SET quantity = ?2, deleted_at = NULL,
                        updated_at = max(?3, updated_at + 1)
                 WHERE id = ?1"
            ))?
            .execute(params![id, quantity, updated_at])?;
        }
        (None, _) => {
            match slot {
                Slot::DeckCard(r) => tx
                    .prepare_cached(
                        "INSERT INTO deck_cards (id, deck_id, board, card_id, oracle_id,
                                                 quantity, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                    )?
                    .execute(params![
                        ids::new_id(),
                        r.deck_id,
                        r.board,
                        r.card_id,
                        r.oracle_id,
                        quantity,
                        updated_at
                    ])?,
                Slot::Collection(r) => tx
                    .prepare_cached(
                        "INSERT INTO collection_cards (id, card_id, oracle_id, finish, condition,
                                                       lang, quantity, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    )?
                    .execute(params![
                        ids::new_id(),
                        r.card_id,
                        r.oracle_id,
                        r.finish,
                        r.condition,
                        r.lang,
                        quantity,
                        updated_at
                    ])?,
            };
        }
    }
    Ok(())
}
