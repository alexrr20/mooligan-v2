//! Groups of cards next to the collection: binders, cards for sale,
//! wishlists.
//!
//! A group is a named list of card piles, each identified like a collection
//! entry ([`Slot`]) and with its own quantity. A card can be in any number of
//! groups. There are two kinds ([`Kind`]):
//!
//! - **Owned:** a part of the collection, such as a binder. It never has more
//!   copies of an entry than the collection does: adding stops there, and
//!   copies that leave the collection leave the group ([`trim`]).
//! - **Wanted:** cards to get, such as a wishlist. The collection doesn't
//!   matter to it, nor it to the collection.
//!
//! Stored in the user database ([`crate::db::open_user`]) and synced like
//! decks. Friends see the groups of a collection that's shared with them.
//!
//! Writes run in a transaction of their own (`unchecked_transaction`), so
//! they must not be called while the connection is already inside one.

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, params};
use scrollrack_protocol::MAX_GROUP_NAME;
use scrollrack_protocol::validate::clip;

use crate::collection::{
    self, CollectionEntry, CollectionPage, ListOptions, Slot, SlotKey, Source, Stats, check_finish,
    known_keys, listed_slots, live_quantity, resolve_slot, set_slot, slot_columns,
};
use crate::decklist::{self, Exported, ImportReport, Resolved, ResolvedEntry, ShortLine, Style};
use crate::ids;
use crate::model::Finish;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    /// No live (non-deleted) group with this id.
    #[error("group not found: {0}")]
    NotFound(String),
    #[error("a group needs a name")]
    NoName,
    /// Adding to a group of owned cards more copies than there are.
    #[error("{}", not_enough(*.owned))]
    NotOwned {
        /// Copies in the collection, all of them in the group already.
        owned: u32,
    },
    #[error(transparent)]
    Collection(#[from] collection::Error),
}

fn not_enough(owned: u32) -> String {
    match owned {
        0 => "this card isn't in your collection".into(),
        1 => "you only have 1 copy, and it's in the group already".into(),
        n => format!("you only have {n} copies, and they're in the group already"),
    }
}

/// What a group's cards are. **Never rename the stored keys**.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Cards in the collection.
    #[default]
    Owned,
    /// Cards to get.
    Wanted,
}

impl Kind {
    /// In display order.
    pub const ALL: [Kind; 2] = [Kind::Owned, Kind::Wanted];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Owned => "owned",
            Kind::Wanted => "wanted",
        }
    }

    pub fn from_key(key: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// Unix ms.
    pub created_at: i64,
    pub updated_at: i64,
}

/// A group in a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupSummary {
    pub group: Group,
    /// Copies in it.
    pub copies: u32,
}

/// Create an empty group. The name is trimmed, and cut to
/// [`MAX_GROUP_NAME`] characters.
pub fn create(conn: &Connection, name: &str, kind: Kind) -> Result<Group, Error> {
    let now = ids::now_ms();
    let group = Group {
        id: ids::new_id(),
        name: clean_name(name)?,
        kind,
        created_at: now,
        updated_at: now,
    };
    conn.execute(
        "INSERT INTO card_groups (id, name, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?4)",
        params![group.id, group.name, kind.as_str(), now],
    )?;
    Ok(group)
}

/// [`create`] a group with `copies` of a pile in it, as [`add`] adds them. All
/// or nothing.
pub fn create_with(
    conn: &Connection,
    name: &str,
    kind: Kind,
    slot: &Slot,
    copies: i32,
) -> Result<Group, Error> {
    let tx = conn.unchecked_transaction()?;
    let group = create(&tx, name, kind)?;
    add_in(&tx, &group.id, slot, copies)?;
    tx.commit()?;
    Ok(group)
}

/// [`create`] a group with what [`add_matching`] adds. All or nothing.
pub fn create_with_matching(
    conn: &Connection,
    name: &str,
    kind: Kind,
    from: Option<&str>,
    query: &str,
) -> Result<(Group, Added), Error> {
    let tx = conn.unchecked_transaction()?;
    let group = create(&tx, name, kind)?;
    let added = add_matching_in(&tx, &group.id, from, query)?;
    tx.commit()?;
    Ok((group, added))
}

pub fn rename(conn: &Connection, id: &str, name: &str) -> Result<(), Error> {
    let changed = conn.execute(
        "UPDATE card_groups SET name = ?2, updated_at = max(?3, updated_at + 1)
         WHERE id = ?1 AND deleted_at IS NULL",
        params![id, clean_name(name)?, ids::now_ms()],
    )?;
    if changed == 0 {
        return Err(Error::NotFound(id.to_string()));
    }
    Ok(())
}

/// Soft-delete a group and what's in it. The collection stays as it is.
pub fn delete(conn: &Connection, id: &str) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    live_group(&tx, id)?;
    let now = ids::now_ms();
    tx.execute(
        "UPDATE group_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE group_id = ?1 AND deleted_at IS NULL",
        params![id, now],
    )?;
    tx.execute(
        "UPDATE card_groups SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE id = ?1",
        params![id, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// Every group, those of owned cards first, then by name. Groups of a kind
/// this version doesn't know (synced from a newer one) are left out.
pub fn list(conn: &Connection) -> Result<Vec<GroupSummary>, Error> {
    let mut groups: Vec<GroupSummary> = conn
        .prepare_cached(&format!(
            "SELECT {GROUP_COLUMNS},
                    (SELECT coalesce(sum(cc.quantity), 0) FROM group_cards cc
                     WHERE cc.group_id = g.id AND cc.deleted_at IS NULL AND {})
             FROM card_groups g WHERE g.deleted_at IS NULL",
            known_keys()
        ))?
        .query_map([], summary_row)?
        .filter_map(Result::transpose)
        .collect::<Result<_, _>>()?;
    sort(&mut groups);
    Ok(groups)
}

/// In display order: by kind, then by name.
pub(crate) fn sort(groups: &mut [GroupSummary]) {
    groups.sort_by_cached_key(|g| {
        let g = &g.group;
        let rank = Kind::ALL.iter().position(|k| *k == g.kind);
        (rank, g.name.to_lowercase(), g.id.clone())
    });
}

/// The group with this id, or `None` if there's no such live group.
pub fn group(conn: &Connection, id: &str) -> Result<Option<Group>, Error> {
    let group = conn
        .prepare_cached(&format!(
            "SELECT {GROUP_COLUMNS} FROM card_groups g
             WHERE g.id = ?1 AND g.deleted_at IS NULL"
        ))?
        .query_row([id], group_row)
        .optional()?;
    Ok(group.flatten())
}

/// Add `delta` copies of a pile to a group (negative removes, never below 0).
/// Returns the new quantity.
///
/// A group of owned cards takes at most the copies in the collection; an
/// error if it has them all already.
pub fn add(conn: &Connection, group_id: &str, slot: &Slot, delta: i32) -> Result<u32, Error> {
    let tx = conn.unchecked_transaction()?;
    let copies = add_in(&tx, group_id, slot, delta)?;
    tx.commit()?;
    Ok(copies)
}

/// [`add`], in the caller's transaction.
fn add_in(conn: &Connection, group_id: &str, slot: &Slot, delta: i32) -> Result<u32, Error> {
    let group = live_group(conn, group_id)?;
    let key = resolve(conn, group_id, slot)?;
    let current = quantity(conn, group_id, &key)?;
    let mut wanted =
        u32::try_from((i64::from(current) + i64::from(delta)).max(0)).unwrap_or(u32::MAX);
    if wanted > current {
        match group.kind {
            Kind::Owned => {
                let owned = live_quantity(conn, &key)?;
                wanted = wanted.min(owned);
                if wanted <= current {
                    return Err(Error::NotOwned { owned });
                }
            }
            Kind::Wanted => check_finish(conn, &key)?,
        }
    }
    if wanted != current {
        set(conn, group_id, &key, wanted)?;
    }
    Ok(wanted)
}

/// Where the cards of a list imported into a group of owned cards come from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ImportFrom {
    /// The collection. Copies it doesn't have, or that are in the group
    /// already, are reported and left out.
    #[default]
    Collection,
    /// They're new: they go in the collection too.
    New,
}

/// Import a card list ([`crate::decklist`] syntax; boards are ignored) into a
/// group, on top of what's there. All or nothing.
///
/// New and wanted copies are those [`collection::import_text`] would add:
/// near mint, in the printing's language, of the line's finish. Copies from
/// the collection are of the printing, set, finish, condition and language the
/// line names, and of any where it doesn't: nonfoil ones first, then the newest printing, then
/// the best condition.
///
/// `from` doesn't matter to a group of wanted cards.
pub fn import_text(
    conn: &Connection,
    group_id: &str,
    text: &str,
    from: ImportFrom,
) -> Result<ImportReport, Error> {
    let list = decklist::parse(text);
    let resolved = decklist::resolve(conn, &list)?;

    let tx = conn.unchecked_transaction()?;
    let group = live_group(&tx, group_id)?;
    let taken = if group.kind == Kind::Owned && from == ImportFrom::Collection {
        Some(take_listed(&tx, group_id, &resolved)?)
    } else {
        for (key, copies) in listed_slots(&tx, &resolved)? {
            if group.kind == Kind::Owned {
                let owned = live_quantity(&tx, &key)?;
                set_slot(&tx, &key, owned.saturating_add(copies))?;
            }
            let there = quantity(&tx, group_id, &key)?;
            set(&tx, group_id, &key, there.saturating_add(copies))?;
        }
        None
    };
    tx.commit()?;

    let mut report = crate::decks::import_report(list, resolved);
    if let Some((copies, short)) = taken {
        report.cards_added = copies;
        // Nothing of these came in, with any printing.
        report
            .inexact
            .retain(|e| !(short.iter()).any(|s| s.added == 0 && s.line.entry.line == e.entry.line));
        report.short = short;
    }
    Ok(report)
}

/// Copies of a collection entry that a list can still take.
struct Pile {
    key: SlotKey,
    finish: Finish,
    set_code: Option<String>,
    owned: u32,
    there: u32,
    left: u32,
    taken: u32,
}

/// Put the listed cards the collection has in a group. Returns the copies put
/// there, and the lines it didn't have enough for.
fn take_listed(
    conn: &Connection,
    group_id: &str,
    list: &Resolved,
) -> Result<(u32, Vec<ShortLine>), Error> {
    // Of each Oracle card.
    let mut piles: HashMap<&str, Vec<Pile>> = HashMap::new();
    // The lines that say more pick first, so that the others don't take the
    // copies only those can use.
    let mut lines: Vec<&ResolvedEntry> = list.entries.iter().collect();
    lines.sort_by_key(|e| {
        let named = e.printing_matched && e.entry.names_printing();
        let pile = [
            e.entry.finish.is_some(),
            e.entry.condition.is_some(),
            e.entry.lang.is_some(),
        ];
        let said = pile.into_iter().filter(|says| *says).count();
        std::cmp::Reverse((named && one_printing(e), named, said))
    });
    let mut short = Vec::new();
    for line in lines {
        if !piles.contains_key(line.oracle_id.as_str()) {
            piles.insert(&line.oracle_id, piles_of(conn, group_id, &line.oracle_id)?);
        }
        let piles = piles.entry(&line.oracle_id).or_default();
        let set_code = line_set(conn, line)?;
        let mut wanted = line.entry.quantity;
        let mut owned = 0u32;
        for pile in piles {
            let printing = match &set_code {
                None => true,
                Some(_) if one_printing(line) => pile.key.card_id == line.card_id,
                Some(set) => pile.set_code.as_ref() == Some(set),
            };
            let entry = &line.entry;
            if printing
                && entry.finish.is_none_or(|f| f == pile.finish)
                && (entry.condition).is_none_or(|c| c.as_str() == pile.key.condition)
                && (entry.lang.as_ref()).is_none_or(|l| *l == pile.key.lang)
            {
                owned = owned.saturating_add(pile.owned);
                let take = wanted.min(pile.left);
                pile.left -= take;
                pile.taken += take;
                wanted -= take;
            }
        }
        if wanted > 0 {
            short.push(ShortLine {
                line: line.clone(),
                added: line.entry.quantity - wanted,
                owned,
            });
        }
    }
    let mut copies = 0u32;
    for pile in piles.into_values().flatten().filter(|p| p.taken > 0) {
        set(conn, group_id, &pile.key, pile.there + pile.taken)?;
        copies = copies.saturating_add(pile.taken);
    }
    short.sort_by_key(|s| s.line.entry.line);
    Ok((copies, short))
}

/// Whether a line that names a printing names a single one, not just a set.
fn one_printing(line: &ResolvedEntry) -> bool {
    line.entry.collector_number.is_some() || line.entry.scryfall_id.is_some()
}

/// The catalog's code of the set a line names; `None` if it names none, or a
/// printing that isn't in the catalog.
fn line_set(conn: &Connection, line: &ResolvedEntry) -> rusqlite::Result<Option<String>> {
    if !line.entry.names_printing() || !line.printing_matched {
        return Ok(None);
    }
    conn.prepare_cached("SELECT set_code FROM cards WHERE id = ?1")?
        .query_row([&line.card_id], |r| r.get(0))
        .optional()
}

/// What the collection has of an Oracle card, in the order a list takes it.
fn piles_of(conn: &Connection, group_id: &str, oracle_id: &str) -> Result<Vec<Pile>, Error> {
    let mut entries = collection::entries_for_card(conn, oracle_id)?;
    // Stable: the newest printing stays first among each.
    entries.sort_by_key(|e| e.finish != Finish::Nonfoil);
    entries
        .into_iter()
        .map(|e| {
            let key = key_of(&e);
            let there = quantity(conn, group_id, &key)?;
            Ok(Pile {
                finish: e.finish,
                set_code: e.card.map(|c| c.set_code),
                owned: e.quantity,
                there,
                left: e.quantity.saturating_sub(there),
                taken: 0,
                key,
            })
        })
        .collect()
}

/// What [`add_matching`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Added {
    /// Copies put in the group.
    pub copies: u32,
    /// Piles that matched.
    pub matching: u32,
    /// Those of them left out of a group of owned cards, as the collection
    /// has none.
    pub not_owned: u32,
}

/// Put every pile of the collection, or of the group `from`, that matches
/// `query` (search syntax; all of them if it's empty) in the group. All or
/// nothing.
///
/// A group of owned cards gets whole piles, as far as the collection has
/// them. One of wanted cards gets a copy of each, or as many as `from` wants:
/// having some doesn't mean wanting as many more. Piles that are there keep
/// their copies if they have as many, so doing it again adds nothing.
pub fn add_matching(
    conn: &Connection,
    group_id: &str,
    from: Option<&str>,
    query: &str,
) -> Result<Added, Error> {
    let tx = conn.unchecked_transaction()?;
    let added = add_matching_in(&tx, group_id, from, query)?;
    tx.commit()?;
    Ok(added)
}

/// [`add_matching`], in the caller's transaction.
fn add_matching_in(
    conn: &Connection,
    group_id: &str,
    from: Option<&str>,
    query: &str,
) -> Result<Added, Error> {
    let group = live_group(conn, group_id)?;
    let (cards, wanted) = match from {
        Some(id) => (source(id), live_group(conn, id)?.kind == Kind::Wanted),
        None => (Source::own(), false),
    };
    let all = ListOptions {
        query: query.to_string(),
        limit: usize::MAX,
        ..ListOptions::default()
    };
    let mut added = Added::default();
    for e in collection::list_from(conn, &cards, &all)?.entries {
        let key = key_of(&e);
        added.matching += 1;
        let copies = match group.kind {
            Kind::Owned => {
                let owned = live_quantity(conn, &key)?;
                if owned == 0 {
                    added.not_owned += 1;
                }
                e.quantity.min(owned)
            }
            Kind::Wanted if wanted => e.quantity,
            Kind::Wanted => 1,
        };
        let there = quantity(conn, group_id, &key)?;
        if copies > there {
            set(conn, group_id, &key, copies)?;
            added.copies = added.copies.saturating_add(copies - there);
        }
    }
    Ok(added)
}

/// A page of what's in a group, as [`collection::list`] lists the collection.
pub fn cards(
    conn: &Connection,
    group_id: &str,
    opts: &ListOptions,
) -> Result<CollectionPage, Error> {
    Ok(collection::list_from(conn, &source(group_id), opts)?)
}

/// A group's totals, as [`collection::stats`].
pub fn stats(conn: &Connection, group_id: &str) -> Result<Stats, Error> {
    Ok(collection::stats_from(conn, &source(group_id))?)
}

/// A group as a card list, as [`collection::export_text`].
pub fn export_text(conn: &Connection, group_id: &str, style: Style) -> Result<Exported, Error> {
    live_group(conn, group_id)?;
    Ok(collection::export_from(conn, &source(group_id), style)?)
}

/// Which groups have which piles: group id → copies there.
pub type Memberships = HashMap<Slot, HashMap<String, u32>>;

/// The groups the piles of these printings are in. The languages of the
/// result's slots are spelled out, as [`collection::CollectionEntry::slot`]'s;
/// piles in no group are absent.
pub fn memberships(conn: &Connection, card_ids: &[&str]) -> Result<Memberships, Error> {
    // One bound JSON array rather than a variable number of placeholders.
    let ids = serde_json::Value::from(card_ids.to_vec()).to_string();
    let mut found = Memberships::new();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT cc.card_id, cc.finish, cc.condition, cc.lang, cc.group_id, cc.quantity
         FROM group_cards cc JOIN card_groups g ON g.id = cc.group_id AND g.deleted_at IS NULL
         WHERE cc.card_id IN (SELECT value FROM json_each(?1)) AND cc.deleted_at IS NULL AND {}",
        known_keys()
    ))?;
    let mut rows = stmt.query([ids])?;
    while let Some(r) = rows.next()? {
        let copies = found.entry(slot_columns(r)?).or_default();
        copies.insert(r.get(4)?, r.get(5)?);
    }
    Ok(found)
}

// ---------------------------------------------------------------------------
// Keeping up with the collection

/// Take the copies that are no longer in the collection out of the groups of
/// owned cards: those of the printing `card_id`, or of any. To be called in
/// the transaction of every write that may remove copies.
pub(crate) fn trim(conn: &Connection, card_id: Option<&str>) -> rusqlite::Result<bool> {
    let which = match card_id {
        Some(_) => "gc.card_id = ?2",
        None => "?2 IS NULL",
    };
    let entry = "c.card_id = gc.card_id AND c.finish = gc.finish AND c.condition = gc.condition
                 AND c.lang = gc.lang AND c.deleted_at IS NULL";
    let owned = "gc.deleted_at IS NULL
                 AND gc.group_id IN (SELECT id FROM card_groups WHERE kind = 'owned')";
    let now = ids::now_ms();
    let gone = conn
        .prepare_cached(&format!(
            "UPDATE group_cards AS gc SET deleted_at = ?1, updated_at = max(?1, gc.updated_at + 1)
             WHERE {which} AND {owned}
               AND NOT EXISTS (SELECT 1 FROM collection_cards c WHERE {entry})"
        ))?
        .execute(params![now, card_id])?;
    let fewer = conn
        .prepare_cached(&format!(
            "UPDATE group_cards AS gc
             SET quantity = c.quantity, updated_at = max(?1, gc.updated_at + 1)
             FROM collection_cards AS c
             WHERE {which} AND {owned} AND {entry} AND gc.quantity > c.quantity"
        ))?
        .execute(params![now, card_id])?;
    Ok(gone + fewer > 0)
}

/// The copies of the collection entry `from` (printing, finish, condition,
/// language) became `to`: they stay in the groups of owned cards they're in.
/// In the transaction of the change.
pub(crate) fn follow(conn: &Connection, from: [&str; 4], to: &SlotKey) -> rusqlite::Result<()> {
    let [card_id, finish, condition, lang] = from;
    let moved: Vec<(String, String, u32)> = conn
        .prepare_cached(
            "SELECT id, group_id, quantity FROM group_cards
             WHERE card_id = ?1 AND finish = ?2 AND condition = ?3 AND lang = ?4
               AND deleted_at IS NULL
               AND group_id IN (SELECT id FROM card_groups WHERE kind = 'owned')",
        )?
        .query_map(params![card_id, finish, condition, lang], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    for (id, group_id, copies) in moved {
        soft_delete(conn, &id)?;
        let there = quantity(conn, &group_id, to)?;
        set(conn, &group_id, to, there.saturating_add(copies))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rows

/// Columns read by [`group_row`], from `card_groups g`.
pub(crate) const GROUP_COLUMNS: &str = "g.id, g.name, g.kind, g.created_at, g.updated_at";

/// `None` for a group of an unknown kind.
fn group_row(r: &Row) -> rusqlite::Result<Option<Group>> {
    let Some(kind) = Kind::from_key(&r.get::<_, String>(2)?) else {
        return Ok(None);
    };
    Ok(Some(Group {
        id: r.get(0)?,
        name: r.get(1)?,
        kind,
        created_at: r.get(3)?,
        updated_at: r.get(4)?,
    }))
}

/// [`GROUP_COLUMNS`], then the copies in the group.
pub(crate) fn summary_row(r: &Row) -> rusqlite::Result<Option<GroupSummary>> {
    let Some(group) = group_row(r)? else {
        return Ok(None);
    };
    Ok(Some(GroupSummary {
        group,
        copies: r.get(5)?,
    }))
}

fn live_group(conn: &Connection, id: &str) -> Result<Group, Error> {
    group(conn, id)?.ok_or_else(|| Error::NotFound(id.to_string()))
}

fn clean_name(name: &str) -> Result<String, Error> {
    let name = clip(name.trim(), MAX_GROUP_NAME);
    if name.is_empty() {
        return Err(Error::NoName);
    }
    Ok(name)
}

/// A group's cards, laid out like `collection_cards`.
fn source(group_id: &str) -> Source {
    Source {
        table: "group_cards cc",
        scope: |n| format!("cc.group_id = ?{n} AND cc.deleted_at IS NULL"),
        params: vec![Value::Text(group_id.to_string())],
    }
}

fn key_of(e: &CollectionEntry) -> SlotKey {
    SlotKey::new(&e.card_id, e.oracle_id.clone(), &e.slot(), e.lang.clone())
}

/// The stored form of `slot`, as [`resolve_slot`]. A pile already in the
/// group resolves even if its printing has left the catalog.
fn resolve(conn: &Connection, group_id: &str, slot: &Slot) -> Result<SlotKey, Error> {
    if let Some(lang) = &slot.lang {
        let mut key = SlotKey::new(&slot.card_id, String::new(), slot, lang.clone());
        let oracle_id = conn
            .prepare_cached(
                "SELECT oracle_id FROM group_cards
                 WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
                   AND lang = ?5 AND deleted_at IS NULL",
            )?
            .query_row(
                params![group_id, key.card_id, key.finish, key.condition, key.lang],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(oracle_id) = oracle_id {
            key.oracle_id = oracle_id;
            return Ok(key);
        }
    }
    Ok(resolve_slot(conn, slot)?)
}

/// Copies of a pile in a group.
fn quantity(conn: &Connection, group_id: &str, key: &SlotKey) -> rusqlite::Result<u32> {
    Ok(conn
        .prepare_cached(
            "SELECT quantity FROM group_cards
             WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
               AND lang = ?5 AND deleted_at IS NULL",
        )?
        .query_row(
            params![group_id, key.card_id, key.finish, key.condition, key.lang],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Set a pile's copies in a group: 0 soft-deletes its row, and a soft-deleted
/// one is revived.
fn set(conn: &Connection, group_id: &str, key: &SlotKey, quantity: u32) -> rusqlite::Result<()> {
    let now = ids::now_ms();
    if quantity == 0 {
        conn.prepare_cached(
            "UPDATE group_cards SET deleted_at = ?6, updated_at = max(?6, updated_at + 1)
             WHERE group_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
               AND lang = ?5 AND deleted_at IS NULL",
        )?
        .execute(params![
            group_id,
            key.card_id,
            key.finish,
            key.condition,
            key.lang,
            now
        ])?;
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO group_cards (group_id, card_id, finish, condition, lang, created_at,
                                  updated_at, id, oracle_id, quantity)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9)
         ON CONFLICT (group_id, card_id, finish, condition, lang) DO UPDATE SET
             quantity = excluded.quantity, deleted_at = NULL,
             updated_at = max(excluded.updated_at, updated_at + 1)",
    )?
    .execute(params![
        group_id,
        key.card_id,
        key.finish,
        key.condition,
        key.lang,
        now,
        ids::new_id(),
        key.oracle_id,
        quantity
    ])?;
    Ok(())
}

fn soft_delete(conn: &Connection, id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "UPDATE group_cards SET deleted_at = ?2, updated_at = max(?2, updated_at + 1)
         WHERE id = ?1",
    )?
    .execute(params![id, ids::now_ms()])?;
    Ok(())
}
