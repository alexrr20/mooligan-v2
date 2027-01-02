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
//!    - deck slots and fields, and the categories of a card in a deck:
//!      `local = remote` where `local == base`; otherwise the local edit stays
//!      and is sent next. A deck's banner and its position are one field: a
//!      position is for its art;
//!    - groups and their cards: as decks and theirs. Then groups of owned
//!      cards lose the copies the merged collection doesn't have
//!      ([`groups::trim`]), which is a local edit, sent next.
//!
//! A round belongs to one sign-in ([`Identity`]): the answer came with its
//! token, so it's only merged while that sign-in is the database's.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use scrollrack_protocol::validate::clip;
use scrollrack_protocol::{
    Batch, Changes, CollectionChange, CollectionRow, DeckCardChange, DeckCardRow,
    DeckCategoriesChange, DeckCategoriesRow, DeckChange, DeckRow, GroupCardChange, GroupCardRow,
    GroupChange, GroupRow, MAX_BATCH_CHANGES, MAX_DECK_DESCRIPTION, MAX_DECK_NAME, MAX_GROUP_NAME,
    MAX_QUANTITY, SyncResponse,
};

use super::Error;
use super::account::Identity;
use crate::decks::categories;
use crate::{groups, ids};

/// Most text in one batch (deck names and descriptions, and as much again of
/// categories, in bytes), to stay well under the server's request size limit.
const MAX_BATCH_TEXT: usize = 2 * 1024 * 1024;

/// One exchange with the server, as started by [`begin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round {
    identity: Identity,
    pub cursor: i64,
    pub epoch: Option<String>,
    pub batch: Option<Batch>,
    /// On the first round after linking: the local decks and groups as they
    /// were when it began. See [`Snapshot`].
    first: Option<Snapshot>,
}

/// The local decks, groups and their cards when a first round began. The base
/// was reset by linking, so it can't tell edits from what was already here; the
/// server's values win over what was already here (see [`merge_deck`]), but
/// not over edits made while the round was out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Snapshot {
    decks: HashMap<String, DeckFields>,
    /// (deck, board, card, finish) → quantity; 0 if removed.
    slots: HashMap<[String; 4], i64>,
    /// (deck, Oracle card) → its categories, as they're stored. Absent if it
    /// had none.
    categories: HashMap<[String; 2], String>,
    /// Group id → name.
    groups: HashMap<String, String>,
    /// (group, card, finish, condition, lang) → quantity; 0 if removed.
    group_slots: HashMap<[String; 5], i64>,
}

/// Name, format, description, banner and its position, bracket, whether it's
/// public.
type DeckFields = (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    bool,
);

impl Snapshot {
    fn take(conn: &Connection) -> rusqlite::Result<Self> {
        let mut snapshot = Snapshot::default();
        let mut decks = conn.prepare(
            "SELECT id, name, format, description, banner_card_id, banner_position, bracket,
                    public
             FROM decks WHERE deleted_at IS NULL",
        )?;
        let mut rows = decks.query([])?;
        while let Some(r) = rows.next()? {
            let fields = (
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            );
            snapshot.decks.insert(r.get(0)?, fields);
        }
        let mut slots = conn.prepare(
            "SELECT deck_id, board, card_id, finish,
                    CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM deck_cards",
        )?;
        let mut rows = slots.query([])?;
        while let Some(r) = rows.next()? {
            snapshot
                .slots
                .insert([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?], r.get(4)?);
        }
        let mut categories =
            conn.prepare("SELECT deck_id, oracle_id, categories FROM deck_categories")?;
        let mut rows = categories.query([])?;
        while let Some(r) = rows.next()? {
            (snapshot.categories).insert([r.get(0)?, r.get(1)?], r.get(2)?);
        }
        let mut groups =
            conn.prepare("SELECT id, name FROM card_groups WHERE deleted_at IS NULL")?;
        let mut rows = groups.query([])?;
        while let Some(r) = rows.next()? {
            snapshot.groups.insert(r.get(0)?, r.get(1)?);
        }
        let mut slots = conn.prepare(
            "SELECT group_id, card_id, finish, condition, lang,
                    CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM group_cards",
        )?;
        let mut rows = slots.query([])?;
        while let Some(r) = rows.next()? {
            snapshot.group_slots.insert(
                [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?],
                r.get(5)?,
            );
        }
        Ok(snapshot)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Merged {
    pub decks_changed: bool,
    /// The collection or its groups.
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
/// [`ErrorCode::Resync`]: scrollrack_protocol::ErrorCode::Resync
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
    for row in latest(slots.clone(), |r| {
        [&r.deck_id, &r.board, &r.card_id, &r.finish]
    }) {
        merged.decks_changed |= merge_deck_card(tx, row, first_sync)?;
    }
    let categories = pages.iter().flat_map(|p| &p.deck_categories);
    for row in latest(categories, |r| [&r.deck_id, &r.oracle_id]) {
        merged.decks_changed |= merge_deck_categories(tx, row, first_sync)?;
    }
    let entries = pages.iter().flat_map(|p| &p.collection);
    for row in latest(entries.clone(), CollectionKey::of_row) {
        merged.collection_changed |= merge_collection(tx, row)?;
    }
    let groups = pages.iter().flat_map(|p| &p.groups);
    for row in latest(groups, |r| r.id.as_str()) {
        merged.collection_changed |= merge_group(tx, row, first_sync)?;
    }
    let group_cards = pages.iter().flat_map(|p| &p.group_cards);
    for row in latest(group_cards, |r| {
        [&r.group_id, &r.card_id, &r.finish, &r.condition, &r.lang]
    }) {
        merged.collection_changed |= merge_group_card(tx, row, first_sync)?;
    }
    if merged.collection_changed {
        groups::trim(tx, None)?;
    }
    merged.received = pages.iter().map(SyncResponse::rows).sum();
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
    let slots: HashSet<[&str; 4]> = (pages.iter().flat_map(|p| &p.deck_cards))
        .map(|r| [r.deck_id.as_str(), &r.board, &r.card_id, &r.finish])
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
    let mut stmt = tx.prepare("SELECT deck_id, board, card_id, finish FROM sync_deck_cards")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let key: [String; 4] = [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?];
        if !slots.contains(&key.each_ref().map(String::as_str)) {
            keys.push(key);
        }
    }
    for key in &keys {
        set_deck_card_base(tx, key.each_ref().map(String::as_str), 0)?;
    }

    let categorized: HashSet<[&str; 2]> = (pages.iter().flat_map(|p| &p.deck_categories))
        .map(|r| [r.deck_id.as_str(), &r.oracle_id])
        .collect();
    let known: Vec<[String; 2]> = tx
        .prepare("SELECT deck_id, oracle_id FROM sync_deck_categories")?
        .query_map([], |r| Ok([r.get(0)?, r.get(1)?]))?
        .collect::<Result<_, _>>()?;
    for key in &known {
        let key = key.each_ref().map(String::as_str);
        if !categorized.contains(&key) {
            set_deck_categories_base(tx, key, &[])?;
        }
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
    forget_unseen_groups(tx, pages)
}

/// [`forget_unseen`], for groups and their cards.
fn forget_unseen_groups(tx: &Transaction, pages: &[SyncResponse]) -> rusqlite::Result<()> {
    let groups: HashSet<&str> = (pages.iter().flat_map(|p| &p.groups))
        .map(|r| r.id.as_str())
        .collect();
    let slots: HashSet<[&str; 5]> = (pages.iter().flat_map(|p| &p.group_cards))
        .map(|r| {
            [
                r.group_id.as_str(),
                &r.card_id,
                &r.finish,
                &r.condition,
                &r.lang,
            ]
        })
        .collect();

    let known: Vec<String> = tx
        .prepare("SELECT id FROM sync_groups")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in known.iter().filter(|id| !groups.contains(id.as_str())) {
        tx.execute("DELETE FROM sync_groups WHERE id = ?1", [id])?;
    }

    let known: Vec<[String; 5]> = tx
        .prepare("SELECT group_id, card_id, finish, condition, lang FROM sync_group_cards")?
        .query_map([], |r| {
            Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])
        })?
        .collect::<Result<_, _>>()?;
    for key in &known {
        let key = key.each_ref().map(String::as_str);
        if !slots.contains(&key) {
            set_group_card_base(tx, key, 0)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local changes

/// Up to `limit` changes that turn the base into the local tables. Decks come
/// first so they reach the server no later than their cards, and likewise
/// groups. Those go after the collection, so that no device gets a group
/// before the cards in it.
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
        changes.deck_categories =
            changed_deck_categories(conn, &changes.decks, limit - changes.len())?;
    }
    if changes.len() < limit {
        changes.collection = changed_collection(conn, limit - changes.len())?;
    }
    if changes.len() < limit {
        changes.groups = changed_groups(conn, limit - changes.len())?;
    }
    if changes.len() < limit {
        changes.group_cards = changed_group_cards(conn, &changes.groups, limit - changes.len())?;
    }
    Ok(changes)
}

fn changed_decks(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<DeckChange>> {
    let mut stmt = conn.prepare_cached(
        "SELECT d.id, d.name, d.format, d.description, d.deleted_at IS NOT NULL, d.created_at,
                b.name, b.format, b.description, d.banner_card_id, b.banner_card_id,
                d.banner_position, b.banner_position, d.public, b.public, d.bracket, b.bracket
         FROM decks d LEFT JOIN sync_decks b ON b.id = d.id
         WHERE CASE WHEN b.id IS NULL THEN d.deleted_at IS NULL
                    ELSE NOT b.deleted AND (d.deleted_at IS NOT NULL OR d.name <> b.name
                         OR d.format IS NOT b.format OR d.description <> b.description
                         OR d.banner_card_id IS NOT b.banner_card_id
                         OR d.banner_position IS NOT b.banner_position
                         OR d.bracket IS NOT b.bracket
                         OR d.public <> b.public) END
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
        let banner: Option<String> = r.get(9)?;
        let position: Option<i64> = r.get(11)?;
        let public: bool = r.get(13)?;
        let bracket: Option<i64> = r.get(15)?;
        let change = match base_name {
            None => DeckChange {
                id: r.get(0)?,
                name: Some(name),
                format: Some(format),
                description: Some(description),
                banner_card_id: Some(banner),
                banner_position: Some(position),
                bracket: Some(bracket),
                public: Some(public),
                deleted: false,
                created_at: r.get(5)?,
            },
            Some(base_name) => {
                let base_format: Option<String> = r.get(7)?;
                let base_description: String = r.get(8)?;
                let base_banner: Option<String> = r.get(10)?;
                let base_position: Option<i64> = r.get(12)?;
                let base_public: bool = r.get(14)?;
                let base_bracket: Option<i64> = r.get(16)?;
                // Together, or the server could put this position on art
                // picked elsewhere, or the other way round.
                let moved = !deleted && (&banner, position) != (&base_banner, base_position);
                DeckChange {
                    id: r.get(0)?,
                    name: (!deleted && name != base_name).then_some(name),
                    format: (!deleted && format != base_format).then_some(format),
                    description: (!deleted && description != base_description)
                        .then_some(description),
                    banner_card_id: moved.then_some(banner),
                    banner_position: moved.then_some(position),
                    bracket: (!deleted && bracket != base_bracket).then_some(bracket),
                    public: (!deleted && public != base_public).then_some(public),
                    deleted,
                    created_at: r.get(5)?,
                }
            }
        };
        // Nothing left once the text is clipped.
        let empty = !change.deleted
            && change.name.is_none()
            && change.format.is_none()
            && change.description.is_none()
            && change.banner_card_id.is_none()
            && change.banner_position.is_none()
            && change.bracket.is_none()
            && change.public.is_none();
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
        "SELECT dc.deck_id, dc.board, dc.card_id, dc.finish, dc.oracle_id,
                CASE WHEN dc.deleted_at IS NULL THEN min(dc.quantity, ?1) ELSE 0 END AS q,
                bd.id IS NOT NULL
         FROM deck_cards dc
         JOIN decks d ON d.id = dc.deck_id AND d.deleted_at IS NULL
         LEFT JOIN sync_decks bd ON bd.id = dc.deck_id
         LEFT JOIN sync_deck_cards b
           ON b.deck_id = dc.deck_id AND b.board = dc.board AND b.card_id = dc.card_id
              AND b.finish = dc.finish
         WHERE bd.deleted IS NOT 1 AND q <> coalesce(b.quantity, 0)
         ORDER BY dc.deck_id, dc.board, dc.card_id, dc.finish",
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
            finish: r.get(3)?,
            oracle_id: r.get(4)?,
            quantity: r.get(5)?,
        };
        let known: bool = r.get(6)?;
        if (known || sending.contains(change.deck_id.as_str())) && change.is_valid() {
            out.push(change);
        }
    }
    Ok(out)
}

/// The cards whose categories changed, in decks as for [`changed_deck_cards`].
fn changed_deck_categories(
    conn: &Connection,
    sending: &[DeckChange],
    limit: usize,
) -> rusqlite::Result<Vec<DeckCategoriesChange>> {
    let sending: HashSet<&str> = sending.iter().map(|d| d.id.as_str()).collect();
    // A full join because a card that has none left has no local row.
    let mut stmt = conn.prepare_cached(
        "SELECT coalesce(c.deck_id, b.deck_id) AS deck, coalesce(c.oracle_id, b.oracle_id) AS card,
                coalesce(c.categories, '[]'), bd.id IS NOT NULL
         FROM deck_categories c
         FULL JOIN sync_deck_categories b
           ON b.deck_id = c.deck_id AND b.oracle_id = c.oracle_id
         JOIN decks d ON d.id = deck AND d.deleted_at IS NULL
         LEFT JOIN sync_decks bd ON bd.id = deck
         WHERE bd.deleted IS NOT 1 AND c.categories IS NOT b.categories
         ORDER BY deck, card",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    let mut text = 0;
    while let Some(r) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let names: String = r.get(2)?;
        let change = DeckCategoriesChange {
            deck_id: r.get(0)?,
            oracle_id: r.get(1)?,
            categories: categories::parse(&names),
        };
        let known: bool = r.get(3)?;
        if !(known || sending.contains(change.deck_id.as_str())) || !change.is_valid() {
            continue;
        }
        text += names.len();
        if text > MAX_BATCH_TEXT && !out.is_empty() {
            break;
        }
        out.push(change);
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

fn changed_groups(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<GroupChange>> {
    let mut stmt = conn.prepare_cached(
        "SELECT g.id, g.name, g.kind, g.deleted_at IS NOT NULL, g.created_at, b.name
         FROM card_groups g LEFT JOIN sync_groups b ON b.id = g.id
         WHERE CASE WHEN b.id IS NULL THEN g.deleted_at IS NULL
                    ELSE NOT b.deleted AND (g.deleted_at IS NOT NULL OR g.name <> b.name) END
         ORDER BY g.id",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let name = clip(&r.get::<_, String>(1)?, MAX_GROUP_NAME);
        let deleted: bool = r.get(3)?;
        let base_name: Option<String> = r.get(5)?;
        let change = GroupChange {
            id: r.get(0)?,
            kind: r.get(2)?,
            deleted,
            created_at: r.get(4)?,
            name: (!deleted && base_name.as_ref() != Some(&name)).then_some(name),
        };
        // Neither: nothing left once the name is clipped.
        if (change.deleted || change.name.is_some()) && change.is_valid() {
            out.push(change);
        }
    }
    Ok(out)
}

/// As [`changed_deck_cards`]: only for groups the server knows or gets in the
/// same batch (`sending`).
fn changed_group_cards(
    conn: &Connection,
    sending: &[GroupChange],
    limit: usize,
) -> rusqlite::Result<Vec<GroupCardChange>> {
    let sending: HashSet<&str> = sending.iter().map(|g| g.id.as_str()).collect();
    let mut stmt = conn.prepare_cached(
        "SELECT gc.group_id, gc.card_id, gc.finish, gc.condition, gc.lang, gc.oracle_id,
                CASE WHEN gc.deleted_at IS NULL THEN min(gc.quantity, ?1) ELSE 0 END AS q,
                bg.id IS NOT NULL
         FROM group_cards gc
         JOIN card_groups g ON g.id = gc.group_id AND g.deleted_at IS NULL
         LEFT JOIN sync_groups bg ON bg.id = gc.group_id
         LEFT JOIN sync_group_cards b
           ON b.group_id = gc.group_id AND b.card_id = gc.card_id AND b.finish = gc.finish
              AND b.condition = gc.condition AND b.lang = gc.lang
         WHERE bg.deleted IS NOT 1 AND q <> coalesce(b.quantity, 0)
         ORDER BY gc.group_id, gc.card_id, gc.finish, gc.condition, gc.lang",
    )?;
    let mut rows = stmt.query([MAX_QUANTITY])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        if out.len() >= limit {
            break;
        }
        let change = GroupCardChange {
            group_id: r.get(0)?,
            card_id: r.get(1)?,
            finish: r.get(2)?,
            condition: r.get(3)?,
            lang: r.get(4)?,
            oracle_id: r.get(5)?,
            quantity: r.get(6)?,
        };
        let known: bool = r.get(7)?;
        if (known || sending.contains(change.group_id.as_str())) && change.is_valid() {
            out.push(change);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// The base

/// Record that the server has `changes`.
fn advance_base(tx: &Transaction, changes: &Changes) -> rusqlite::Result<()> {
    for d in &changes.decks {
        // A new deck's change has every field.
        tx.prepare_cached(
            "INSERT INTO sync_decks
                 (id, name, format, description, deleted, banner_card_id, banner_position,
                  public, bracket)
             VALUES (?1, coalesce(?2, ''), ?4, coalesce(?5, ''), ?6, ?8, ?10,
                     coalesce(?11, 0), ?13)
             ON CONFLICT (id) DO UPDATE SET
                 name = coalesce(?2, name),
                 format = CASE WHEN ?3 THEN ?4 ELSE format END,
                 description = coalesce(?5, description),
                 deleted = deleted OR ?6,
                 banner_card_id = CASE WHEN ?7 THEN ?8 ELSE banner_card_id END,
                 banner_position = CASE WHEN ?9 THEN ?10 ELSE banner_position END,
                 public = coalesce(?11, public),
                 bracket = CASE WHEN ?12 THEN ?13 ELSE bracket END",
        )?
        .execute(params![
            d.id,
            d.name,
            d.format.is_some(),
            d.format.as_ref().and_then(|f| f.as_deref()),
            d.description,
            d.deleted,
            d.banner_card_id.is_some(),
            d.banner_card_id.as_ref().and_then(|b| b.as_deref()),
            d.banner_position.is_some(),
            d.banner_position.flatten(),
            d.public,
            d.bracket.is_some(),
            d.bracket.flatten()
        ])?;
        if d.deleted {
            forget_deck_cards(tx, &d.id)?;
        }
    }
    for c in &changes.deck_cards {
        let key = [&c.deck_id, &c.board, &c.card_id, &c.finish];
        set_deck_card_base(tx, key.map(String::as_str), c.quantity)?;
    }
    for c in &changes.deck_categories {
        set_deck_categories_base(tx, [&c.deck_id, &c.oracle_id], &c.categories)?;
    }
    for c in &changes.collection {
        let key = CollectionKey::of_change(c);
        let base = collection_base(tx, &key)?;
        set_collection_base(tx, &key, &c.oracle_id, base + c.delta)?;
    }
    for g in &changes.groups {
        // A new group's change has its name.
        tx.prepare_cached(
            "INSERT INTO sync_groups (id, name, kind, deleted)
             VALUES (?1, coalesce(?2, ''), ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET
                 name = coalesce(?2, name), deleted = deleted OR ?4",
        )?
        .execute(params![g.id, g.name, g.kind, g.deleted])?;
        if g.deleted {
            forget_group_cards(tx, &g.id)?;
        }
    }
    for c in &changes.group_cards {
        let key = [&c.group_id, &c.card_id, &c.finish, &c.condition, &c.lang];
        set_group_card_base(tx, key.map(String::as_str), c.quantity)?;
    }
    Ok(())
}

fn forget_group_cards(tx: &Transaction, group_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM sync_group_cards WHERE group_id = ?1")?
        .execute([group_id])?;
    Ok(())
}

/// `key`: group, card, finish, condition, language.
fn set_group_card_base(tx: &Transaction, key: [&str; 5], quantity: i64) -> rusqlite::Result<()> {
    let [group_id, card_id, finish, condition, lang] = key;
    if quantity > 0 {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_group_cards
                 (group_id, card_id, finish, condition, lang, quantity)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            group_id, card_id, finish, condition, lang, quantity
        ])?;
    } else {
        tx.prepare_cached(
            "DELETE FROM sync_group_cards
             WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
               AND lang = ?5",
        )?
        .execute(params![group_id, card_id, finish, condition, lang])?;
    }
    Ok(())
}

/// Their categories as well.
fn forget_deck_cards(tx: &Transaction, deck_id: &str) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM sync_deck_cards WHERE deck_id = ?1")?
        .execute([deck_id])?;
    tx.prepare_cached("DELETE FROM sync_deck_categories WHERE deck_id = ?1")?
        .execute([deck_id])?;
    Ok(())
}

/// `key`: deck, Oracle card.
fn set_deck_categories_base(
    tx: &Transaction,
    key: [&str; 2],
    names: &[String],
) -> rusqlite::Result<()> {
    let [deck_id, oracle_id] = key;
    if names.is_empty() {
        tx.prepare_cached(
            "DELETE FROM sync_deck_categories WHERE deck_id = ?1 AND oracle_id = ?2",
        )?
        .execute(key)?;
    } else {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_deck_categories (deck_id, oracle_id, categories)
             VALUES (?1, ?2, ?3)",
        )?
        .execute(params![deck_id, oracle_id, categories::to_json(names)])?;
    }
    Ok(())
}

/// `key`: deck, board, card, finish.
fn set_deck_card_base(tx: &Transaction, key: [&str; 4], quantity: i64) -> rusqlite::Result<()> {
    let [deck_id, board, card_id, finish] = key;
    if quantity > 0 {
        tx.prepare_cached(
            "INSERT OR REPLACE INTO sync_deck_cards (deck_id, board, card_id, finish, quantity)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?
        .execute(params![deck_id, board, card_id, finish, quantity])?;
    } else {
        tx.prepare_cached(
            "DELETE FROM sync_deck_cards
             WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3 AND finish = ?4",
        )?
        .execute(key)?;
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
    let fields = |r: &Row| -> rusqlite::Result<DeckFields> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
        ))
    };
    let base: Option<DeckFields> = tx
        .prepare_cached(
            "SELECT name, format, description, banner_card_id, banner_position, bracket, public
             FROM sync_decks WHERE id = ?1",
        )?
        .query_row([&row.id], fields)
        .optional()?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_decks
             (id, name, format, description, deleted, banner_card_id, banner_position, bracket,
              public)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        row.id,
        row.name,
        row.format,
        row.description,
        row.deleted,
        row.banner_card_id,
        row.banner_position,
        row.bracket,
        row.public
    ])?;
    if row.deleted {
        forget_deck_cards(tx, &row.id)?;
    }

    let local: Option<(DeckFields, bool)> = tx
        .prepare_cached(
            "SELECT name, format, description, banner_card_id, banner_position, bracket, public,
                    deleted_at IS NULL
             FROM decks WHERE id = ?1",
        )?
        .query_row([&row.id], |r| Ok((fields(r)?, r.get(7)?)))
        .optional()?;
    let Some(((name, format, description, banner, position, bracket, public), live)) = local else {
        if !row.deleted {
            tx.prepare_cached(
                "INSERT INTO decks
                     (id, name, format, description, banner_card_id, banner_position, bracket,
                      public, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?
            .execute(params![
                row.id,
                row.name,
                row.format,
                row.description,
                row.banner_card_id,
                row.banner_position,
                row.bracket,
                row.public,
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
        tx.prepare_cached("DELETE FROM deck_categories WHERE deck_id = ?1")?
            .execute([&row.id])?;
        return Ok(true);
    }
    // Per field: the server's value, unless it was edited here meanwhile.
    // Compared as sent, i.e. clipped.
    let (
        base_name,
        base_format,
        base_description,
        base_banner,
        base_position,
        base_bracket,
        base_public,
    ) = base.unwrap_or_else(|| {
        // Known locally but not in the base: only after the base was reset.
        // The server's values win over what was here when the round began;
        // an edit since then stays.
        let (name, format, description, banner, position, bracket, public) = first_sync
            .and_then(|s| s.decks.get(&row.id).cloned())
            .unwrap_or_else(|| {
                (
                    name.clone(),
                    format.clone(),
                    description.clone(),
                    banner.clone(),
                    position,
                    bracket,
                    public,
                )
            });
        (
            clip(&name, MAX_DECK_NAME),
            format,
            clip(&description, MAX_DECK_DESCRIPTION),
            banner,
            position,
            bracket,
            public,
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
    // A position is for its art, so they go together.
    let (new_banner, new_position) = if (&banner, position) == (&base_banner, base_position) {
        (row.banner_card_id.clone(), row.banner_position)
    } else {
        (banner.clone(), position)
    };
    let new_bracket = if bracket == base_bracket {
        row.bracket
    } else {
        bracket
    };
    let new_public = if public == base_public {
        row.public
    } else {
        public
    };
    let new_description = pick(
        &description,
        &base_description,
        &row.description,
        MAX_DECK_DESCRIPTION,
    );
    if new_name == name
        && new_format == format
        && new_description == description
        && new_banner == banner
        && new_position == position
        && new_bracket == bracket
        && new_public == public
    {
        return Ok(false);
    }
    tx.prepare_cached(
        "UPDATE decks SET name = ?2, format = ?3, description = ?4, banner_card_id = ?5,
                banner_position = ?6, bracket = ?7, public = ?8, updated_at = max(?9, updated_at)
         WHERE id = ?1",
    )?
    .execute(params![
        row.id,
        new_name,
        new_format,
        new_description,
        new_banner,
        new_position,
        new_bracket,
        new_public,
        row.updated_at
    ])?;
    Ok(true)
}

/// Whether what's in a deck matters. Not if it's deleted (here or there), and a
/// deck that never arrived can only mean that it is.
fn is_deck_wanted(tx: &Transaction, deck_id: &str) -> rusqlite::Result<bool> {
    tx.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM decks d JOIN sync_decks b ON b.id = d.id
                        WHERE d.id = ?1 AND d.deleted_at IS NULL AND NOT b.deleted)",
    )?
    .query_row([deck_id], |r| r.get(0))
}

/// `first_sync`: see [`first_sync`].
fn merge_deck_categories(
    tx: &Transaction,
    row: &DeckCategoriesRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    if !is_deck_wanted(tx, &row.deck_id)? {
        return Ok(false);
    }
    let key = [row.deck_id.as_str(), &row.oracle_id];
    let stored = |table: &str| -> rusqlite::Result<Option<String>> {
        let sql = format!("SELECT categories FROM {table} WHERE deck_id = ?1 AND oracle_id = ?2");
        (tx.prepare_cached(&sql)?.query_row(key, |r| r.get(0))).optional()
    };
    // No row means that it has none. As in `merge_deck_card`, what was here
    // when a first round began isn't an edit.
    let base = match stored("sync_deck_categories")? {
        Some(base) => Some(base),
        None => first_sync.and_then(|s| s.categories.get(&key.map(str::to_string)).cloned()),
    };
    set_deck_categories_base(tx, key, &row.categories)?;
    if stored("deck_categories")? != base {
        return Ok(false);
    }
    categories::write(tx, &row.deck_id, &row.oracle_id, &row.categories)
}

/// `first_sync`: see [`first_sync`].
fn merge_deck_card(
    tx: &Transaction,
    row: &DeckCardRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    let key = [row.deck_id.as_str(), &row.board, &row.card_id, &row.finish];
    let base: Option<i64> = tx
        .prepare_cached(
            "SELECT quantity FROM sync_deck_cards
             WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3 AND finish = ?4",
        )?
        .query_row(key, |r| r.get(0))
        .optional()?;
    if !is_deck_wanted(tx, &row.deck_id)? {
        return Ok(false);
    }
    set_deck_card_base(tx, key, row.quantity)?;

    let local: Option<(String, i64)> = tx
        .prepare_cached(
            "SELECT id, CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM deck_cards
             WHERE deck_id = ?1 AND board = ?2 AND card_id = ?3 AND finish = ?4",
        )?
        .query_row(key, |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let quantity = local.as_ref().map_or(0, |(_, q)| *q).min(MAX_QUANTITY);
    let base = match base {
        Some(base) => base,
        // Linked afresh: the base was reset, so the quantity that was here
        // when the round began isn't an edit to keep, and the server's wins,
        // as with deck fields in `merge_deck`. A slot added since then is an
        // edit. Otherwise no base means the server had none.
        None => first_sync
            .and_then(|s| s.slots.get(&key.map(str::to_string)))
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

/// As [`merge_deck`], with the name as the only field. `first_sync`: see
/// [`first_sync`].
fn merge_group(
    tx: &Transaction,
    row: &GroupRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    let base: Option<String> = tx
        .prepare_cached("SELECT name FROM sync_groups WHERE id = ?1")?
        .query_row([&row.id], |r| r.get(0))
        .optional()?;
    tx.prepare_cached(
        "INSERT OR REPLACE INTO sync_groups (id, name, kind, deleted) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![row.id, row.name, row.kind, row.deleted])?;
    if row.deleted {
        forget_group_cards(tx, &row.id)?;
    }

    let local: Option<(String, bool)> = tx
        .prepare_cached("SELECT name, deleted_at IS NULL FROM card_groups WHERE id = ?1")?
        .query_row([&row.id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((name, live)) = local else {
        if !row.deleted {
            tx.prepare_cached(
                "INSERT INTO card_groups (id, name, kind, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                row.id,
                row.name,
                row.kind,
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
            "UPDATE group_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
             WHERE group_id = ?1 AND deleted_at IS NULL",
            "UPDATE card_groups SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
             WHERE id = ?1",
        ] {
            tx.prepare_cached(table)?
                .execute(params![row.id, ids::now_ms()])?;
        }
        return Ok(true);
    }
    let name = clip(&name, MAX_GROUP_NAME);
    let base = base.unwrap_or_else(|| {
        let first = first_sync.and_then(|s| s.groups.get(&row.id));
        clip(first.unwrap_or(&name), MAX_GROUP_NAME)
    });
    if name != base || name == row.name {
        return Ok(false);
    }
    tx.prepare_cached(
        "UPDATE card_groups SET name = ?2, updated_at = max(?3, updated_at) WHERE id = ?1",
    )?
    .execute(params![row.id, row.name, row.updated_at])?;
    Ok(true)
}

/// As [`merge_deck_card`]. `first_sync`: see [`first_sync`].
fn merge_group_card(
    tx: &Transaction,
    row: &GroupCardRow,
    first_sync: Option<&Snapshot>,
) -> rusqlite::Result<bool> {
    let key = [
        row.group_id.as_str(),
        &row.card_id,
        &row.finish,
        &row.condition,
        &row.lang,
    ];
    let base: Option<i64> = tx
        .prepare_cached(
            "SELECT quantity FROM sync_group_cards
             WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
               AND lang = ?5",
        )?
        .query_row(key, |r| r.get(0))
        .optional()?;
    let wanted: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM card_groups g JOIN sync_groups b ON b.id = g.id
                            WHERE g.id = ?1 AND g.deleted_at IS NULL AND NOT b.deleted)",
        )?
        .query_row([&row.group_id], |r| r.get(0))?;
    if !wanted {
        return Ok(false);
    }
    set_group_card_base(tx, key, row.quantity)?;

    let local: Option<(String, i64)> = tx
        .prepare_cached(
            "SELECT id, CASE WHEN deleted_at IS NULL THEN quantity ELSE 0 END
             FROM group_cards
             WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
               AND lang = ?5",
        )?
        .query_row(key, |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let quantity = local.as_ref().map_or(0, |(_, q)| *q).min(MAX_QUANTITY);
    let base = base.unwrap_or_else(|| {
        first_sync
            .and_then(|s| s.group_slots.get(&key.map(str::to_string)))
            .map_or(0, |q| (*q).min(MAX_QUANTITY))
    });
    if quantity != base || quantity == row.quantity {
        return Ok(false);
    }
    write_slot(
        tx,
        Slot::GroupCard(row),
        local.map(|(id, _)| id),
        row.quantity,
        row.updated_at,
    )?;
    Ok(true)
}

enum Slot<'a> {
    DeckCard(&'a DeckCardRow),
    Collection(&'a CollectionRow),
    GroupCard(&'a GroupCardRow),
}

/// Set a slot's local row (`id`, if it has one) to `quantity`, with the same
/// conventions as the `decks`, `collection` and `groups` modules: 0 soft-deletes, and a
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
        Slot::GroupCard(_) => "group_cards",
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
                        "INSERT INTO deck_cards (id, deck_id, board, card_id, finish, oracle_id,
                                                 quantity, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                    )?
                    .execute(params![
                        ids::new_id(),
                        r.deck_id,
                        r.board,
                        r.card_id,
                        r.finish,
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
                Slot::GroupCard(r) => tx
                    .prepare_cached(
                        "INSERT INTO group_cards (id, group_id, card_id, oracle_id, finish,
                                                  condition, lang, quantity, created_at,
                                                  updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    )?
                    .execute(params![
                        ids::new_id(),
                        r.group_id,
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
