//! Friends: the signed-in account's friends, requests and blocks, how its public
//! decks are doing, and local, read-only copies of the collections friends share, with their groups.
//!
//! The server decides who sees what ([`scrollrack_protocol`] has the rules);
//! this keeps the last answer in the user database so the Friends views work
//! offline, and keeps friends' cards apart from the user's own
//! (`friend_*` tables, see `USER_SCHEMA_V3` and later in [`crate::db`]). A friend's
//! collection is deleted here as soon as the server says it may no longer be
//! read: unfriended, blocked, made private, or the account gone. Signing out
//! (or into another account) deletes all of it.
//!
//! Actions (sending a request, accepting, blocking, changing the profile)
//! are [`crate::sync::Client`] calls; call [`refresh`] after one to see its
//! effect here.
//!
//! Nothing here holds the sync [`crate::sync::lock`]. Every write checks, in
//! its own transaction, that the sign-in it was made for is still the
//! current one, so data fetched for one account never lands after signing
//! out or into another.

#[cfg(test)]
mod tests;

use std::collections::HashMap;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use scrollrack_protocol::{
    BlockedPerson, CollectionRow, DeckStats, ErrorCode, Friend, FriendCollectionPage,
    FriendCollectionRequest, FriendRequest, GroupCardRow, GroupRow, MAX_QUANTITY, OwnDeckStats,
    Profile, SharedCollection, Social, Visibility,
};

use crate::collection::{self, CollectionPage, ListOptions, Source, Stats, known_keys};
use crate::groups::{self, GroupSummary};
use crate::ids;
use crate::sync::{self, ApiError, Client, Db, Identity, TokenStore, account};

/// The server, as [`refresh`] needs it. [`Client`] is the real one.
pub trait SocialServer {
    fn social(&self) -> Result<Social, ApiError>;
    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError>;
}

impl SocialServer for Client {
    fn social(&self) -> Result<Social, ApiError> {
        Client::social(self)
    }

    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        Client::friend_collection(self, friend_id, request)
    }
}

impl<T: SocialServer + ?Sized> SocialServer for &T {
    fn social(&self) -> Result<Social, ApiError> {
        (**self).social()
    }

    fn friend_collection(
        &self,
        friend_id: &str,
        request: &FriendCollectionRequest,
    ) -> Result<FriendCollectionPage, ApiError> {
        (**self).friend_collection(friend_id, request)
    }
}

/// What a [`refresh`] changed here, so views know what to reload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refreshed {
    /// The profile, friends, requests, blocks or numbers of the public decks
    /// changed.
    pub social_changed: bool,
    /// Friends whose local collection, or its groups, changed: updated, replaced or deleted.
    pub collections_changed: Vec<String>,
}

/// The last [`Social`] fetched, as kept here.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub profile: Profile,
    /// Sorted by username.
    pub friends: Vec<FriendSummary>,
    pub incoming: Vec<FriendRequest>,
    pub outgoing: Vec<FriendRequest>,
    pub blocked: Vec<BlockedPerson>,
    /// How the account's public decks are doing, by deck id.
    pub decks: HashMap<String, DeckStats>,
    /// Unix ms, by this device's clock.
    pub refreshed_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FriendSummary {
    /// Their account id.
    pub id: String,
    pub username: String,
    /// Unix ms.
    pub since: i64,
    /// They let friends read their collection.
    pub shares_collection: bool,
    /// Copies in the local copy of their collection; 0 if there's none.
    pub copies: u64,
    /// Unix ms when the local copy was last brought up to date; `None` if
    /// there's none.
    pub collection_synced_at: Option<i64>,
}

/// A friend who has a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub friend_id: String,
    pub username: String,
    /// Over all their printings, finishes, conditions and languages of it.
    pub copies: u32,
}

/// Fetch the profile, friends, requests and blocks for the sign-in
/// `identity` (whose token `server` sends), keep them, and bring the local
/// copy of every shared collection up to date. Copies of collections no
/// longer shared, and of people no longer friends, are deleted.
///
/// Stops with [`sync::Error::SignedOut`] or [`sync::Error::AccountChanged`],
/// writing nothing more, if `identity` is no longer the current sign-in. An
/// [`sync::protocol::ErrorCode::Unauthorized`] answer is returned as is;
/// [`refresh_account`] also signs out then.
///
/// Must not be called with `db` locked by this thread, nor inside a
/// transaction.
pub fn refresh(
    db: &impl Db,
    server: &impl SocialServer,
    identity: &Identity,
) -> Result<Refreshed, sync::Error> {
    let mut conflicts = 0;
    let (social_changed, collections_changed, behind) = loop {
        let before = db.with(last_refresh)?;
        let social = server.social()?;
        if let Some(stored) = db.with(|conn| store_social(conn, identity, before, &social))? {
            break stored;
        }
        // Another refresh stored its answer meanwhile, and this one may be
        // older: ask again.
        conflicts += 1;
        if conflicts > sync::MAX_CONFLICTS {
            return Err(sync::Error::Busy);
        }
    };
    let mut refreshed = Refreshed {
        social_changed,
        collections_changed,
    };
    for copy in &behind {
        if refresh_collection(db, server, identity, copy)? {
            refreshed.collections_changed.push(copy.friend_id.clone());
        }
    }
    Ok(refreshed)
}

/// [`refresh`] with the signed-in account (its token from `tokens`), signing
/// out here if the server no longer accepts this device. For the CLI.
pub fn refresh_account(db: &impl Db, tokens: &TokenStore) -> Result<Refreshed, sync::Error> {
    let (link, client) = sync::session(db, tokens)?;
    refresh_signed_in(db, tokens, &link.identity(), &client)
}

/// [`refresh`], and sign out of `identity` if the server no longer accepts
/// it.
fn refresh_signed_in(
    db: &impl Db,
    tokens: &TokenStore,
    identity: &Identity,
    server: &impl SocialServer,
) -> Result<Refreshed, sync::Error> {
    let result = refresh(db, server, identity);
    if let Err(sync::Error::Api(e)) = &result
        && e.code() == Some(ErrorCode::Unauthorized)
    {
        // Like a sync would; signing out wants the lock, which a refresh
        // doesn't hold.
        let _lock = sync::lock(db)?;
        sync::forget(db, tokens, identity)?;
    }
    result
}

/// The last [`refresh`]'s result; `None` when signed out or before the first
/// one.
pub fn snapshot(conn: &Connection) -> rusqlite::Result<Option<Snapshot>> {
    let Some((profile, refreshed_at)) = profile(conn)? else {
        return Ok(None);
    };
    let friends = conn
        .prepare_cached(
            "SELECT f.id, f.username, f.since, f.shared_version IS NOT NULL,
                    coalesce((SELECT sum(fc.quantity) FROM friend_collection fc
                              WHERE fc.friend_id = f.id), 0),
                    f.collection_synced_at
             FROM friends f ORDER BY f.username, f.id",
        )?
        .query_map([], |r| {
            Ok(FriendSummary {
                id: r.get(0)?,
                username: r.get(1)?,
                since: r.get(2)?,
                shares_collection: r.get(3)?,
                copies: r.get::<_, i64>(4)?.max(0).cast_unsigned(),
                collection_synced_at: r.get(5)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(Some(Snapshot {
        profile,
        friends,
        incoming: requests(conn, INCOMING)?,
        outgoing: requests(conn, OUTGOING)?,
        blocked: blocked(conn)?,
        decks: (deck_stats(conn)?.into_iter())
            .map(|d| (d.deck_id, d.stats))
            .collect(),
        refreshed_at,
    }))
}

/// A page of the local copy of `friend_id`'s collection, like
/// [`collection::list`] (same query syntax, sorting and visibility rules).
/// [`collection::CollectionEntry::id`] is `card_id/finish/condition/lang`
/// and `updated_at` the server's time of the entry's last change. Empty for
/// someone who isn't a friend sharing their collection.
pub fn collection(
    conn: &Connection,
    friend_id: &str,
    opts: &ListOptions,
) -> Result<CollectionPage, collection::Error> {
    collection::list_from(conn, &copy_of(friend_id), opts)
}

/// Totals of the local copy of `friend_id`'s collection, like
/// [`collection::stats`].
pub fn collection_stats(conn: &Connection, friend_id: &str) -> Result<Stats, collection::Error> {
    collection::stats_from(conn, &copy_of(friend_id))
}

/// The groups in the local copy of `friend_id`'s collection, in the order of
/// [`groups::list`].
pub fn groups(conn: &Connection, friend_id: &str) -> rusqlite::Result<Vec<GroupSummary>> {
    let mut groups: Vec<GroupSummary> = conn
        .prepare_cached(&format!(
            "SELECT {}, (SELECT coalesce(sum(cc.quantity), 0) FROM friend_group_cards cc
                         WHERE cc.friend_id = g.friend_id AND cc.group_id = g.id AND {})
             FROM friend_groups g WHERE g.friend_id = ?1",
            groups::GROUP_COLUMNS,
            known_keys()
        ))?
        .query_map([friend_id], groups::summary_row)?
        .filter_map(Result::transpose)
        .collect::<Result<_, _>>()?;
    groups::sort(&mut groups);
    Ok(groups)
}

/// A page of the group `group_id` of `friend_id`, like [`collection`].
pub fn group_cards(
    conn: &Connection,
    friend_id: &str,
    group_id: &str,
    opts: &ListOptions,
) -> Result<CollectionPage, collection::Error> {
    collection::list_from(conn, &group_of(friend_id, group_id), opts)
}

/// Totals of a friend's group, like [`collection_stats`].
pub fn group_stats(
    conn: &Connection,
    friend_id: &str,
    group_id: &str,
) -> Result<Stats, collection::Error> {
    collection::stats_from(conn, &group_of(friend_id, group_id))
}

/// Friends whose local collection copy has the Oracle card `oracle_id`, most
/// copies first, then by username.
pub fn owners(conn: &Connection, oracle_id: &str) -> rusqlite::Result<Vec<Owner>> {
    conn.prepare_cached(
        "SELECT f.id, f.username, sum(fc.quantity) AS copies
         FROM friend_collection fc JOIN friends f ON f.id = fc.friend_id
         WHERE fc.oracle_id = ?1
         GROUP BY f.id
         ORDER BY copies DESC, f.username, f.id",
    )?
    .query_map([oracle_id], |r| {
        Ok(Owner {
            friend_id: r.get(0)?,
            username: r.get(1)?,
            copies: u32::try_from(r.get::<_, i64>(2)?.max(0)).unwrap_or(u32::MAX),
        })
    })?
    .collect()
}

/// Delete every friends row: the profile, friends, requests, blocks, how the
/// public decks are doing and friends' collections. For signing out; inside the caller's transaction.
pub(crate) fn delete_all(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "DELETE FROM friend_collection;
         DELETE FROM friend_groups;
         DELETE FROM friend_group_cards;
         DELETE FROM friends;
         DELETE FROM friend_requests;
         DELETE FROM friend_blocks;
         DELETE FROM social_decks;
         DELETE FROM social_profile;",
    )
}

// ---------------------------------------------------------------------------
// Refreshing

/// A friend's local collection copy that is behind their shared one, as
/// [`store_social`] found it.
struct Behind {
    friend_id: String,
    /// The copy's id, cursor and epoch when found. Only a copy still at these
    /// is written to: otherwise another refresh got there first, or deleted
    /// it.
    copy_id: i64,
    cursor: i64,
    epoch: Option<String>,
    /// Where to read from.
    from: FriendCollectionRequest,
}

/// Pages of a friend's collection.
struct Fetched {
    /// Read from cursor 0: the whole collection, to replace the copy with.
    from_start: bool,
    /// Never empty.
    pages: Vec<FriendCollectionPage>,
}

/// Take the write lock up front: these transactions read, then write, and
/// another process may refresh the same file.
fn write_tx(conn: &Connection) -> rusqlite::Result<Transaction<'_>> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
}

/// [`sync::Error::SignedOut`] or [`sync::Error::AccountChanged`] unless
/// `identity` is the one signed in.
fn signed_in_as(conn: &Connection, identity: &Identity) -> Result<(), sync::Error> {
    let link = account::current(conn)?.ok_or(sync::Error::SignedOut)?;
    if link.identity() != *identity {
        return Err(sync::Error::AccountChanged);
    }
    Ok(())
}

/// When [`store_social`] last stored something: different after each time.
fn last_refresh(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT refreshed_at FROM social_profile")?
        .query_row([], |r| r.get(0))
        .optional()
}

/// Whether anything but collection versions changed, the friends whose copy
/// was deleted, and the copies that are behind.
type Stored = (bool, Vec<String>, Vec<Behind>);

/// Keep `social` in place of the cached one, deleting the copies of
/// collections no longer shared. `before` is the [`last_refresh`] from before
/// `social` was asked for; `None`, with nothing written, if there was another
/// since.
fn store_social(
    conn: &Connection,
    identity: &Identity,
    before: Option<i64>,
    social: &Social,
) -> Result<Option<Stored>, sync::Error> {
    let tx = write_tx(conn)?;
    signed_in_as(&tx, identity)?;
    if last_refresh(&tx)? != before {
        return Ok(None);
    }
    let now = ids::now_ms();
    // Never the same twice, for `last_refresh`.
    let refreshed_at = if before == Some(now) { now + 1 } else { now };
    let changed = cached_social(&tx)?.map(|s| shape(&s)) != Some(shape(social));

    tx.prepare_cached(
        "INSERT OR REPLACE INTO social_profile 
             (id, username, visibility, refreshed_at, avatar_card_id, banner_card_id)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        social.profile.username,
        visibility_key(social.profile.collection_visibility),
        refreshed_at,
        social.profile.avatar_card_id,
        social.profile.banner_card_id
    ])?;
    tx.execute_batch(
        "DELETE FROM friend_requests; DELETE FROM friend_blocks; DELETE FROM social_decks;",
    )?;
    for (direction, list) in [(INCOMING, &social.incoming), (OUTGOING, &social.outgoing)] {
        let mut insert = tx.prepare_cached(
            "INSERT OR REPLACE INTO friend_requests (direction, id, username, created_at)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for r in list {
            insert.execute(params![direction, r.id, r.username, r.created_at])?;
        }
    }
    let mut insert = tx.prepare_cached(
        "INSERT OR REPLACE INTO friend_blocks (id, username, created_at) VALUES (?1, ?2, ?3)",
    )?;
    for b in &social.blocked {
        insert.execute(params![b.id, b.username, b.created_at])?;
    }
    drop(insert);
    let mut insert = tx.prepare_cached(
        "INSERT OR REPLACE INTO social_decks (deck_id, views, likes, comments)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for d in &social.decks {
        let n = [d.stats.views, d.stats.likes, d.stats.comments].map(u64::cast_signed);
        insert.execute(params![d.deck_id, n[0], n[1], n[2]])?;
    }
    drop(insert);

    // Friends' rows hold where their copy is, so they're kept, not replaced.
    let had_copy: HashMap<String, bool> = tx
        .prepare_cached(&format!("SELECT f.id, {HAS_COPY} FROM friends f"))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let now: HashMap<&str, &Friend> = social.friends.iter().map(|f| (f.id.as_str(), f)).collect();
    let mut deleted = Vec::new();
    for (id, had) in &had_copy {
        if !now.contains_key(id.as_str()) {
            delete_rows(&tx, id)?;
            tx.prepare_cached("DELETE FROM friends WHERE id = ?1")?
                .execute([id])?;
            if *had {
                deleted.push(id.clone());
            }
        }
    }
    for f in &social.friends {
        let shared = f.collection.as_ref();
        tx.prepare_cached(
            "INSERT INTO friends (id, username, since, shared_version, shared_epoch, copy_id)
             VALUES (?1, ?2, ?3, ?4, ?5, random())
             ON CONFLICT (id) DO UPDATE SET
                 username = excluded.username, since = excluded.since,
                 shared_version = excluded.shared_version, shared_epoch = excluded.shared_epoch,
                 copy_id = CASE WHEN excluded.shared_version IS NULL THEN excluded.copy_id
                                ELSE copy_id END",
        )?
        .execute(params![
            f.id,
            f.username,
            f.since,
            shared.map(|c| c.version),
            shared.map(|c| &c.epoch)
        ])?;
        if shared.is_none() && had_copy.get(&f.id) == Some(&true) {
            drop_copy(&tx, &f.id)?;
            deleted.push(f.id.clone());
        }
    }
    deleted.sort();
    deleted.dedup();

    // A cursor past the friend's version means their collection was
    // restored without a new epoch: reading it gets a resync.
    let behind = tx
        .prepare_cached(
            "SELECT id, collection_cursor, collection_epoch, collection_synced_at IS NOT NULL
                    AND collection_epoch IS shared_epoch, copy_id
             FROM friends
             WHERE shared_version IS NOT NULL
               AND (collection_synced_at IS NULL OR collection_epoch IS NOT shared_epoch
                    OR collection_cursor != shared_version)
             ORDER BY username, id",
        )?
        .query_map([], |r| {
            let (cursor, epoch): (i64, Option<String>) = (r.get(1)?, r.get(2)?);
            let resume: bool = r.get(3)?;
            Ok(Behind {
                friend_id: r.get(0)?,
                from: if resume {
                    FriendCollectionRequest {
                        cursor,
                        epoch: epoch.clone().filter(|e| !e.is_empty()),
                    }
                } else {
                    FriendCollectionRequest {
                        cursor: 0,
                        epoch: None,
                    }
                },
                copy_id: r.get(4)?,
                cursor,
                epoch,
            })
        })?
        .collect::<Result<_, _>>()?;
    tx.commit()?;
    Ok(Some((changed, deleted, behind)))
}

/// Bring one friend's copy up to date. Returns whether it changed.
fn refresh_collection(
    db: &impl Db,
    server: &impl SocialServer,
    identity: &Identity,
    copy: &Behind,
) -> Result<bool, sync::Error> {
    match fetch(server, copy) {
        Ok(fetched) => db.with(|conn| apply(conn, identity, copy, &fetched)),
        // They stopped sharing, or aren't friends any more, since the
        // profile was read.
        Err(e) if e.code() == Some(ErrorCode::NotFound) => {
            db.with(|conn| forget_copy(conn, identity, copy))
        }
        Err(e) => Err(e.into()),
    }
}

/// All the pages from `copy.from`, or from cursor 0 if the server says that
/// is out of date.
fn fetch(server: &impl SocialServer, copy: &Behind) -> Result<Fetched, ApiError> {
    match pages(server, &copy.friend_id, &copy.from) {
        Err(e) if e.code() == Some(ErrorCode::Resync) => {
            let start = FriendCollectionRequest {
                cursor: 0,
                epoch: None,
            };
            Ok(Fetched {
                from_start: true,
                pages: pages(server, &copy.friend_id, &start)?,
            })
        }
        pages => Ok(Fetched {
            from_start: copy.from.cursor == 0,
            pages: pages?,
        }),
    }
}

/// The page from `from` and the pages after it.
fn pages(
    server: &impl SocialServer,
    friend_id: &str,
    from: &FriendCollectionRequest,
) -> Result<Vec<FriendCollectionPage>, ApiError> {
    let mut pages = vec![server.friend_collection(friend_id, from)?];
    while let Some(last) = pages.last().filter(|p| p.more) {
        let cursor = last.cursor;
        let page = server.friend_collection(
            friend_id,
            &FriendCollectionRequest {
                cursor,
                epoch: Some(last.epoch.clone()).filter(|e| !e.is_empty()),
            },
        )?;
        if page.more && page.cursor <= cursor {
            return Err(ApiError::BadResponse("the cursor didn't advance".into()));
        }
        pages.push(page);
    }
    Ok(pages)
}

/// Whether `copy` is still as found, for a friend still sharing with us.
fn still_as_found(tx: &Transaction, copy: &Behind) -> rusqlite::Result<bool> {
    let now: Option<(i64, Option<String>, bool)> = tx
        .prepare_cached(
            "SELECT collection_cursor, collection_epoch, shared_version IS NOT NULL
             FROM friends WHERE id = ?1 AND copy_id = ?2",
        )?
        .query_row(params![copy.friend_id, copy.copy_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    Ok(now.is_some_and(|(cursor, epoch, shared)| {
        shared && cursor == copy.cursor && epoch == copy.epoch
    }))
}

/// Merge `fetched` into the copy, or replace the copy with it, all at once.
/// Returns whether the copy changed; nothing is written if another refresh
/// got there first.
fn apply(
    conn: &Connection,
    identity: &Identity,
    copy: &Behind,
    fetched: &Fetched,
) -> Result<bool, sync::Error> {
    let tx = write_tx(conn)?;
    signed_in_as(&tx, identity)?;
    if !still_as_found(&tx, copy)? {
        return Ok(false);
    }
    let id = &copy.friend_id;
    let had_copy: bool = tx
        .prepare_cached(&format!("SELECT {HAS_COPY} FROM friends f WHERE f.id = ?1"))?
        .query_row([id], |r| r.get(0))?;
    let mut changed = !had_copy;
    if fetched.from_start {
        changed |= delete_rows(&tx, id)?;
    }
    for row in fetched.pages.iter().flat_map(|p| &p.collection) {
        changed |= put_row(&tx, id, row)?;
    }
    // Cards first: they are deleted with their group, which may be on a later
    // page than they are.
    for row in fetched.pages.iter().flat_map(|p| &p.group_cards) {
        changed |= put_group_card(&tx, id, row)?;
    }
    for row in fetched.pages.iter().flat_map(|p| &p.groups) {
        changed |= put_group(&tx, id, row)?;
    }
    let last = fetched.pages.last().expect("at least one page");
    tx.prepare_cached(
        "UPDATE friends SET collection_cursor = ?2, collection_epoch = ?3,
                            collection_synced_at = ?4
         WHERE id = ?1",
    )?
    .execute(params![id, last.cursor, last.epoch, ids::now_ms()])?;
    tx.commit()?;
    Ok(changed)
}

/// Write one row of a friend's collection; quantity 0 removes it. Returns
/// whether anything changed.
fn put_row(tx: &Transaction, friend_id: &str, row: &CollectionRow) -> rusqlite::Result<bool> {
    let key = params![friend_id, row.card_id, row.finish, row.condition, row.lang];
    if row.quantity <= 0 {
        return Ok(tx
            .prepare_cached(
                "DELETE FROM friend_collection
                 WHERE friend_id = ?1 AND card_id = ?2 AND finish = ?3 AND condition = ?4
                   AND lang = ?5",
            )?
            .execute(key)?
            > 0);
    }
    tx.prepare_cached(
        "INSERT INTO friend_collection (friend_id, card_id, finish, condition, lang, oracle_id,
                                        quantity, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (friend_id, card_id, finish, condition, lang) DO UPDATE SET
             oracle_id = excluded.oracle_id, quantity = excluded.quantity,
             updated_at = excluded.updated_at",
    )?
    .execute(params![
        friend_id,
        row.card_id,
        row.finish,
        row.condition,
        row.lang,
        row.oracle_id,
        row.quantity.min(MAX_QUANTITY),
        row.updated_at
    ])?;
    Ok(true)
}

/// Write one of a friend's groups, or delete it with its cards. Returns
/// whether anything changed.
fn put_group(tx: &Transaction, friend_id: &str, row: &GroupRow) -> rusqlite::Result<bool> {
    if row.deleted {
        tx.prepare_cached("DELETE FROM friend_group_cards WHERE friend_id = ?1 AND group_id = ?2")?
            .execute([friend_id, &row.id])?;
        return Ok(tx
            .prepare_cached("DELETE FROM friend_groups WHERE friend_id = ?1 AND id = ?2")?
            .execute([friend_id, &row.id])?
            > 0);
    }
    tx.prepare_cached(
        "INSERT OR REPLACE INTO friend_groups (friend_id, id, name, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute(params![
        friend_id,
        row.id,
        row.name,
        row.kind,
        row.created_at,
        row.updated_at
    ])?;
    Ok(true)
}

/// [`put_row`], in a friend's group.
fn put_group_card(tx: &Transaction, friend_id: &str, row: &GroupCardRow) -> rusqlite::Result<bool> {
    let key = params![
        friend_id,
        row.group_id,
        row.card_id,
        row.finish,
        row.condition,
        row.lang
    ];
    if row.quantity <= 0 {
        return Ok(tx
            .prepare_cached(
                "DELETE FROM friend_group_cards
                 WHERE friend_id = ?1 AND group_id = ?2 AND card_id = ?3 AND finish = ?4
                   AND condition = ?5 AND lang = ?6",
            )?
            .execute(key)?
            > 0);
    }
    tx.prepare_cached(
        "INSERT OR REPLACE INTO friend_group_cards (friend_id, group_id, card_id, finish,
                                                    condition, lang, oracle_id, quantity,
                                                    updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        friend_id,
        row.group_id,
        row.card_id,
        row.finish,
        row.condition,
        row.lang,
        row.oracle_id,
        row.quantity.min(MAX_QUANTITY),
        row.updated_at
    ])?;
    Ok(true)
}

/// Delete the copy of a collection the server no longer lets us read, also
/// one that another refresh wrote to meanwhile: if they share again after
/// all, the next refresh reads it anew. A copy started since isn't touched.
/// Returns whether there was one.
fn forget_copy(conn: &Connection, identity: &Identity, copy: &Behind) -> Result<bool, sync::Error> {
    let tx = write_tx(conn)?;
    signed_in_as(&tx, identity)?;
    let had_copy: Option<bool> = tx
        .prepare_cached(&format!(
            "SELECT {HAS_COPY} FROM friends f WHERE f.id = ?1 AND f.copy_id = ?2"
        ))?
        .query_row(params![copy.friend_id, copy.copy_id], |r| r.get(0))
        .optional()?;
    let Some(had_copy) = had_copy else {
        return Ok(false);
    };
    drop_copy(&tx, &copy.friend_id)?;
    tx.commit()?;
    Ok(had_copy)
}

/// Delete a friend's copy and where it was read up to. What is being fetched
/// for it is no longer written.
fn drop_copy(tx: &Transaction, friend_id: &str) -> rusqlite::Result<()> {
    delete_rows(tx, friend_id)?;
    tx.prepare_cached(
        "UPDATE friends SET collection_cursor = 0, collection_epoch = NULL,
                            collection_synced_at = NULL, copy_id = random()
         WHERE id = ?1",
    )?
    .execute([friend_id])?;
    Ok(())
}

/// Delete what a friend's copy holds. Returns whether there was anything.
fn delete_rows(tx: &Transaction, friend_id: &str) -> rusqlite::Result<bool> {
    let mut deleted = 0;
    for table in ["friend_collection", "friend_groups", "friend_group_cards"] {
        deleted += tx
            .prepare_cached(&format!("DELETE FROM {table} WHERE friend_id = ?1"))?
            .execute([friend_id])?;
    }
    Ok(deleted > 0)
}

/// Whether the friend `f` has a local copy (perhaps of an empty collection).
const HAS_COPY: &str = "(f.collection_synced_at IS NOT NULL
    OR EXISTS (SELECT 1 FROM friend_collection fc WHERE fc.friend_id = f.id))";

/// `social` without what [`Refreshed::social_changed`] ignores: collection
/// versions, and the order of people with the same username.
fn shape(social: &Social) -> Social {
    let mut s = social.clone();
    for f in &mut s.friends {
        f.collection = f.collection.as_ref().map(|_| SharedCollection {
            version: 0,
            epoch: String::new(),
        });
    }
    s.friends
        .sort_by(|a, b| (&a.username, &a.id).cmp(&(&b.username, &b.id)));
    for list in [&mut s.incoming, &mut s.outgoing] {
        list.sort_by(|a, b| (&a.username, &a.id).cmp(&(&b.username, &b.id)));
    }
    s.blocked
        .sort_by(|a, b| (&a.username, &a.id).cmp(&(&b.username, &b.id)));
    s.decks.sort_by(|a, b| a.deck_id.cmp(&b.deck_id));
    s
}

/// The cached [`Social`], without collection versions; `None` before the
/// first refresh.
fn cached_social(conn: &Connection) -> rusqlite::Result<Option<Social>> {
    let Some((profile, _)) = profile(conn)? else {
        return Ok(None);
    };
    let friends = conn
        .prepare_cached(
            "SELECT id, username, since, shared_version IS NOT NULL FROM friends
             ORDER BY username, id",
        )?
        .query_map([], |r| {
            Ok(Friend {
                id: r.get(0)?,
                username: r.get(1)?,
                since: r.get(2)?,
                collection: r.get::<_, bool>(3)?.then(|| SharedCollection {
                    version: 0,
                    epoch: String::new(),
                }),
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(Some(Social {
        profile,
        friends,
        incoming: requests(conn, INCOMING)?,
        outgoing: requests(conn, OUTGOING)?,
        blocked: blocked(conn)?,
        decks: deck_stats(conn)?,
    }))
}

// ---------------------------------------------------------------------------
// Reading

const INCOMING: &str = "incoming";
const OUTGOING: &str = "outgoing";

/// The cached profile and when it was fetched, while signed in.
fn profile(conn: &Connection) -> rusqlite::Result<Option<(Profile, i64)>> {
    conn.prepare_cached(
        "SELECT username, visibility, refreshed_at, avatar_card_id, banner_card_id
         FROM social_profile
         WHERE EXISTS (SELECT 1 FROM sync_state WHERE signed_in)",
    )?
    .query_row([], |r| {
        let visibility: String = r.get(1)?;
        Ok((
            Profile {
                username: r.get(0)?,
                collection_visibility: visibility_of(&visibility),
                avatar_card_id: r.get(3)?,
                banner_card_id: r.get(4)?,
            },
            r.get(2)?,
        ))
    })
    .optional()
}

fn requests(conn: &Connection, direction: &str) -> rusqlite::Result<Vec<FriendRequest>> {
    conn.prepare_cached(
        "SELECT id, username, created_at FROM friend_requests WHERE direction = ?1
         ORDER BY username, id",
    )?
    .query_map([direction], |r| {
        Ok(FriendRequest {
            id: r.get(0)?,
            username: r.get(1)?,
            created_at: r.get(2)?,
        })
    })?
    .collect()
}

fn blocked(conn: &Connection) -> rusqlite::Result<Vec<BlockedPerson>> {
    conn.prepare_cached("SELECT id, username, created_at FROM friend_blocks ORDER BY username, id")?
        .query_map([], |r| {
            Ok(BlockedPerson {
                id: r.get(0)?,
                username: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?
        .collect()
}

fn deck_stats(conn: &Connection) -> rusqlite::Result<Vec<OwnDeckStats>> {
    conn.prepare_cached(
        "SELECT deck_id, views, likes, comments FROM social_decks ORDER BY deck_id",
    )?
    .query_map([], |r| {
        Ok(OwnDeckStats {
            deck_id: r.get(0)?,
            stats: DeckStats {
                views: r.get::<_, i64>(1)?.cast_unsigned(),
                likes: r.get::<_, i64>(2)?.cast_unsigned(),
                comments: r.get::<_, i64>(3)?.cast_unsigned(),
            },
        })
    })?
    .collect()
}

fn visibility_key(v: Visibility) -> &'static str {
    match v {
        Visibility::Private => "private",
        Visibility::Friends => "friends",
        Visibility::Unknown => "unknown",
    }
}

fn visibility_of(key: &str) -> Visibility {
    match key {
        "private" => Visibility::Private,
        "friends" => Visibility::Friends,
        _ => Visibility::Unknown,
    }
}

/// A friend's copy, as [`collection`] lists it: laid out like
/// `collection_cards`, with `card_id/finish/condition/lang` for the row id.
/// Only friends who share have rows.
fn copy_of(friend_id: &str) -> Source {
    Source {
        table: "(SELECT friend_id,
                        card_id || '/' || finish || '/' || condition || '/' || lang AS id,
                        card_id, oracle_id, finish, condition, lang, quantity, updated_at
                 FROM friend_collection) cc",
        scope: |n| format!("cc.friend_id = ?{n}"),
        params: vec![Value::Text(friend_id.to_string())],
    }
}

/// A friend's group, as [`copy_of`] their collection.
fn group_of(friend_id: &str, group_id: &str) -> Source {
    Source {
        table: "(SELECT friend_id, group_id,
                        card_id || '/' || finish || '/' || condition || '/' || lang AS id,
                        card_id, oracle_id, finish, condition, lang, quantity, updated_at
                 FROM friend_group_cards) cc",
        scope: |n| format!("cc.friend_id = ?{n} AND cc.group_id = ?{}", n + 1),
        params: vec![
            Value::Text(friend_id.to_string()),
            Value::Text(group_id.to_string()),
        ],
    }
}
