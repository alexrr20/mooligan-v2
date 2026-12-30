//! Usernames, friend requests, friends, blocks, and reading a friend's
//! collection and groups. The rules are in [`scrollrack_protocol`].
//!
//! # Locks
//!
//! Every change to `friend_requests`, `friendships` or `blocks` between two
//! people holds a lock on each of them: a transaction-level advisory lock per
//! account, taken in key order so that two changes never wait for each other.
//! That puts in line whatever could race: two people asking each other at the
//! same moment (the second finds the first's request and makes them friends,
//! once), a block and an accept, and parallel requests or accepts that each
//! count friends or requests before adding one. Advisory locks leave the
//! users' rows alone, so these changes don't wait for a sync, which holds the
//! user's row for its whole transaction (`FOR NO KEY UPDATE`).
//!
//! A change that adds a row then takes both users' rows `FOR KEY SHARE`, in id
//! order, before touching anything else: that finds out whether both accounts
//! still exist and keeps them until the commit. Deleting an account takes its
//! row `FOR UPDATE` before anything of these tables, so it either waits for
//! such a change or makes the change wait while it holds nothing else; the
//! change then finds the account gone. A sync's lock doesn't conflict with
//! `KEY SHARE`.

use scrollrack_protocol::{
    BlockedPerson, ErrorCode, Friend, FriendCollectionPage, FriendCollectionRequest, FriendRequest,
    MAX_BLOCKS, MAX_FRIENDS, MAX_OUTGOING_REQUESTS, Profile, ProfileUpdate, RequestOutcome,
    SharedCollection, Social, Visibility, validate::is_uuid, validate::normalize_username,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::App;
use crate::error::{ApiError, ApiResult};
use crate::limits::FRIEND_REQUESTS_PER_USER;
use crate::sync::{Rows, page, uuid};

/// First key of the advisory locks (the second is the account's). Two-key
/// locks never collide with one-key ones, like the migrations'.
const LOCK_CLASS: i32 = 0x4652_4e44;

/// Several reads that must agree, without waiting for a writer.
pub const READ_ONLY: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// `GET /v1/social`.
pub async fn social(app: &App, user_id: Uuid) -> ApiResult<Social> {
    let mut tx = app.db.begin_with(READ_ONLY).await?;
    let social = read_social(&mut tx, user_id, true).await?;
    tx.commit().await?;
    social.ok_or_else(signed_out)
}

/// The account's social side; `None` if it was deleted just now. Friends'
/// collections only `with_collections`.
pub async fn read_social(
    db: &mut PgConnection,
    user_id: Uuid,
    with_collections: bool,
) -> sqlx::Result<Option<Social>> {
    type Row = (Option<String>, String, Option<Uuid>, Option<Uuid>, Uuid);
    let row: Option<Row> = sqlx::query_as(
        "SELECT u.username, u.collection_visibility, u.avatar_card_id, u.banner_card_id, s.epoch
         FROM users u, server_epoch s WHERE u.id = $1",
    )
    .bind(user_id)
    .fetch_optional(&mut *db)
    .await?;
    let Some((username, visibility, avatar, banner, server_epoch)) = row else {
        return Ok(None);
    };

    // Everyone listed has a username (only people with one send or get
    // requests), but an account blocked by id might not.
    type FriendRow = (Uuid, String, i64, Option<i64>, Uuid);
    let friends: Vec<FriendRow> = sqlx::query_as(
        "SELECT u.id, coalesce(u.username, ''), (extract(epoch FROM f.created_at) * 1000)::bigint,
                CASE WHEN u.collection_visibility = 'friends' THEN
                    -- Not `users.version`, which decks raise too.
                    greatest((SELECT max(version) FROM collection_cards WHERE user_id = u.id),
                             (SELECT max(version) FROM card_groups WHERE user_id = u.id),
                             (SELECT max(version) FROM group_cards WHERE user_id = u.id), 0)
                END,
                u.epoch
         FROM friendships f JOIN users u ON u.id = f.friend_id
         WHERE f.user_id = $1 ORDER BY u.username COLLATE \"C\", u.id",
    )
    .bind(user_id)
    .fetch_all(&mut *db)
    .await?;
    // Never those from someone this account blocks: they don't know.
    let incoming: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT u.id, coalesce(u.username, ''), (extract(epoch FROM r.created_at) * 1000)::bigint
         FROM friend_requests r JOIN users u ON u.id = r.sender_id
         WHERE r.recipient_id = $1
           AND NOT EXISTS (SELECT 1 FROM blocks b
                           WHERE b.blocker_id = $1 AND b.blocked_id = r.sender_id)
         ORDER BY u.username COLLATE \"C\", u.id",
    )
    .bind(user_id)
    .fetch_all(&mut *db)
    .await?;
    // With those to someone who blocks this account: it mustn't tell.
    let outgoing: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT u.id, coalesce(u.username, ''), (extract(epoch FROM r.created_at) * 1000)::bigint
         FROM friend_requests r JOIN users u ON u.id = r.recipient_id
         WHERE r.sender_id = $1 ORDER BY u.username COLLATE \"C\", u.id",
    )
    .bind(user_id)
    .fetch_all(&mut *db)
    .await?;
    let blocked: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT u.id, coalesce(u.username, ''), (extract(epoch FROM b.created_at) * 1000)::bigint
         FROM blocks b JOIN users u ON u.id = b.blocked_id
         WHERE b.blocker_id = $1 ORDER BY u.username COLLATE \"C\", u.id",
    )
    .bind(user_id)
    .fetch_all(&mut *db)
    .await?;

    let decks = crate::decks::own_stats(&mut *db, user_id).await?;

    let request = |(id, username, created_at): (Uuid, String, i64)| FriendRequest {
        id: id.to_string(),
        username,
        created_at,
    };
    Ok(Some(Social {
        profile: profile_of((username, visibility, avatar, banner)),
        friends: friends
            .into_iter()
            .map(|(id, username, since, version, epoch)| Friend {
                id: id.to_string(),
                username,
                since,
                collection: version
                    .filter(|_| with_collections)
                    .map(|version| SharedCollection {
                        version,
                        epoch: epoch_of(server_epoch, epoch),
                    }),
            })
            .collect(),
        incoming: incoming.into_iter().map(request).collect(),
        outgoing: outgoing.into_iter().map(request).collect(),
        blocked: blocked
            .into_iter()
            .map(|(id, username, created_at)| BlockedPerson {
                id: id.to_string(),
                username,
                created_at,
            })
            .collect(),
        decks,
    }))
}

/// `PUT /v1/profile`.
pub async fn update_profile(
    app: &App,
    user_id: Uuid,
    update: &ProfileUpdate,
) -> ApiResult<Profile> {
    let username = match &update.username {
        Some(name) => Some(normalize_username(name).ok_or_else(invalid_username)?),
        None => None,
    };
    let visibility =
        match update.collection_visibility {
            Some(v) => Some(visibility_key(v).ok_or_else(|| {
                ApiError::new(ErrorCode::Invalid, "unknown collection visibility")
            })?),
            None => None,
        };
    let avatar = picture(&update.avatar_card_id)?;
    let banner = picture(&update.banner_card_id)?;
    let row: Option<ProfileRow> = sqlx::query_as(
        "UPDATE users SET username = coalesce($2, username),
                          collection_visibility = coalesce($3, collection_visibility),
                          avatar_card_id = CASE WHEN $4 THEN $5 ELSE avatar_card_id END,
                          banner_card_id = CASE WHEN $6 THEN $7 ELSE banner_card_id END
         WHERE id = $1
         RETURNING username, collection_visibility, avatar_card_id, banner_card_id",
    )
    .bind(user_id)
    .bind(username)
    .bind(visibility)
    .bind(avatar.is_some())
    .bind(avatar.flatten())
    .bind(banner.is_some())
    .bind(banner.flatten())
    .fetch_optional(&app.db)
    .await
    .map_err(|e| {
        // The unique index decides, so two people can't both get a name.
        if e.as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            ApiError::new(ErrorCode::UsernameTaken, "that username is taken")
        } else {
            e.into()
        }
    })?;
    row.map(profile_of).ok_or_else(signed_out)
}

/// The printing an update sets a picture to, if it does.
fn picture(update: &Option<Option<String>>) -> ApiResult<Option<Option<Uuid>>> {
    let Some(card_id) = update else {
        return Ok(None);
    };
    match card_id {
        Some(id) if !is_uuid(id) => Err(ApiError::new(ErrorCode::Invalid, "bad card id")),
        Some(id) => Ok(Some(Some(uuid(id)?))),
        None => Ok(Some(None)),
    }
}

/// Username, visibility, avatar and banner, from `users`.
type ProfileRow = (Option<String>, String, Option<Uuid>, Option<Uuid>);

fn profile_of((username, visibility, avatar, banner): ProfileRow) -> Profile {
    Profile {
        username,
        collection_visibility: visibility_of(&visibility),
        avatar_card_id: avatar.map(|id| id.to_string()),
        banner_card_id: banner.map(|id| id.to_string()),
    }
}

/// `POST /v1/friends/requests`.
pub async fn send_request(app: &App, user_id: Uuid, username: &str) -> ApiResult<RequestOutcome> {
    // Every attempt counts, those for names nobody has included, so that
    // usernames can't be tried out fast.
    if FRIEND_REQUESTS_PER_USER
        .take(&app.db, &app.key, &user_id.to_string())
        .await?
        .is_none()
    {
        return Err(ApiError::new(
            ErrorCode::RateLimited,
            "too many friend requests",
        ));
    }
    let name = normalize_username(username);
    let (mine, theirs): (Option<String>, Option<Uuid>) = sqlx::query_as(
        "SELECT (SELECT username FROM users WHERE id = $1),
                (SELECT id FROM users WHERE username = $2)",
    )
    .bind(user_id)
    .bind(name.as_deref())
    .fetch_one(&app.db)
    .await?;
    if mine.is_none() {
        return Err(ApiError::new(
            ErrorCode::UsernameRequired,
            "pick a username first",
        ));
    }
    if name.is_none() {
        return Err(invalid_username());
    }
    let Some(other) = theirs else {
        return Err(ApiError::new(
            ErrorCode::NotFound,
            "nobody has that username",
        ));
    };
    if other == user_id {
        return Err(ApiError::new(ErrorCode::Invalid, "that's you"));
    }

    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    if !hold_accounts(&mut tx, user_id, other).await? {
        return Err(no_such_account());
    }
    let between = Between::read(&mut tx, user_id, other).await?;
    let outcome = if between.i_block {
        return Err(ApiError::new(ErrorCode::Blocked, "you block them"));
    } else if between.friends {
        RequestOutcome::AlreadyFriends
    } else if between.they_asked {
        befriend(&mut tx, user_id, other).await?;
        RequestOutcome::Friends
    } else {
        // Also when they block us: kept but never shown, so we can't tell.
        if !between.i_asked {
            let sent: i64 =
                sqlx::query_scalar("SELECT count(*) FROM friend_requests WHERE sender_id = $1")
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if sent >= MAX_OUTGOING_REQUESTS {
                return Err(ApiError::new(
                    ErrorCode::FriendLimit,
                    "you have too many unanswered friend requests",
                ));
            }
            sqlx::query(
                "INSERT INTO friend_requests (sender_id, recipient_id) VALUES ($1, $2)
                 ON CONFLICT DO NOTHING",
            )
            .bind(user_id)
            .bind(other)
            .execute(&mut *tx)
            .await
            .map_err(gone)?;
        }
        RequestOutcome::Sent
    };
    tx.commit().await?;
    Ok(outcome)
}

/// `POST /v1/friends/requests/{id}/accept`.
pub async fn accept_request(app: &App, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    let between = Between::read(&mut tx, user_id, other).await?;
    if between.friends {
        // Accepted already: a retry.
        return Ok(());
    }
    // A request from someone we block was never shown.
    if !between.they_asked || between.i_block {
        return Err(ApiError::new(ErrorCode::NotFound, "no such friend request"));
    }
    if !hold_accounts(&mut tx, user_id, other).await? {
        return Err(no_such_account());
    }
    befriend(&mut tx, user_id, other).await?;
    tx.commit().await?;
    Ok(())
}

/// `DELETE /v1/friends/requests/{id}`: declines theirs, cancels ours.
pub async fn delete_requests(app: &App, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    drop_requests(&mut tx, user_id, other).await?;
    tx.commit().await?;
    Ok(())
}

/// `DELETE /v1/friends/{id}`.
pub async fn remove_friend(app: &App, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    unfriend(&mut tx, user_id, other).await?;
    tx.commit().await?;
    Ok(())
}

/// `PUT /v1/blocks/{id}`.
pub async fn block(app: &App, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    if other == user_id {
        return Err(ApiError::new(
            ErrorCode::Invalid,
            "you can't block yourself",
        ));
    }
    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    if !hold_accounts(&mut tx, user_id, other).await? {
        return Err(no_such_account());
    }
    if !Between::read(&mut tx, user_id, other).await?.i_block {
        let blocks: i64 = sqlx::query_scalar("SELECT count(*) FROM blocks WHERE blocker_id = $1")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
        if blocks >= MAX_BLOCKS {
            return Err(ApiError::new(
                ErrorCode::FriendLimit,
                "you block too many people",
            ));
        }
    }
    unfriend(&mut tx, user_id, other).await?;
    drop_requests(&mut tx, user_id, other).await?;
    sqlx::query(
        "INSERT INTO blocks (blocker_id, blocked_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(other)
    .execute(&mut *tx)
    .await
    .map_err(gone)?;
    tx.commit().await?;
    Ok(())
}

/// `DELETE /v1/blocks/{id}`.
pub async fn unblock(app: &App, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    let mut tx = app.db.begin().await?;
    lock(&mut tx, user_id, other).await?;
    let unblocked = sqlx::query("DELETE FROM blocks WHERE blocker_id = $1 AND blocked_id = $2")
        .bind(user_id)
        .bind(other)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if unblocked == 0 {
        // E.g. a retry: a request from them since is an ordinary one.
        return Ok(());
    }
    // Requests they sent while blocked were never shown; they mustn't
    // surface now.
    sqlx::query("DELETE FROM friend_requests WHERE sender_id = $2 AND recipient_id = $1")
        .bind(user_id)
        .bind(other)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// `POST /v1/friends/{id}/collection`: like a sync with no batch, of the
/// friend's collection and groups only.
pub async fn collection(
    app: &App,
    user_id: Uuid,
    friend: Uuid,
    request: &FriendCollectionRequest,
) -> ApiResult<FriendCollectionPage> {
    if request.cursor < 0 {
        return Err(ApiError::new(ErrorCode::Invalid, "bad cursor"));
    }
    let mut tx = app.db.begin_with(READ_ONLY).await?;
    // Friendship and visibility, checked on every read.
    let shared: Option<(i64, Uuid, Uuid)> = sqlx::query_as(
        "SELECT u.version, u.epoch, s.epoch
         FROM friendships f JOIN users u ON u.id = f.friend_id, server_epoch s
         WHERE f.user_id = $1 AND f.friend_id = $2 AND u.collection_visibility = 'friends'",
    )
    .bind(user_id)
    .bind(friend)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((version, epoch, server_epoch)) = shared else {
        return Err(not_shared());
    };
    let epoch = epoch_of(server_epoch, epoch);
    // Unlike a sync, a cursor that's ahead leaves the friend's epoch alone:
    // anyone can send any cursor, and only the friend's own devices may
    // cause a change of it.
    if request.epoch.as_ref().is_some_and(|e| *e != epoch) || request.cursor > version {
        return Err(ApiError::new(
            ErrorCode::Resync,
            "the collection must be read from the start",
        ));
    }
    let page = page(
        &mut tx,
        friend,
        request.cursor,
        app.page_rows,
        epoch,
        Rows::Shared,
    )
    .await?;
    tx.commit().await?;
    Ok(FriendCollectionPage {
        cursor: page.cursor,
        more: page.more,
        epoch: page.epoch,
        collection: page.collection,
        groups: page.groups,
        group_cards: page.group_cards,
    })
}

/// Remove the account's requests, friendships and blocks, before deleting it
/// (which would remove them too). In one order for everyone: two friends
/// deleting their accounts at once would otherwise each remove both rows of
/// their friendship, in opposite orders, and deadlock.
pub async fn forget(db: &mut PgConnection, user_id: Uuid) -> sqlx::Result<()> {
    for sql in [
        "DELETE FROM friendships WHERE (user_id, friend_id) IN (
             SELECT user_id, friend_id FROM friendships WHERE user_id = $1 OR friend_id = $1
             ORDER BY least(user_id, friend_id), greatest(user_id, friend_id), user_id
             FOR UPDATE)",
        "DELETE FROM friend_requests WHERE (sender_id, recipient_id) IN (
             SELECT sender_id, recipient_id FROM friend_requests
             WHERE sender_id = $1 OR recipient_id = $1
             ORDER BY least(sender_id, recipient_id), greatest(sender_id, recipient_id),
                      sender_id
             FOR UPDATE)",
        "DELETE FROM blocks WHERE (blocker_id, blocked_id) IN (
             SELECT blocker_id, blocked_id FROM blocks WHERE blocker_id = $1 OR blocked_id = $1
             ORDER BY least(blocker_id, blocked_id), greatest(blocker_id, blocked_id), blocker_id
             FOR UPDATE)",
    ] {
        sqlx::query(sql).bind(user_id).execute(&mut *db).await?;
    }
    Ok(())
}

/// What there is between the user and someone else.
struct Between {
    friends: bool,
    i_asked: bool,
    they_asked: bool,
    i_block: bool,
}

impl Between {
    async fn read(db: &mut PgConnection, user_id: Uuid, other: Uuid) -> sqlx::Result<Between> {
        let (friends, i_asked, they_asked, i_block) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM friendships WHERE user_id = $1 AND friend_id = $2),
                    EXISTS (SELECT 1 FROM friend_requests
                            WHERE sender_id = $1 AND recipient_id = $2),
                    EXISTS (SELECT 1 FROM friend_requests
                            WHERE sender_id = $2 AND recipient_id = $1),
                    EXISTS (SELECT 1 FROM blocks WHERE blocker_id = $1 AND blocked_id = $2)",
        )
        .bind(user_id)
        .bind(other)
        .fetch_one(db)
        .await?;
        Ok(Between {
            friends,
            i_asked,
            they_asked,
            i_block,
        })
    }
}

/// Take the locks of both accounts (see the module's docs), until the
/// transaction ends.
async fn lock(db: &mut PgConnection, a: Uuid, b: Uuid) -> sqlx::Result<()> {
    let mut keys = vec![lock_key(a), lock_key(b)];
    keys.sort_unstable();
    // Two accounts may share a key, which then only puts them in line.
    keys.dedup();
    for key in keys {
        sqlx::query("SELECT pg_advisory_xact_lock($1, $2)")
            .bind(LOCK_CLASS)
            .bind(key)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

/// Random bits of the id, in v4 and v7 alike.
fn lock_key(id: Uuid) -> i32 {
    id.as_u64_pair().1 as i32
}

/// Hold both users' rows `FOR KEY SHARE` until the transaction ends; false if
/// one of the accounts is gone.
pub async fn hold_accounts(db: &mut PgConnection, a: Uuid, b: Uuid) -> sqlx::Result<bool> {
    let held: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE id = ANY($1) ORDER BY id FOR KEY SHARE")
            .bind(vec![a, b])
            .fetch_all(db)
            .await?;
    // One if they are the same.
    Ok(held.contains(&a) && held.contains(&b))
}

/// Make the user and `other` friends, dropping the requests between them.
/// Their locks and rows are held.
async fn befriend(db: &mut PgConnection, user_id: Uuid, other: Uuid) -> ApiResult<()> {
    let (mine, theirs): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM friendships WHERE user_id = $1),
                (SELECT count(*) FROM friendships WHERE user_id = $2)",
    )
    .bind(user_id)
    .bind(other)
    .fetch_one(&mut *db)
    .await?;
    for (count, whose) in [(mine, "you have"), (theirs, "they have")] {
        if count >= MAX_FRIENDS {
            let message = format!("{whose} too many friends");
            return Err(ApiError::new(ErrorCode::FriendLimit, message));
        }
    }
    drop_requests(db, user_id, other).await?;
    // Both sides at once, with the same time.
    sqlx::query(
        "INSERT INTO friendships (user_id, friend_id) VALUES ($1, $2), ($2, $1)
         ON CONFLICT DO NOTHING",
    )
    .bind(user_id)
    .bind(other)
    .execute(&mut *db)
    .await
    .map_err(gone)?;
    Ok(())
}

async fn unfriend(db: &mut PgConnection, user_id: Uuid, other: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM friendships
         WHERE (user_id = $1 AND friend_id = $2) OR (user_id = $2 AND friend_id = $1)",
    )
    .bind(user_id)
    .bind(other)
    .execute(db)
    .await?;
    Ok(())
}

/// Both ways.
async fn drop_requests(db: &mut PgConnection, user_id: Uuid, other: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM friend_requests
         WHERE (sender_id = $1 AND recipient_id = $2) OR (sender_id = $2 AND recipient_id = $1)",
    )
    .bind(user_id)
    .bind(other)
    .execute(db)
    .await?;
    Ok(())
}

/// As `sync.rs` makes it for the friend's own devices.
fn epoch_of(server_epoch: Uuid, account_epoch: Uuid) -> String {
    format!("{server_epoch}:{account_epoch}")
}

fn visibility_of(key: &str) -> Visibility {
    match key {
        "friends" => Visibility::Friends,
        _ => Visibility::Private,
    }
}

fn visibility_key(visibility: Visibility) -> Option<&'static str> {
    match visibility {
        Visibility::Private => Some("private"),
        Visibility::Friends => Some("friends"),
        Visibility::Unknown => None,
    }
}

/// The same whatever the reason: not friends, not shared, or no such
/// account. Nothing tells them apart.
pub fn not_shared() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such collection")
}

pub fn no_such_account() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "no such account")
}

fn invalid_username() -> ApiError {
    ApiError::new(ErrorCode::InvalidUsername, "not a username")
}

fn signed_out() -> ApiError {
    ApiError::new(ErrorCode::Unauthorized, "signed out")
}

/// A foreign key noticing that the other account was deleted just now.
pub fn gone(e: sqlx::Error) -> ApiError {
    if e.as_database_error()
        .is_some_and(|e| e.is_foreign_key_violation())
    {
        no_such_account()
    } else {
        e.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibilities_round_trip() {
        for v in [Visibility::Private, Visibility::Friends] {
            assert_eq!(visibility_of(visibility_key(v).unwrap()), v);
        }
        assert_eq!(visibility_key(Visibility::Unknown), None);
    }
}
